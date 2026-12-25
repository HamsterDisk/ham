//! Cleaning: moving Safe items to the Trash, and putting them back.
//!
//! This is the only module that changes anything on disk. It never deletes: an
//! item that the Trash refuses stays where it is. Each item is checked against
//! the safety rules twice, for the preview and again right before it is moved.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::platform;
use crate::rules::{Category, Class, Label, Rules};
use crate::scan::{CancelToken, ScanError, ScanOptions, scan};
use crate::tree::SafeFolder;
use crate::volume::volume;

/// Where the last clean is recorded, in the home folder.
const RECORD: &str = "Library/Application Support/HamsterDisk/last-clean.json";

/// Finder's own files, not worth a line in the preview.
const IGNORED: &[&str] = &[".DS_Store", ".localized"];

/// Something that can take an item without destroying it.
pub trait Trash {
    /// Moves `path` to the Trash and returns where it is now. Must fail, and
    /// leave the item alone, if there is no Trash for it.
    fn trash(&self, path: &Path) -> io::Result<PathBuf>;
}

/// The Trash of macOS.
pub struct SystemTrash;

impl Trash for SystemTrash {
    fn trash(&self, path: &Path) -> io::Result<PathBuf> {
        platform::move_to_trash(path)
    }
}

/// One line of the preview. Only `plan` can make one.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub path: PathBuf,
    pub is_folder: bool,
    pub allocated: u64,
    /// The part of `allocated` that no clone, snapshot or hard link shares.
    pub frees_at_least: u64,
    pub files: u64,
    pub last_used: Option<i64>,
    pub category: Category,
    pub reason: &'static str,
    #[serde(skip)]
    identity: (u64, u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOutReason {
    InUse,
    /// It belongs to another user of this Mac, or to macOS.
    NotYours,
}

/// A Safe item that can't be cleaned now.
#[derive(Debug, Clone, Serialize)]
pub struct LeftOut {
    pub path: PathBuf,
    pub allocated: u64,
    pub reason: LeftOutReason,
    /// The program that uses it.
    pub used_by: Option<String>,
}

/// The preview of a clean, biggest items first.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub items: Vec<Item>,
    pub left_out: Vec<LeftOut>,
}

impl Plan {
    pub fn allocated(&self) -> u64 {
        self.items.iter().map(|item| item.allocated).sum()
    }
    pub fn frees_at_least(&self) -> u64 {
        self.items.iter().map(|item| item.frees_at_least).sum()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Moved {
    pub path: PathBuf,
    pub trashed_to: PathBuf,
    pub allocated: u64,
    /// Shows that the item in the Trash is still the same one.
    inode: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Kept {
    pub path: PathBuf,
    pub reason: String,
}

/// What really happened.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub moved: Vec<Moved>,
    /// Items that stayed where they were, and why.
    pub kept: Vec<Kept>,
    /// Free space on the home folder's disk, before and after.
    pub free_before: u64,
    pub free_after: u64,
}

impl Report {
    pub fn allocated(&self) -> u64 {
        self.moved.iter().map(|moved| moved.allocated).sum()
    }
}

#[derive(Debug)]
pub enum CleanError {
    Protected(PathBuf, &'static str),
    Unreadable(PathBuf, io::Error),
    NotAFolder(PathBuf),
    Cancelled,
    /// Run with `sudo`, the checks on who owns an item would mean nothing.
    Root,
    /// Can't tell which items are in use.
    UseUnknown(io::Error),
    /// Can't save what is needed to put the items back.
    NoRecord(io::Error),
    NothingToPutBack,
}

impl fmt::Display for CleanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CleanError::Protected(path, why) => {
                write!(f, "{} is on the never touch list. {why}", path.display())
            }
            CleanError::Unreadable(path, error) => write!(f, "can't read {}: {error}", path.display()),
            CleanError::NotAFolder(path) => write!(f, "{} is not a file or folder", path.display()),
            CleanError::Cancelled => write!(f, "stopped, nothing was changed"),
            CleanError::Root => write!(f, "cleaning does not run as root, so run it without sudo"),
            CleanError::UseUnknown(error) => {
                write!(f, "can't check which items are in use, so nothing was changed: {error}")
            }
            CleanError::NoRecord(error) => {
                write!(f, "can't save what is needed to undo this, so nothing was changed: {error}")
            }
            CleanError::NothingToPutBack => write!(f, "there is no clean to undo"),
        }
    }
}

impl std::error::Error for CleanError {}

impl From<ScanError> for CleanError {
    fn from(error: ScanError) -> Self {
        match error {
            ScanError::NotAFolder(path) => CleanError::NotAFolder(path),
            ScanError::Unreadable(path, error) => CleanError::Unreadable(path, error),
        }
    }
}

/// Finds the Safe items in `targets` and measures them. Changes nothing.
pub fn plan(targets: &[PathBuf], home: &Path, cancel: &CancelToken) -> Result<Plan, CleanError> {
    refuse_root()?;
    let home = resolve(home)?;
    let rules = Rules::new(&home);
    let mut items: Vec<Item> = Vec::new();
    for target in targets {
        // From here on only the real path counts, whatever links led to it.
        let target = resolve(target)?;
        let meta =
            target.symlink_metadata().map_err(|error| CleanError::Unreadable(target.clone(), error))?;
        let class = rules.classify_path(&target, meta.is_dir(), true);
        if class.label == Label::DontTouch {
            return Err(CleanError::Protected(target, class.reason));
        }
        if meta.is_dir() {
            items.extend(safe_folders(&target, &home, &rules, cancel)?);
        } else if meta.is_file() && class.label == Label::Safe {
            items.extend(file_item(&target, &meta, class));
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let mut last: Option<PathBuf> = None;
    items.retain(|item| {
        let covered = last.as_ref().is_some_and(|last| item.path.starts_with(last));
        if !covered {
            last = Some(item.path.clone());
        }
        !covered
    });
    items.sort_by_key(|item| std::cmp::Reverse(item.allocated));

    let mut in_use = users_of(&items)?;
    let mut left_out = Vec::new();
    items.retain(|item| {
        let used_by = in_use.remove(&item.path);
        let is_mine = item.path.symlink_metadata().is_ok_and(|meta| meta.uid() == user());
        let reason = match (is_mine, &used_by) {
            (false, _) => LeftOutReason::NotYours,
            (true, Some(_)) => LeftOutReason::InUse,
            (true, None) => return true,
        };
        left_out.push(LeftOut { path: item.path.clone(), allocated: item.allocated, reason, used_by });
        false
    });
    Ok(Plan { items, left_out })
}

/// Moves previewed items to the Trash. An item that is no longer what the
/// preview showed, or no longer Safe, is kept. `on_item` is called with the
/// number of items dealt with so far.
pub fn clean(
    items: &[Item],
    home: &Path,
    trash: &dyn Trash,
    on_item: &mut dyn FnMut(usize),
) -> Result<Report, CleanError> {
    refuse_root()?;
    let home = resolve(home)?;
    let rules = Rules::new(&home);
    let in_use = users_of(items)?;
    let free = || volume(&home).map_or(0, |volume| volume.free);
    let mut report = Report { free_before: free(), ..Report::default() };
    if items.is_empty() {
        report.free_after = report.free_before;
        return Ok(report);
    }
    // Also proves that the record can be written, before anything is moved.
    save_record(&home, &report.moved).map_err(CleanError::NoRecord)?;

    for (number, item) in items.iter().enumerate() {
        let result = match in_use.get(&item.path) {
            Some(name) => Err(format!("{name} is using it")),
            None => check_again(item, &home, &rules)
                .and_then(|()| trash.trash(&item.path).map_err(|error| error.to_string())),
        };
        match result {
            Ok(trashed_to) => {
                let (path, allocated) = (item.path.clone(), item.allocated);
                report.moved.push(Moved { path, trashed_to, allocated, inode: item.identity.1 });
                if let Err(error) = save_record(&home, &report.moved) {
                    // Moving more without a way back would break the promise.
                    let rest = items[number + 1..].iter();
                    report.kept.extend(rest.map(|item| Kept {
                        path: item.path.clone(),
                        reason: format!("stopped, because the undo record could not be saved: {error}"),
                    }));
                    break;
                }
            }
            Err(reason) => report.kept.push(Kept { path: item.path.clone(), reason }),
        }
        on_item(number + 1);
    }
    report.free_after = free();
    Ok(report)
}

/// Undoes the last clean: moves its items from the Trash to where they were.
/// Never replaces anything that is there now.
pub fn put_back(home: &Path) -> Result<Report, CleanError> {
    refuse_root()?;
    let home = resolve(home)?;
    let rules = Rules::new(&home);
    let text = fs::read(home.join(RECORD)).map_err(|_| CleanError::NothingToPutBack)?;
    let record: Vec<Moved> = serde_json::from_slice(&text).map_err(|_| CleanError::NothingToPutBack)?;
    if record.is_empty() {
        return Err(CleanError::NothingToPutBack);
    }
    let free = || volume(&home).map_or(0, |volume| volume.free);
    let mut report = Report { free_before: free(), ..Report::default() };
    let mut remaining = Vec::new();
    for moved in record {
        match put_one_back(&moved, &rules) {
            Ok(()) => report.moved.push(moved),
            Err(reason) => {
                report.kept.push(Kept { path: moved.path.clone(), reason });
                remaining.push(moved);
            }
        }
    }
    save_record(&home, &remaining).map_err(CleanError::NoRecord)?;
    report.free_after = free();
    Ok(report)
}

fn put_one_back(moved: &Moved, rules: &Rules) -> Result<(), String> {
    let meta = match moved.trashed_to.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err("it is no longer in the Trash".into());
        }
        Err(error) => return Err(format!("can't look in the Trash: {error}")),
    };
    if meta.ino() != moved.inode {
        return Err("the item in the Trash is a different one".into());
    }
    let parent = moved.path.parent().ok_or("it has no folder to go to")?;
    if parent.canonicalize().ok().as_deref() != Some(parent) {
        return Err("the folder it was in is gone".into());
    }
    if rules.classify_path(&moved.path, meta.is_dir(), false).label == Label::DontTouch {
        return Err("its old place is on the never touch list".into());
    }
    platform::rename_without_replacing(&moved.trashed_to, &moved.path).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            "there is a new item with this name now".into()
        } else {
            error.to_string()
        }
    })
}

/// The outermost folders in `target` that are Safe as a whole, and the loose
/// files of folders that must stay themselves, such as `~/Library/Caches`.
fn safe_folders(
    target: &Path,
    home: &Path,
    rules: &Rules,
    cancel: &CancelToken,
) -> Result<Vec<Item>, CleanError> {
    let options = ScanOptions { deep: true, ..ScanOptions::new(home) };
    let scan = scan(target, &options, cancel, &mut |_| {})?;
    if !scan.complete {
        return Err(CleanError::Cancelled);
    }
    let (safe, kept) = scan.safe_folders(&|path| rules.keeps_folder(path));
    let mut items = Vec::new();
    for SafeFolder { path, totals, class } in safe {
        let Ok(meta) = path.symlink_metadata() else { continue };
        if totals.files > 0 {
            items.push(Item {
                path,
                is_folder: true,
                allocated: totals.allocated,
                frees_at_least: totals.private,
                files: totals.files,
                last_used: totals.last_used,
                category: class.category,
                reason: class.reason,
                identity: (meta.dev(), meta.ino()),
            });
        }
    }
    for folder in kept {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let class = rules.classify_path(&path, false, true);
            if meta.is_file() && class.label == Label::Safe {
                items.extend(file_item(&path, &meta, class));
            }
        }
    }
    Ok(items)
}

fn file_item(path: &Path, meta: &Metadata, class: Class) -> Option<Item> {
    let allocated = meta.blocks() * 512;
    let ignored = path.file_name().is_some_and(|name| IGNORED.iter().any(|ignored| name == *ignored));
    if ignored || allocated == 0 || platform::is_cloud_only(meta) {
        return None;
    }
    let private = if meta.nlink() > 1 { 0 } else { platform::private_size(path).unwrap_or(0) };
    Some(Item {
        path: path.to_path_buf(),
        is_folder: false,
        allocated,
        frees_at_least: private.min(allocated),
        files: 1,
        last_used: Some(meta.atime().max(meta.mtime())),
        category: class.category,
        reason: class.reason,
        identity: (meta.dev(), meta.ino()),
    })
}

/// Everything the preview promised, checked on the disk as it is now.
fn check_again(item: &Item, home: &Path, rules: &Rules) -> Result<(), String> {
    const CHANGED: &str = "it changed since the preview";
    let path = &item.path;
    let meta = path.symlink_metadata().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "it is already gone".to_owned(),
        _ => error.to_string(),
    })?;
    if (meta.dev(), meta.ino()) != item.identity || meta.is_symlink() || meta.is_dir() != item.is_folder {
        return Err(CHANGED.into());
    }
    if path.canonicalize().ok().as_ref() != Some(path) {
        return Err(CHANGED.into());
    }
    if meta.uid() != user() {
        return Err("it belongs to another user".into());
    }
    if rules.keeps_folder(path) {
        return Err("apps expect this folder to exist".into());
    }
    if !item.is_folder {
        let is_safe = rules.classify_path(path, false, true).label == Label::Safe;
        return if is_safe { Ok(()) } else { Err("it is no longer Safe".into()) };
    }
    let options = ScanOptions { deep: true, ..ScanOptions::new(home) };
    let scan =
        scan(path, &options, &CancelToken::default(), &mut |_| {}).map_err(|error| error.to_string())?;
    if scan.is_safe() { Ok(()) } else { Err("it now holds something that is not Safe".into()) }
}

/// The items that a running program has open, with the name of one program.
fn users_of(items: &[Item]) -> Result<HashMap<PathBuf, String>, CleanError> {
    if items.is_empty() {
        return Ok(HashMap::new());
    }
    let open = platform::open_files().map_err(CleanError::UseUnknown)?;
    let mut used = HashMap::new();
    let wanted: std::collections::HashSet<&Path> = items.iter().map(|item| &*item.path).collect();
    for (program, path) in open {
        for folder in path.ancestors() {
            if wanted.contains(folder) {
                used.entry(folder.to_path_buf()).or_insert_with(|| program.clone());
            }
        }
    }
    Ok(used)
}

/// Replaces the record in one step, so that a crash never leaves half of one.
fn save_record(home: &Path, moved: &[Moved]) -> io::Result<()> {
    let path = home.join(RECORD);
    let folder = path.parent().expect("the record is in a folder");
    fs::create_dir_all(folder)?;
    let new = folder.join("last-clean.json.new");
    fs::write(&new, serde_json::to_vec_pretty(moved)?)?;
    fs::rename(new, path)
}

fn resolve(path: &Path) -> Result<PathBuf, CleanError> {
    path.canonicalize().map_err(|error| CleanError::Unreadable(path.to_path_buf(), error))
}

fn user() -> u32 {
    // SAFETY: always succeeds and has no arguments.
    unsafe { libc::geteuid() }
}

fn refuse_root() -> Result<(), CleanError> {
    if user() == 0 { Err(CleanError::Root) } else { Ok(()) }
}
