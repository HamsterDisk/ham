//! Moving a folder to another drive and back, so that it keeps working from its
//! old place, and repairing the link when the drive comes back.
//!
//! The original stays on the system disk as a backup until the user confirms
//! that everything works. Every step is recorded before it is taken, so that a
//! crash or a pulled cable never leaves a folder in an unknown state.

mod allowed;
mod by_hand;
mod copy;
mod npm;
mod remove;
mod repair;
pub(crate) mod store;
mod transfer;

use std::collections::BinaryHeap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::change::{SystemTrash, Trash};
use crate::clean::user;
use crate::fingerprint::Fingerprint;
use crate::rules::Rules;
use crate::tree::Scan;
use crate::volume::{Mounted, mounted, mounted_at};

pub use by_hand::{LinkState, OwnLink};
pub use remove::Waiting;
pub use repair::{Candidate, Side, Status};
pub use transfer::MovePlan;

/// The folder on each drive that holds everything moved there.
const FOLDER: &str = "HamsterDisk";
const DATA: &str = "data";
const ID_FILE: &str = "move.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Can be rebuilt, so HamsterDisk may decide more by itself.
    Cache,
    Data,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Symlink,
    /// The tool has its own setting for the place, so no link is needed.
    ToolSetting,
}

/// The health of a moved folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Moving,
    Healthy,
    DriveMissing,
    /// The drive is away, and an empty local folder stands in for a cache.
    TemporaryLocal,
    NeedsRelink,
    /// There is another item at the old place now. Only the user can decide.
    Conflict,
    Lost,
}

/// How far a move is. Saved before each step is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// The original is untouched. The copy may be incomplete.
    Copying,
    /// The copy is verified, and the link is taking the place of the original.
    Switching,
    /// Works from the drive. The backup waits for the user's confirmation.
    Moved,
    DeletingBackup,
    /// Moved, without a backup.
    Settled,
    CopyingBack,
    SwitchingBack,
    /// Back on the system disk. The copy on the drive waits for confirmation.
    MovedBack,
    DeletingCopy,
}

impl Step {
    /// The folder is used from the drive.
    pub fn is_on_drive(self) -> bool {
        matches!(self, Step::Moved | Step::DeletingBackup | Step::Settled | Step::CopyingBack)
    }
    pub fn is_unfinished(self) -> bool {
        matches!(self, Step::Copying | Step::CopyingBack)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    pub path: PathBuf,
    pub inode: u64,
    /// What it looked like when it was verified.
    pub stamp: String,
    pub allocated: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub move_id: String,
    pub original_path: PathBuf,
    /// Relative to the root of the volume.
    pub target_path: PathBuf,
    pub volume_uuid: String,
    /// For display only.
    pub volume_name: String,
    /// Not in the ID file on the drive, and of no use to anyone but macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<Vec<u8>>,
    pub kind: Kind,
    pub method: Method,
    pub owner_bundle_id: Option<String>,
    pub state: State,
    pub step: Step,
    pub fingerprint: Option<Fingerprint>,
    pub size_bytes: u64,
    pub files: u64,
    pub created_at: i64,
    pub last_seen_at: i64,
    /// Where the link, or the tool's setting, points now.
    pub link_target: PathBuf,
    /// The original folder: at first in its place, then renamed.
    pub backup: Option<Backup>,
    /// What the copy on the drive looked like when it was verified.
    pub copy_stamp: Option<String>,
    /// Number of the folder that is on its way back to the system disk, or came back.
    pub returning: Option<u64>,
    /// Number of an empty local folder that HamsterDisk made.
    pub stand_in: Option<u64>,
    /// Something the user should know about this move.
    pub note: Option<String>,
}

impl Record {
    /// Next to the original, so that it can take its place in one step.
    fn beside(&self, what: &str) -> PathBuf {
        let mut name = self.original_path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{what}-{}", self.move_id));
        self.original_path.with_file_name(name)
    }
}

/// How far a running move is. `done` and `total` are bytes really copied or
/// checked, and start again at zero for each stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
    pub files: u64,
    pub total_files: u64,
    /// The name of a file that is being read now. Empty between files.
    pub file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Preparing,
    Copying,
    Verifying,
    /// Looking whether the original changed meanwhile.
    Rechecking,
    /// The ID file is on the drive.
    Recorded,
    Switching,
    Switched,
    Finished,
}

#[derive(Debug)]
pub enum MoveError {
    /// This folder or drive can't be used. The text says why.
    Refused(String),
    /// Programs that have files open in the folder.
    InUse(Vec<String>),
    NoSpace {
        needed: u64,
        free: u64,
    },
    /// The name of the drive that is not connected.
    DriveGone(String),
    KeepsChanging,
    /// This file on the drive is not the same as the original.
    Different(PathBuf),
    /// Probably not the folder that was moved.
    Doubtful {
        percent: u8,
    },
    Cancelled,
    /// Another move is running, maybe in another program.
    Busy,
    Io(PathBuf, io::Error),
    Record(String),
}

impl MoveError {
    fn io(path: &Path, error: io::Error) -> Self {
        MoveError::Io(path.to_path_buf(), error)
    }
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::size::human;
        match self {
            MoveError::Refused(why) => f.write_str(why),
            MoveError::InUse(programs) => {
                write!(f, "The folder is in use by {}. Quit it and try again.", programs.join(", "))
            }
            MoveError::NoSpace { needed, free } => {
                write!(f, "There is not enough room: {} needed, {} free.", human(*needed), human(*free))
            }
            MoveError::DriveGone(name) => write!(f, "The drive {name} is not connected."),
            MoveError::KeepsChanging => {
                f.write_str("The folder keeps changing. Quit the programs that use it and try again.")
            }
            MoveError::Different(path) => {
                write!(
                    f,
                    "The copy is not the same as the original: {}. The drive may have a problem.",
                    path.display()
                )
            }
            MoveError::Doubtful { percent } => {
                write!(f, "Only {percent}% of this folder matches the one that was moved.")
            }
            MoveError::Cancelled => f.write_str("Stopped."),
            MoveError::Busy => f.write_str("Another move is running. Wait until it is done."),
            MoveError::Io(path, error) => write!(f, "{}: {error}", path.display()),
            MoveError::Record(error) => write!(f, "The list of moved folders can't be used: {error}"),
        }
    }
}

impl std::error::Error for MoveError {}

pub type Result<T> = std::result::Result<T, MoveError>;

/// A drive that folders can move to.
#[derive(Debug, Clone, Serialize)]
pub struct Drive {
    pub name: String,
    pub mount_point: PathBuf,
    pub total: u64,
    pub free: u64,
}

/// A folder in the Library that can leave this Mac.
#[derive(Debug, Clone, Copy)]
pub struct LibraryFolder {
    /// For `Scan::view`.
    pub id: u32,
    /// How to move it with its own app, for one that a link should not replace.
    pub instead: Option<&'static str>,
}

type Volumes = Box<dyn Fn() -> io::Result<Vec<Mounted>> + Send + Sync>;

/// The moved folders of one user.
pub struct Moves {
    pub(crate) home: PathBuf,
    pub(crate) rules: Rules,
    pub(crate) trash: Box<dyn Trash>,
    volumes: Volumes,
}

impl Moves {
    pub fn new(home: &Path) -> Result<Self> {
        Self::with(home, Box::new(SystemTrash), Box::new(mounted))
    }

    /// For tests: with another Trash, and other drives.
    pub fn with(home: &Path, trash: Box<dyn Trash>, volumes: Volumes) -> Result<Self> {
        if user() == 0 {
            return Err(MoveError::Refused("Moving does not run as root, so run it without sudo.".into()));
        }
        let home = home.canonicalize().map_err(|error| MoveError::io(home, error))?;
        Ok(Moves { rules: Rules::new(&home), home, trash, volumes })
    }

    /// Every folder that is moved, or on its way.
    pub fn records(&self) -> Result<Vec<Record>> {
        // Only looking must not make a list for people who never moved anything.
        if !self.has_list() {
            return Ok(Vec::new());
        }
        store::Store::open(&self.home)?.all()
    }

    /// The connected drives that folders can move to.
    pub fn drives(&self) -> Result<Vec<Drive>> {
        let system = self.system_disk()?;
        let mut drives: Vec<Drive> = self
            .connected()?
            .into_iter()
            .filter(|volume| transfer::check_drive(volume, &system).is_ok())
            .map(|volume| Drive {
                name: volume.name,
                mount_point: volume.mount_point,
                total: volume.total,
                free: volume.free,
            })
            .collect();
        drives.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(drives)
    }

    /// The biggest folders of a scan that can move, as numbers for `Scan::view`. A
    /// folder that can't move as a whole is opened instead. Those in the Library are
    /// left out, see `movable_in_library`.
    pub fn movable(&self, scan: &Scan, least: u64, most: usize) -> Result<Vec<u32>> {
        let found = self.search(scan, least, most, false)?;
        Ok(found.into_iter().map(|folder| folder.id).collect())
    }

    /// The same for the folders of apps and tools in the Library. Also lists those
    /// that only their own app should move.
    pub fn movable_in_library(&self, scan: &Scan, least: u64, most: usize) -> Result<Vec<LibraryFolder>> {
        self.search(scan, least, most, true)
    }

    fn search(&self, scan: &Scan, least: u64, most: usize, library: bool) -> Result<Vec<LibraryFolder>> {
        let records = self.records()?;
        let mut found = Vec::new();
        let mut queue: BinaryHeap<(u64, u32)> = scan.folders_in(0).collect();
        while let Some((size, id)) = queue.pop() {
            if size < least || found.len() == most {
                break;
            }
            let path = scan.path_of(id);
            let inside = self.rules.inside_home(&path);
            let is_library =
                inside.as_deref().is_some_and(|inside| inside == "Library" || inside.starts_with("Library/"));
            if is_library != library {
                // The way to the Library can lead through the home folder.
                if library && self.home.starts_with(&path) {
                    queue.extend(scan.folders_in(id));
                }
                continue;
            }
            let part = inside.as_deref().and_then(allowed::big_part);
            if part.is_some_and(|part| scan.size_of(&self.home.join(part)) >= least) {
                queue.extend(scan.folders_in(id));
                continue;
            }
            if library && let Some(how) = inside.as_deref().and_then(allowed::own_setting) {
                found.push(LibraryFolder { id, instead: Some(how) });
            } else if !scan.protects(id) && allowed::check(&self.rules, &self.home, &path, &records).is_ok() {
                found.push(LibraryFolder { id, instead: None });
            } else {
                queue.extend(scan.folders_in(id));
            }
        }
        Ok(found)
    }

    /// The apps that have something open in one of the folders. Programs that are
    /// not part of an app are left out.
    pub fn apps_using(&self, folders: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let home = &self.home;
        let open = crate::platform::open_files().map_err(|error| MoveError::io(home, error))?;
        let is_inside = |path: &Path| folders.iter().any(|folder| path.starts_with(folder));
        let mut apps: Vec<PathBuf> = open
            .iter()
            .filter(|(_, path)| is_inside(path))
            .filter_map(|(program, _)| crate::platform::app_of(program))
            .collect();
        apps.sort();
        apps.dedup();
        Ok(apps)
    }

    fn connected(&self) -> Result<Vec<Mounted>> {
        (self.volumes)().map_err(|error| MoveError::io(Path::new("/Volumes"), error))
    }

    fn system_disk(&self) -> Result<Mounted> {
        mounted_at(&self.home).map_err(|error| MoveError::io(&self.home, error))
    }

    fn drive_of(&self, record: &Record) -> Result<Mounted> {
        self.connected()?
            .into_iter()
            .find(|volume| volume.uuid.as_ref() == Some(&record.volume_uuid))
            .ok_or_else(|| MoveError::DriveGone(record.volume_name.clone()))
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}
