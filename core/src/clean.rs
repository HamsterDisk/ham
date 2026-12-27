//! Cleaning: moving Safe items to the Trash, and putting them back.
//!
//! It never deletes: an item that the Trash refuses stays where it is. Each item is checked against
//! the safety rules twice, for the preview and again right before it is moved.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::change;
pub use crate::change::{SystemTrash, Trash};
use crate::moves::store::Lock;
use crate::moves::{MoveError, Moves, Record};
use crate::platform::{self, Program};
use crate::rules::{About, Category, Class, Label, Rules};
use crate::scan::{CancelToken, ScanError, ScanOptions, scan};
use crate::tree::SafeFolder;
use crate::volume::volume;

/// Where cleans are recorded, in the home folder.
const RECORD: &str = "Library/Application Support/HamsterDisk/cleans.json";
/// Where version 0.1 kept the last clean only.
const OLD_RECORD: &str = "Library/Application Support/HamsterDisk/last-clean.json";

/// Items up to this size are not worth a line either: they free nothing.
const TOO_SMALL: u64 = 16 * 1024;

/// Finder's own files, not worth a line in the preview.
const IGNORED: &[&str] = &[".DS_Store", ".localized"];

/// A project counts as active this long after somebody last worked on it.
pub const ACTIVE_DAYS: u32 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    /// Its Git repository.
    pub path: PathBuf,
    /// When its own files last changed, in seconds since 1970.
    pub last_worked: Option<i64>,
    /// Its folders are best left alone. Also true if nobody can tell.
    pub active: bool,
}

impl Project {
    /// The day somebody last worked on it, such as 2026-12-25.
    pub fn day(&self) -> Option<String> {
        let time = u64::try_from(self.last_worked?).ok()?;
        platform::local_time(time * 1000).split(' ').next().map(str::to_owned)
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
    #[serde(flatten)]
    pub about: About,
    /// Set for folders that tools made for a project, such as `node_modules`.
    pub project: Option<Project>,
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

/// A Safe item that can't be cleaned now, or all of those in the folder of one app.
#[derive(Debug, Clone, Serialize)]
pub struct LeftOut {
    pub path: PathBuf,
    pub items: usize,
    pub allocated: u64,
    pub reason: LeftOutReason,
    /// The program that uses it.
    pub used_by: Option<String>,
    /// The running apps that use it. Quitting all of them sets it free.
    pub apps: Vec<PathBuf>,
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
    pub(crate) inode: u64,
    /// Set for the data of an uninstalled app that was on a drive. `path` is its
    /// place there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<Record>>,
}

impl Moved {
    /// Where the user knows it from.
    pub fn place(&self) -> &Path {
        self.record.as_ref().map_or(&self.path, |record| &record.original_path)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Kept {
    pub path: PathBuf,
    pub reason: String,
}

/// An earlier clean or uninstall that can still be undone, at least in part.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PastClean {
    /// When it began, in milliseconds since 1970. Also its name.
    pub id: u64,
    pub moved: Vec<Moved>,
    /// The app that was uninstalled. `None` for a clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl PastClean {
    /// When it began, in local time.
    pub fn when(&self) -> String {
        platform::local_time(self.id)
    }
    pub fn allocated(&self) -> u64 {
        self.moved.iter().map(|moved| moved.allocated).sum()
    }
}

/// What really happened.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// The clean that was made or undone, for `put_back`.
    pub id: u64,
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
    /// Can't read or save what is needed to put items back.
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
            CleanError::Root => write!(f, "this does not run as root, so run it without sudo"),
            CleanError::UseUnknown(error) => {
                write!(f, "can't check which items are in use, so nothing was changed: {error}")
            }
            CleanError::NoRecord(error) => {
                write!(f, "the record for undoing can't be used, so nothing was changed: {error}")
            }
            CleanError::NothingToPutBack => write!(f, "there is nothing to undo"),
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
    items.retain(|item| item.allocated > TOO_SMALL);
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
    let mut projects = HashMap::new();
    for item in &mut items {
        let Some(path) = rules.project_of(&item.path) else { continue };
        let project = projects.entry(path).or_insert_with_key(|path| project(path, &rules, cancel));
        item.project = Some(project.clone());
    }
    if cancel.is_cancelled() {
        return Err(CleanError::Cancelled);
    }

    let in_use = users_of(&items, &rules)?;
    let mut left_out: Vec<LeftOut> = Vec::new();
    items.retain(|item| {
        let is_mine = item.path.symlink_metadata().is_ok_and(|meta| meta.uid() == user());
        let (path, reason, users) = match (is_mine, in_use.get(&item.path)) {
            (false, _) => (item.path.clone(), LeftOutReason::NotYours, None),
            (true, Some(users)) => (unit(&item.path, &rules), LeftOutReason::InUse, Some(users.clone())),
            (true, None) => return true,
        };
        // One line for everything that quitting an app would add.
        match left_out.iter_mut().find(|left_out| left_out.path == path && left_out.reason == reason) {
            Some(same) => {
                same.items += 1;
                same.allocated += item.allocated;
            }
            None => {
                let (used_by, apps) = users.map(|users| (users.name, users.apps)).unzip();
                let (items, allocated, apps) = (1, item.allocated, apps.unwrap_or_default());
                left_out.push(LeftOut { path, items, allocated, reason, used_by, apps });
            }
        }
        false
    });
    left_out.sort_by_key(|left_out| std::cmp::Reverse(left_out.allocated));
    Ok(Plan { items, left_out })
}

fn project(path: &Path, rules: &Rules, cancel: &CancelToken) -> Project {
    // Git writes here with every commit, checkout and pull.
    let git = path.join(".git/logs/HEAD").symlink_metadata().ok().map(|meta| meta.mtime());
    let last_worked = git.max(newest_change(path, rules, cancel));
    let limit = (now() / 1000) as i64 - i64::from(ACTIVE_DAYS) * 24 * 60 * 60;
    Project { path: path.to_path_buf(), last_worked, active: last_worked.is_none_or(|time| time > limit) }
}

/// When a project's own files last changed. What tools put into it doesn't count:
/// those dates tell when something was installed or built.
fn newest_change(folder: &Path, rules: &Rules, cancel: &CancelToken) -> Option<i64> {
    const NOT_OWN: &[&str] = &[".git", ".DS_Store", ".venv", "venv", "vendor", "dist", "build"];
    let mut newest = None;
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if cancel.is_cancelled() {
            break;
        }
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let (name, Ok(meta)) = (entry.file_name(), entry.metadata()) else { continue };
            let own =
                name.to_str().is_none_or(|name| !NOT_OWN.contains(&name) && !rules.is_project_part(name));
            if own && meta.is_dir() {
                folders.push(entry.path());
            } else if own && meta.is_file() {
                newest = newest.max(Some(meta.mtime()));
            }
        }
    }
    newest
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
    let in_use = users_of(items, &rules)?;
    let free = || volume(&home).map_or(0, |volume| volume.free);
    let mut report = Report { free_before: free(), ..Report::default() };
    if items.is_empty() {
        report.free_after = report.free_before;
        return Ok(report);
    }
    let mut ledger = Ledger::begin(&home, None)?;
    report.id = ledger.id;

    for (number, item) in items.iter().enumerate() {
        let result = match in_use.get(&item.path) {
            Some(users) => Err(format!("{} is using it", users.name)),
            None => check_again(item, &home, &rules)
                .and_then(|()| change::trash(&rules, trash, &item.path).map_err(|error| error.to_string())),
        };
        match result {
            Ok(trashed_to) => {
                let (path, allocated) = (item.path.clone(), item.allocated);
                let moved = Moved { path, trashed_to, allocated, inode: item.identity.1, record: None };
                report.moved.push(moved.clone());
                if let Err(error) = ledger.add(moved) {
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

/// Writes down what goes to the Trash, item by item, so that it can come back.
pub(crate) struct Ledger {
    home: PathBuf,
    history: Vec<PastClean>,
    pub id: u64,
    _lock: Lock,
}

/// Held while the record changes. The app and `ham` can run at the same time, and
/// each would write over what the other one added.
fn lock_history(home: &Path) -> Result<Lock, CleanError> {
    Lock::named(home, "cleans.lock").map_err(|error| {
        CleanError::NoRecord(match error {
            MoveError::Busy => io::Error::other("another clean is running, so wait until it is done"),
            MoveError::Io(_, error) => error,
            error => io::Error::other(error),
        })
    })
}

impl Ledger {
    /// Also proves that the record can be written, before anything is moved.
    pub fn begin(home: &Path, app: Option<String>) -> Result<Self, CleanError> {
        let lock = lock_history(home)?;
        let mut history = load_history(home).map_err(CleanError::NoRecord)?;
        let last = history.last().map_or(0, |clean| clean.id);
        let id = now().max(last + 1);
        history.push(PastClean { id, moved: Vec::new(), app });
        save_history(home, &history).map_err(CleanError::NoRecord)?;
        Ok(Ledger { home: home.to_path_buf(), history, id, _lock: lock })
    }

    pub fn add(&mut self, moved: Moved) -> io::Result<()> {
        self.history.last_mut().expect("added at the start").moved.push(moved);
        save_history(&self.home, &self.history)
    }
}

/// The cleans and uninstalls that can still be undone, the latest last. Items that are no longer
/// in the Trash are left out.
pub fn history(home: &Path) -> Result<Vec<PastClean>, CleanError> {
    let mut history = load_history(&resolve(home)?).map_err(CleanError::NoRecord)?;
    for clean in &mut history {
        clean.moved.retain(is_in_trash);
    }
    history.retain(|clean| !clean.moved.is_empty());
    Ok(history)
}

/// Undoes a clean or an uninstall, or the latest clean: moves its items from the Trash to where they
/// were. Never replaces anything that is there now.
pub fn put_back(home: &Path, id: Option<u64>) -> Result<Report, CleanError> {
    refuse_root()?;
    let home = resolve(home)?;
    let rules = Rules::new(&home);
    let _history_lock = lock_history(&home)?;
    let mut history = load_history(&home).map_err(CleanError::NoRecord)?;
    let can_undo = |clean: &PastClean| clean.app.is_none() && clean.moved.iter().any(is_in_trash);
    let past = match id {
        Some(id) => history.iter_mut().find(|clean| clean.id == id),
        None => history.iter_mut().rev().find(|clean| can_undo(clean)),
    }
    .filter(|clean| !clean.moved.is_empty())
    .ok_or(CleanError::NothingToPutBack)?;

    let free = || volume(&home).map_or(0, |volume| volume.free);
    let mut report = Report { id: past.id, free_before: free(), ..Report::default() };
    // No other program may move folders while an app gets its data back.
    let moves = match past.app {
        Some(_) => Some(Moves::new(&home).map_err(|error| CleanError::NoRecord(io::Error::other(error)))?),
        None => None,
    };
    let lock = moves.as_ref().map(Moves::lock).transpose();
    let _lock = lock.map_err(|error| CleanError::NoRecord(io::Error::other(error)))?;
    // The last one first: a link to a drive needs the folder that it was in.
    let mut left = Vec::new();
    for moved in std::mem::take(&mut past.moved).into_iter().rev() {
        let result = match (&moved.record, &moves) {
            (Some(record), Some(moves)) => put_back_on_drive(&moved, record, &rules, moves),
            _ => put_one_back(&moved, &rules),
        };
        match result {
            Ok(()) => report.moved.push(moved),
            Err(reason) => {
                report.kept.push(Kept { path: moved.place().to_path_buf(), reason });
                left.push(moved);
            }
        }
    }
    left.reverse();
    past.moved = left;
    if let Some(moves) = &moves {
        // What waited for its drive never went away, so it only needs its link.
        for (record, result) in moves.take_back_waiting(past.id) {
            if let Err(error) = result {
                report.kept.push(Kept { path: record.original_path, reason: error.to_string() });
            }
        }
    }
    save_history(&home, &history).map_err(CleanError::NoRecord)?;
    report.free_after = free();
    Ok(report)
}

/// Also true if macOS won't say, so that nothing is forgotten by mistake.
fn is_in_trash(moved: &Moved) -> bool {
    let trashed_to = match &moved.record {
        // On a drive that is away, it may still be there.
        Some(record) => match record.now_at(&moved.trashed_to) {
            Some(path) => path,
            None => return true,
        },
        None => moved.trashed_to.clone(),
    };
    match trashed_to.symlink_metadata() {
        Ok(meta) => meta.ino() == moved.inode,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// Puts the data of an app back on its drive, and the link to it in its old place.
fn put_back_on_drive(moved: &Moved, record: &Record, rules: &Rules, moves: &Moves) -> Result<(), String> {
    let on_drive = |path: &Path| {
        record.now_at(path).ok_or_else(|| format!("connect the drive {} first", record.volume_name))
    };
    let there = Moved {
        path: on_drive(&moved.path)?,
        trashed_to: on_drive(&moved.trashed_to)?,
        record: None,
        ..moved.clone()
    };
    let link_target = on_drive(&record.link_target)?;
    moves.can_take_back(record).map_err(|error| error.to_string())?;
    put_one_back(&there, rules)?;
    moves.take_back(Record { link_target, ..record.clone() }).map_err(|error| error.to_string())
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
    let result = if rules.is_container(&moved.path) {
        change::put_container_back(rules, &moved.trashed_to, &moved.path)
    } else if rules.classify_path(&moved.path, meta.is_dir(), false).label == Label::DontTouch {
        return Err("its old place is on the never touch list".into());
    } else {
        change::rename(rules, &moved.trashed_to, &moved.path)
    };
    result.map_err(|error| {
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
                about: class.about,
                project: None,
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
        about: class.about,
        project: None,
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

/// What a program uses as a whole. An app that has any of its data open can open
/// the rest at any time, so for items in there it is the whole folder of the app.
fn unit(path: &Path, rules: &Rules) -> PathBuf {
    const APP_DATA: &str = "Library/Application Support/";
    let below_app = rules.inside_home(path).and_then(|inside| {
        let (_, below) = inside.strip_prefix(APP_DATA)?.split_once('/')?;
        Some(below.split('/').count())
    });
    path.ancestors().nth(below_app.unwrap_or(0)).unwrap_or(path).to_path_buf()
}

/// Who uses an item now.
#[derive(Clone)]
struct Users {
    /// One of them, by the name people know.
    name: String,
    /// Those that are apps. A program without an app can't be quit like one.
    apps: Vec<PathBuf>,
}

/// The items that running programs use.
fn users_of(items: &[Item], rules: &Rules) -> Result<HashMap<PathBuf, Users>, CleanError> {
    if items.is_empty() {
        return Ok(HashMap::new());
    }
    let open = platform::open_files().map_err(CleanError::UseUnknown)?;
    let units: Vec<PathBuf> = items.iter().map(|item| unit(&item.path, rules)).collect();
    let wanted: HashSet<&Path> = units.iter().map(PathBuf::as_path).collect();
    let mut programs: HashMap<&Path, Vec<&Program>> = HashMap::new();
    for (program, path) in &open {
        for folder in path.ancestors().filter(|folder| wanted.contains(folder)) {
            let programs = programs.entry(folder).or_default();
            if !programs.contains(&program) {
                programs.push(program);
            }
        }
    }
    let users = |programs: &Vec<&Program>| {
        let mut apps: Vec<PathBuf> =
            programs.iter().filter_map(|program| platform::app_of(program)).collect();
        apps.sort();
        apps.dedup();
        let app_name = apps.first().and_then(|app| app.file_stem());
        let name = app_name.map_or(programs[0].name.clone(), |name| name.to_string_lossy().into_owned());
        Users { name, apps }
    };
    let used: HashMap<&Path, Users> =
        programs.iter().map(|(folder, programs)| (*folder, users(programs))).collect();
    let in_use = items.iter().zip(&units);
    Ok(in_use.filter_map(|(item, unit)| Some((item.path.clone(), used.get(&**unit)?.clone()))).collect())
}

fn load_history(home: &Path) -> io::Result<Vec<PastClean>> {
    let read = |name: &str| match fs::read(home.join(name)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    // A record that can't be understood is an error: writing over it would lose
    // the way back for everything in it.
    if let Some(text) = read(RECORD)? {
        return Ok(serde_json::from_slice(&text)?);
    }
    let Some(text) = read(OLD_RECORD)? else { return Ok(Vec::new()) };
    let time = fs::metadata(home.join(OLD_RECORD))?.mtime();
    let moved = serde_json::from_slice(&text)?;
    Ok(vec![PastClean { id: u64::try_from(time).unwrap_or(0) * 1000, moved, app: None }])
}

/// Replaces the record in one step, so that a crash never leaves half of one.
fn save_history(home: &Path, history: &[PastClean]) -> io::Result<()> {
    let path = home.join(RECORD);
    let folder = path.parent().expect("the record is in a folder");
    fs::create_dir_all(folder)?;
    let new = folder.join("cleans.json.new");
    let mut file = fs::File::create(&new)?;
    file.write_all(&serde_json::to_vec_pretty(history)?)?;
    // Without this, a power cut could leave an empty record under the final name.
    file.sync_all()?;
    fs::rename(new, path)
}

fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |time| time.as_millis() as u64)
}

pub(crate) fn resolve(path: &Path) -> Result<PathBuf, CleanError> {
    path.canonicalize().map_err(|error| CleanError::Unreadable(path.to_path_buf(), error))
}

pub(crate) fn user() -> u32 {
    // SAFETY: always succeeds and has no arguments.
    unsafe { libc::geteuid() }
}

pub(crate) fn refuse_root() -> Result<(), CleanError> {
    if user() == 0 { Err(CleanError::Root) } else { Ok(()) }
}
