//! Finds moved folders again when drives come and go, and repairs their links.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::copy::list;
use super::store::{Lock, Store};
use super::transfer::{take_fingerprint, users_of, write_id_file};
use super::{DATA, FOLDER, ID_FILE, Kind, Method, MoveError, Moves, Record, Result, State, now, npm};
use crate::fingerprint::{Score, score};
use crate::scan::CancelToken;
use crate::volume::{Mounted, mounted_at};
use crate::{change, platform};

/// Over this, a folder is taken for the moved one.
const SURE: u8 = 80;
/// From this on, it may be.
const MAYBE: u8 = 40;
/// How often to look at the contents again while everything is fine.
const REFRESH: i64 = 24 * 60 * 60;

/// A folder that may be the moved one.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub path: PathBuf,
    pub drive_name: String,
    /// When something in it was last changed, in seconds since 1970.
    pub last_change: i64,
    /// How much of the moved folder is in it. `None` if its ID file fits.
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub record: Record,
    /// Where the folder is now, if its drive is connected.
    pub found_at: Option<PathBuf>,
    /// Set if the user has to choose.
    pub candidates: Vec<Candidate>,
    /// A program that keeps the link from being repaired.
    pub used_by: Option<String>,
    /// True for a real folder at the old place, although the folder was moved.
    pub local_folder: bool,
    /// What `repair` did, in words.
    pub done: Option<String>,
    /// Why `repair` could not finish.
    pub problem: Option<String>,
}

impl Status {
    fn of(record: Record) -> Self {
        Status {
            record,
            found_at: None,
            candidates: Vec::new(),
            used_by: None,
            local_folder: false,
            done: None,
            problem: None,
        }
    }
}

/// Which of two folders to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Ssd,
    Local,
}

/// What is at the old place of a moved folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Nothing,
    OurLink,
    Folder,
    Other,
}

pub(super) enum Found {
    One(PathBuf),
    Several(Vec<Candidate>),
    Nothing,
}

fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// The number of the move that an ID file next to `folder` names.
fn id_beside(folder: &Path) -> Option<String> {
    let text = fs::read(folder.with_file_name(ID_FILE)).ok()?;
    let id: serde_json::Value = serde_json::from_slice(&text).ok()?;
    id.get("move_id")?.as_str().map(str::to_owned)
}

fn last_change(folder: &Path) -> i64 {
    list(folder, &CancelToken::default(), &|_| Ok(())).map_or(0, |listing| listing.last_change())
}

impl Moves {
    /// The health of every moved folder. Changes nothing.
    pub fn status(&self) -> Result<Vec<Status>> {
        let volumes = self.connected()?;
        let records = Store::open(&self.home)?.all()?;
        records.into_iter().map(|record| self.look(record, &volumes).map(|(status, _)| status)).collect()
    }

    /// Repairs every link that can be repaired without asking, and finishes what a
    /// crash has cut short.
    pub fn repair(&self) -> Result<Vec<Status>> {
        let _lock = Lock::take(&self.home)?;
        platform::read_without_side_effects();
        let store = Store::open(&self.home)?;
        let volumes = self.connected()?;
        let mut result = Vec::new();
        for record in store.all()? {
            let before = record.clone();
            let repaired = self.settle(&store, record).and_then(|record| {
                // Gone from the list if its last step is finished now.
                let is_listed = store.all()?.iter().any(|other| other.move_id == record.move_id);
                if is_listed { self.repair_one(&store, record, &volumes).map(Some) } else { Ok(None) }
            });
            match repaired {
                Ok(status) => result.extend(status),
                // One folder with a problem must not stop the others.
                Err(error) => result.push(Status { problem: Some(error.to_string()), ..Status::of(before) }),
            }
        }
        Ok(result)
    }

    /// Finds out how a record is doing, and where its folder is.
    fn look(&self, mut record: Record, volumes: &[Mounted]) -> Result<(Status, Place)> {
        let place = self.place(&record)?;
        if !record.step.is_on_drive() {
            return Ok((Status::of(record), place));
        }
        let found = self.find(&record, volumes);
        let is_connected = volumes.iter().any(|volume| volume.uuid.as_ref() == Some(&record.volume_uuid));
        let is_stand_in = record.stand_in.is_some() && place == Place::Folder;
        let mut candidates = Vec::new();
        let mut found_at = None;
        record.state = match found {
            Found::One(path) => {
                let state = match place {
                    Place::OurLink if self.leads_to(&record, &path)? => State::Healthy,
                    Place::OurLink | Place::Nothing => State::NeedsRelink,
                    Place::Folder if record.kind == Kind::Cache => State::NeedsRelink,
                    Place::Folder if self.is_empty_stand_in(&record) => State::NeedsRelink,
                    Place::Folder | Place::Other => State::Conflict,
                };
                found_at = Some(path);
                state
            }
            Found::Several(list) => {
                candidates = list;
                State::NeedsRelink
            }
            Found::Nothing if record.state == State::Lost => State::Lost,
            Found::Nothing if is_stand_in && record.kind == Kind::Cache => State::TemporaryLocal,
            Found::Nothing if is_connected => State::Lost,
            Found::Nothing => State::DriveMissing,
        };
        let mut status = Status::of(record);
        status.found_at = found_at;
        status.candidates = candidates;
        status.local_folder = matches!(place, Place::Folder | Place::Other);
        Ok((status, place))
    }

    pub(super) fn place(&self, record: &Record) -> Result<Place> {
        if record.method == Method::ToolSetting {
            // A folder that the tool left at the default place is in nobody's way.
            return Ok(match npm::get(&self.home)? {
                Some(place) if place == record.link_target => Place::OurLink,
                None => Place::Nothing,
                Some(_) => Place::Other,
            });
        }
        let path = &record.original_path;
        Ok(match path.symlink_metadata() {
            Err(_) => Place::Nothing,
            Ok(_) if change::is_link_to(path, &record.link_target) => Place::OurLink,
            Ok(meta) if meta.is_dir() => Place::Folder,
            Ok(_) => Place::Other,
        })
    }

    fn is_empty_stand_in(&self, record: &Record) -> bool {
        let path = &record.original_path;
        record.stand_in.is_some()
            && path.symlink_metadata().ok().map(|meta| meta.ino()) == record.stand_in
            && fs::read_dir(path).is_ok_and(|mut items| items.next().is_none())
    }

    /// Looks for the folder: first where it was, then by bookmark, by ID file, and
    /// by what is in it.
    pub(super) fn find(&self, record: &Record, volumes: &[Mounted]) -> Found {
        let same = volumes.iter().find(|volume| volume.uuid.as_ref() == Some(&record.volume_uuid));
        if let Some(volume) = same {
            let path = volume.mount_point.join(&record.target_path);
            if is_folder(&path) && id_beside(&path).is_none_or(|id| id == record.move_id) {
                return Found::One(path);
            }
        }
        let on_drives = |path: &Path| {
            volumes.iter().any(|volume| path.starts_with(&volume.mount_point) && volume.is_apfs())
                && !path.iter().any(|part| part == ".Trashes" || part == ".Trash")
                && !path.starts_with(&self.home)
        };
        if let Some(path) = record.bookmark.as_deref().and_then(platform::follow_bookmark)
            && is_folder(&path)
            && on_drives(&path)
            && (id_beside(&path).as_ref() == Some(&record.move_id) || self.percent(record, &path) > SURE)
        {
            return Found::One(path);
        }

        let mut by_id = Vec::new();
        let mut by_contents = Vec::new();
        for volume in volumes.iter().filter(|volume| volume.is_apfs()) {
            for entry in fs::read_dir(volume.mount_point.join(FOLDER)).into_iter().flatten().flatten() {
                let path = entry.path().join(DATA);
                if !is_folder(&path) {
                    continue;
                }
                let candidate = |percent| Candidate {
                    last_change: last_change(&path),
                    path: path.clone(),
                    drive_name: volume.name.clone(),
                    percent,
                };
                match id_beside(&path) {
                    Some(id) if id == record.move_id => by_id.push(candidate(None)),
                    // It belongs to another moved folder.
                    Some(_) => {}
                    None => {
                        let percent = self.percent(record, &path);
                        if percent >= MAYBE {
                            by_contents.push(candidate(Some(percent)));
                        }
                    }
                }
            }
        }
        if by_id.is_empty() {
            let sure: Vec<_> =
                by_contents.iter().filter(|found| found.percent > Some(SURE)).cloned().collect();
            return match sure.len() {
                0 if by_contents.is_empty() => Found::Nothing,
                0 => Found::Several(by_contents),
                _ => self.choose(record, sure),
            };
        }
        self.choose(record, by_id)
    }

    /// Of several caches the newest is good enough. With real data, the user decides.
    fn choose(&self, record: &Record, mut found: Vec<Candidate>) -> Found {
        found.sort_by_key(|candidate| std::cmp::Reverse(candidate.last_change));
        if found.len() == 1 || record.kind == Kind::Cache {
            Found::One(found.swap_remove(0).path)
        } else {
            Found::Several(found)
        }
    }

    fn percent(&self, record: &Record, folder: &Path) -> u8 {
        let Some(stored) = &record.fingerprint else { return 0 };
        let Score { percent, same_repository } = score(stored, folder);
        // Clones share their first commit, so this alone never beats real matches.
        if same_repository { percent.max(SURE + 1) } else { percent }
    }

    fn repair_one(&self, store: &Store, record: Record, volumes: &[Mounted]) -> Result<Status> {
        let (mut status, place) = self.look(record, volumes)?;
        if !status.record.step.is_on_drive() {
            return Ok(status);
        }
        if let Some(path) = status.found_at.clone() {
            match status.record.state {
                State::Healthy => self.refresh(&mut status.record, &path),
                State::NeedsRelink => self.reconnect(&mut status, place, &path)?,
                _ => {}
            }
        }
        store.save(&status.record)?;
        Ok(status)
    }

    /// Points the old place to `path`.
    fn reconnect(&self, status: &mut Status, place: Place, path: &Path) -> Result<()> {
        let original = status.record.original_path.clone();
        let mut folders = vec![path];
        if place == Place::Folder {
            folders.push(&original);
        }
        if let Some(program) = users_of(&folders)?.into_iter().next() {
            status.used_by = Some(program);
            return Ok(());
        }
        let io = |error| MoveError::io(&original, error);
        let mut did = "Link repaired.";
        if place == Place::Folder {
            if self.is_empty_stand_in(&status.record) {
                change::remove_empty_folder(&self.rules, &original).map_err(io)?;
            } else {
                change::trash(&self.rules, &*self.trash, &original).map_err(io)?;
                did = "Link repaired. The local folder made meanwhile is in the Trash.";
            }
        }
        self.point_to(&mut status.record, path)?;
        status.record.state = State::Healthy;
        status.local_folder = false;
        status.done = Some(did.into());
        let _ = write_id_file_if_ours(&status.record);
        self.refresh(&mut status.record, path);
        Ok(())
    }

    /// Changes the link or the setting, and the record with it.
    fn point_to(&self, record: &mut Record, path: &Path) -> Result<()> {
        let original = record.original_path.clone();
        let io = |error| MoveError::io(&original, error);
        let volume = mounted_at(path).map_err(io)?;
        let Ok(target) = path.strip_prefix(&volume.mount_point) else {
            return Err(MoveError::Refused(format!("{} is not on a drive.", path.display())));
        };
        match record.method {
            Method::ToolSetting => npm::set(&self.rules, &self.home, Some(path))?,
            Method::Symlink if change::is_link_to(&original, path) => {}
            Method::Symlink if change::is_link_to(&original, &record.link_target) => {
                let new = record.beside("link");
                if change::is_link_to(&new, path) {
                    change::remove_link(&self.rules, &new, path).map_err(io)?;
                }
                change::link(&self.rules, path, &new).map_err(io)?;
                if let Err(error) = change::replace_link(&self.rules, &original, &record.link_target, &new) {
                    let _ = change::remove_link(&self.rules, &new, path);
                    return Err(io(error));
                }
            }
            Method::Symlink => change::link(&self.rules, path, &original).map_err(io)?,
        }
        record.target_path = target.to_path_buf();
        record.volume_uuid = volume.uuid.unwrap_or_default();
        record.volume_name = volume.name;
        record.link_target = path.to_path_buf();
        record.bookmark = platform::bookmark(path);
        record.stand_in = None;
        Ok(())
    }

    fn refresh(&self, record: &mut Record, path: &Path) {
        let time = now();
        if time - record.last_seen_at > REFRESH
            && let Ok(listing) = list(path, &CancelToken::default(), &|_| Ok(()))
        {
            record.fingerprint = take_fingerprint(path, &listing).or(record.fingerprint.take());
            record.size_bytes = listing.allocated();
            record.files = listing.files();
            record.bookmark = platform::bookmark(path).or(record.bookmark.take());
            record.last_seen_at = time;
        }
    }

    /// The user says where the folder is. Without `sure`, one that looks different
    /// is refused.
    pub fn locate(&self, id: &str, folder: &Path, sure: bool) -> Result<Status> {
        let _lock = Lock::take(&self.home)?;
        let store = Store::open(&self.home)?;
        let record = self.settle(&store, store.get(id)?)?;
        if !record.step.is_on_drive() {
            return Err(MoveError::Refused("This folder is not on a drive now.".into()));
        }
        let path = folder.canonicalize().map_err(|error| MoveError::io(folder, error))?;
        let volume = mounted_at(&path).map_err(|error| MoveError::io(&path, error))?;
        let volumes = self.connected()?;
        let is_known = volumes.iter().any(|other| other.mount_point == volume.mount_point);
        let is_system = volume.container == self.system_disk()?.container;
        if !is_folder(&path) || !is_known || is_system || !volume.is_apfs() || path == volume.mount_point {
            return Err(MoveError::Refused("Pick a folder on an external APFS drive.".into()));
        }
        let others: HashSet<PathBuf> = store
            .all()?
            .into_iter()
            .filter(|other| other.move_id != id)
            .map(|other| other.link_target)
            .collect();
        if others.contains(&path) {
            return Err(MoveError::Refused("This folder belongs to another moved folder.".into()));
        }
        if id_beside(&path).as_deref() != Some(id) {
            let percent = self.percent(&record, &path);
            if percent <= SURE && !sure {
                return Err(MoveError::Doubtful { percent });
            }
        }
        let place = self.place(&record)?;
        let mut status = self.look(record, &volumes)?.0;
        status.found_at = Some(path.clone());
        status.candidates.clear();
        let has_own_folder = place == Place::Folder
            && status.record.kind != Kind::Cache
            && !self.is_empty_stand_in(&status.record);
        if has_own_folder || place == Place::Other {
            status.record.state = State::Conflict;
        } else {
            status.record.state = State::NeedsRelink;
            self.reconnect(&mut status, place, &path)?;
        }
        store.save(&status.record)?;
        Ok(status)
    }

    /// Settles a conflict the way the user decided.
    pub fn keep(&self, id: &str, side: Side) -> Result<()> {
        let _lock = Lock::take(&self.home)?;
        let store = Store::open(&self.home)?;
        let volumes = self.connected()?;
        let record = self.settle(&store, store.get(id)?)?;
        let (mut status, place) = self.look(record, &volumes)?;
        if status.record.state != State::Conflict {
            return Err(MoveError::Refused("There is nothing to decide for this folder now.".into()));
        }
        match (side, status.found_at.clone()) {
            // The one on the drive stays there, only without a link.
            (Side::Local, _) if status.record.backup.is_some() => {
                Err(MoveError::Refused("Delete the backup of this folder first.".into()))
            }
            (Side::Local, _) => store.remove(id),
            (Side::Ssd, None) => Err(MoveError::DriveGone(status.record.volume_name)),
            (Side::Ssd, Some(path)) => {
                let original = status.record.original_path.clone();
                let programs = users_of(&[&path, &original])?;
                if !programs.is_empty() {
                    return Err(MoveError::InUse(programs));
                }
                if status.record.method == Method::Symlink {
                    change::trash(&self.rules, &*self.trash, &original)
                        .map_err(|error| MoveError::io(&original, error))?;
                }
                debug_assert!(matches!(place, Place::Folder | Place::Other));
                self.reconnect(&mut status, Place::Nothing, &path)?;
                store.save(&status.record)
            }
        }
    }

    /// Puts an empty folder at the old place while the drive is away. For anything
    /// but a cache, the user has to accept that programs will find it empty.
    pub fn start_local(&self, id: &str, accept_empty: bool) -> Result<()> {
        let _lock = Lock::take(&self.home)?;
        let store = Store::open(&self.home)?;
        let volumes = self.connected()?;
        let record = self.settle(&store, store.get(id)?)?;
        let (status, place) = self.look(record, &volumes)?;
        let mut record = status.record;
        if !matches!(record.state, State::DriveMissing | State::Lost) {
            return Err(MoveError::Refused("This is only for a folder whose drive is away.".into()));
        }
        if record.kind != Kind::Cache && !accept_empty {
            let why =
                "Programs would find this folder empty. Your files are only on the drive, or in a backup.";
            return Err(MoveError::Refused(why.into()));
        }
        let original = record.original_path.clone();
        let io = |error| MoveError::io(&original, error);
        if record.method == Method::ToolSetting {
            npm::set(&self.rules, &self.home, None)?;
        } else {
            let new = record.beside("new");
            match place {
                Place::Nothing => fs::create_dir(&original).map_err(io)?,
                Place::OurLink => {
                    if !is_folder(&new) {
                        fs::create_dir(&new).map_err(io)?;
                    }
                    change::replace_link(&self.rules, &original, &record.link_target, &new).map_err(io)?;
                }
                _ => return Err(MoveError::Refused("There is already a local folder.".into())),
            }
            record.stand_in = original.symlink_metadata().ok().map(|meta| meta.ino());
        }
        record.state = if record.kind == Kind::Cache { State::TemporaryLocal } else { State::Lost };
        store.save(&record)
    }
}

/// A folder that the user located may be anywhere, and gets no ID file beside it.
fn write_id_file_if_ours(record: &Record) -> Result<()> {
    let folder = record.link_target.parent();
    if folder.is_some_and(|folder| folder.ends_with(Path::new(FOLDER).join(&record.move_id))) {
        write_id_file(record)
    } else {
        Ok(())
    }
}
