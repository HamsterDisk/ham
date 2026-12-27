//! The parallel scanner. It lists folders and reads item details, and never
//! follows a symlink. Only a deep scan opens files, and only CACHEDIR.TAG ones.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::platform;
use crate::rules::{Class, Rules, has_cache_tag};
use crate::tree::{Dir, FileRecord, Scan, SkipReason, Totals, ViewNode, ViewOptions, roll_up, view};

/// What `ScanOptions::quiet` starts with.
static QUIET: AtomicBool = AtomicBool::new(false);

/// Decides for all scans that start from now on whether macOS may ask the user
/// about single folders, see `ScanOptions::quiet`.
pub fn stay_quiet(quiet: bool) {
    QUIET.store(quiet, Ordering::Relaxed);
}

const DATA_VOLUME: &str = "/System/Volumes/Data";

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// The user's home folder, for the safety rules.
    pub home: PathBuf,
    pub threads: usize,
    /// Slower. Also finds out how much space deleting each file would really
    /// free, and which folders were marked as caches by the program that made them.
    pub deep: bool,
    /// Files at least this big are listed one by one. Smaller ones are added up
    /// per folder, which keeps memory use low on disks with millions of files.
    pub big_file: u64,
    pub progress_every: Duration,
    /// How much of the map each progress report carries.
    pub partial_view: ViewOptions,
    /// For a scan that nobody waits for: macOS runs it on the efficient cores and
    /// lets every other program use the disk first.
    pub background: bool,
    /// Leaves out the folders that macOS asks the user about, such as Documents, so
    /// that no question comes up. The folder that the scan starts with always counts.
    pub quiet: bool,
}

impl ScanOptions {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        ScanOptions {
            home: home.into(),
            threads: thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 16),
            deep: false,
            big_file: 1024 * 1024,
            progress_every: Duration::from_millis(400),
            partial_view: ViewOptions::default(),
            background: false,
            quiet: QUIET.load(Ordering::Relaxed),
        }
    }
}

/// Clone it, hand one copy to the scan, and call `cancel` on the other.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// What the scan has found so far.
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub folders: usize,
    pub files: u64,
    pub allocated: u64,
    pub skipped: usize,
    pub root: ViewNode,
}

#[derive(Debug)]
pub enum ScanError {
    NotAFolder(PathBuf),
    Unreadable(PathBuf, io::Error),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::NotAFolder(path) => write!(f, "{} is not a folder", path.display()),
            ScanError::Unreadable(path, error) => write!(f, "can't read {}: {error}", path.display()),
        }
    }
}

impl std::error::Error for ScanError {}

struct Task {
    id: u32,
    path: PathBuf,
    class: Class,
}

struct State {
    dirs: Vec<Dir>,
    queue: Vec<Task>,
    /// Folders being read right now.
    active: usize,
    /// Threads still running.
    running: usize,
    hard_links: Vec<HardLink>,
}

/// One of the names of a file that has several.
struct HardLink {
    file: (u64, u64),
    folder: u32,
    allocated: u64,
    /// The name that the scan came across first, and counted.
    counted: bool,
}

struct Shared<'a> {
    state: Mutex<State>,
    work: Condvar,
    finished: Condvar,
    hard_links: Mutex<HashSet<(u64, u64)>>,
    devices: Vec<u64>,
    /// Folders that macOS also shows elsewhere on the same disk.
    aliases: HashSet<PathBuf>,
    rules: Rules,
    big_file: u64,
    deep: bool,
    background: bool,
    quiet: bool,
    cancel: &'a CancelToken,
}

/// Scans `start` and everything below it on the same volume. Blocks until done;
/// `on_progress` is called on this thread with partial results.
///
/// After a cancel it returns what was found so far, with `complete` set to false.
pub fn scan(
    start: &Path,
    options: &ScanOptions,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<Scan, ScanError> {
    platform::read_without_side_effects();
    let unreadable = |error| ScanError::Unreadable(start.to_path_buf(), error);
    // Only the starting point may be a symlink: the user picked it.
    let root = fs::canonicalize(start).map_err(unreadable)?;
    let meta = fs::symlink_metadata(&root).map_err(unreadable)?;
    if !meta.is_dir() {
        return Err(ScanError::NotAFolder(root));
    }

    let home = fs::canonicalize(&options.home).unwrap_or_else(|_| options.home.clone());
    let rules = Rules::new(&home);
    let class = rules.classify_path(&root, true, options.deep);
    let mut root_dir = Dir::new(root.to_string_lossy().into(), 0, class);
    root_dir.own.allocated = meta.blocks() * 512;
    root_dir.inode = meta.ino();

    let threads = options.threads.max(1);
    let shared = Shared {
        state: Mutex::new(State {
            dirs: vec![root_dir],
            queue: vec![Task { id: 0, path: root.clone(), class }],
            active: 0,
            running: threads,
            hard_links: Vec::new(),
        }),
        work: Condvar::new(),
        finished: Condvar::new(),
        hard_links: Mutex::default(),
        devices: starting_volume(meta.dev()),
        aliases: if Path::new(DATA_VOLUME).starts_with(&root) && root != Path::new(DATA_VOLUME) {
            data_volume_aliases()
        } else {
            HashSet::new()
        },
        rules,
        big_file: options.big_file,
        deep: options.deep,
        background: options.background,
        quiet: options.quiet,
        cancel,
    };

    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| worker(&shared));
        }
        let mut state = lock(&shared.state);
        while state.running > 0 {
            let (guard, wait) = shared
                .finished
                .wait_timeout(state, options.progress_every)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if wait.timed_out() && state.running > 0 {
                let progress = partial(&state.dirs, options);
                drop(state);
                on_progress(progress);
                state = lock(&shared.state);
            }
        }
    });

    let mut state = shared.state.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
    settle_hard_links(&mut state);
    let complete = state.queue.is_empty() && !cancel.is_cancelled();
    Ok(Scan::new(state.dirs, complete, options.deep))
}

/// Which name of a hard-linked file gets counted depends on which thread is first,
/// so it differs from scan to scan. For comparing two scans, such a file belongs to
/// the innermost folder that holds all its names. `Dir::shift` says what that changes.
fn settle_hard_links(state: &mut State) {
    let mut files: HashMap<(u64, u64), u32> = HashMap::new();
    for link in &state.hard_links {
        let shared = files.entry(link.file).or_insert(link.folder);
        // A folder always has a higher number than the one it is in.
        let mut other = link.folder;
        while *shared != other {
            let deeper = if *shared > other { &mut *shared } else { &mut other };
            *deeper = state.dirs[*deeper as usize].parent;
        }
    }
    for link in state.hard_links.iter().filter(|link| link.counted) {
        state.dirs[link.folder as usize].shift -= link.allocated as i64;
        state.dirs[files[&link.file] as usize].shift += link.allocated as i64;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn partial(dirs: &[Dir], options: &ScanOptions) -> Progress {
    let rolled = roll_up(dirs);
    Progress {
        folders: dirs.len(),
        files: rolled[0].totals.files,
        allocated: rolled[0].totals.allocated,
        skipped: dirs.iter().filter(|dir| dir.skipped.is_some()).count(),
        root: view(dirs, &rolled, 0, options.deep, &options.partial_view),
    }
}

/// The macOS startup disk is two volumes shown as one: a read-only system volume
/// at `/`, and the Data volume. A scan that starts on the first covers both.
fn starting_volume(device: u64) -> Vec<u64> {
    let mut devices = vec![device];
    let device_of = |path: &str| fs::symlink_metadata(path).map(|meta| meta.dev()).ok();
    if device_of("/") == Some(device)
        && let Some(data) = device_of(DATA_VOLUME)
        && data != device
    {
        devices.push(data);
    }
    devices
}

/// Folders on the Data volume that also appear at their usual place, such as
/// `/Users`. They are counted there, so skip them under `/System/Volumes/Data`.
fn data_volume_aliases() -> HashSet<PathBuf> {
    fs::read_to_string("/usr/share/firmlinks")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split('\t').nth(1))
        .map(|target| Path::new(DATA_VOLUME).join(target))
        .collect()
}

/// Reports the thread as finished even if it panics, so the scan never hangs.
struct Running<'a, 'b>(&'a Shared<'b>);

impl Drop for Running<'_, '_> {
    fn drop(&mut self) {
        lock(&self.0.state).running -= 1;
        self.0.work.notify_all();
        self.0.finished.notify_all();
    }
}

fn worker(shared: &Shared) {
    let running = Running(shared);
    platform::read_without_side_effects();
    if shared.background {
        platform::stay_in_the_background();
    }
    let mut state = lock(&shared.state);
    loop {
        if shared.cancel.is_cancelled() {
            break;
        }
        if let Some(task) = state.queue.pop() {
            state.active += 1;
            drop(state);
            let found = read_folder(shared, &task);
            state = lock(&shared.state);
            commit(&mut state, task, found);
            state.active -= 1;
            shared.work.notify_all();
        } else if state.active == 0 {
            break;
        } else {
            state = shared.work.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
    drop(state);
    drop(running);
}

#[derive(Default)]
struct Found {
    small: Totals,
    files: Vec<FileRecord>,
    folders: Vec<(Dir, Option<PathBuf>)>,
    skipped: Option<SkipReason>,
    hard_links: Vec<HardLink>,
    /// Set if the contents say more about this folder than its name does.
    class: Option<Class>,
}

/// Adds a folder's contents to the tree. Its subfolders get consecutive numbers
/// that are higher than its own, which `roll_up` relies on.
fn commit(state: &mut State, task: Task, found: Found) {
    let first = state.dirs.len() as u32;
    state.hard_links.extend(found.hard_links);
    let dir = &mut state.dirs[task.id as usize];
    dir.own.add(&found.small);
    dir.files = found.files;
    dir.skipped = found.skipped;
    dir.class = found.class.unwrap_or(dir.class);
    dir.first_child = first;
    dir.child_count = found.folders.len() as u32;
    for (mut child, path) in found.folders {
        child.parent = task.id;
        let id = state.dirs.len() as u32;
        if let Some(path) = path {
            state.queue.push(Task { id, path, class: child.class });
        }
        state.dirs.push(child);
    }
}

fn read_folder(shared: &Shared, task: &Task) -> Found {
    let mut found = Found::default();
    let entries = match fs::read_dir(&task.path) {
        Ok(entries) => entries,
        Err(error) => {
            found.skipped = skip_reason(&error);
            return found;
        }
    };

    let mut items: Vec<(PathBuf, Metadata)> = Vec::new();
    for entry in entries {
        if shared.cancel.is_cancelled() {
            return found;
        }
        // `DirEntry::metadata` describes a symlink itself, not its target.
        match entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) {
            Ok(item) => items.push(item),
            Err(error) => found.skipped = found.skipped.or(skip_reason(&error)),
        }
    }

    let names: HashSet<&OsStr> = items.iter().filter_map(|(path, _)| path.file_name()).collect();
    let has_sibling = |name: &str| names.contains(OsStr::new(name));

    let is_tagged = || shared.deep && has_cache_tag(&task.path);
    let class = shared.rules.by_contents(&task.path, task.class, &has_sibling, &is_tagged);
    found.class = Some(class);

    for (path, meta) in &items {
        let name: Box<str> = path.file_name().unwrap_or_default().to_string_lossy().into();
        let is_dir = meta.is_dir();
        if is_dir && shared.aliases.contains(path) {
            continue;
        }
        let class = shared.rules.classify(path, is_dir, class, &has_sibling);

        if is_dir {
            let mut dir = Dir::new(name, 0, class);
            dir.inode = meta.ino();
            if shared.quiet && shared.rules.makes_macos_ask(path) {
                dir.skipped = Some(SkipReason::NotAsked);
            } else if !shared.devices.contains(&meta.dev()) {
                dir.skipped = Some(SkipReason::OtherVolume);
            } else {
                dir.own.allocated = meta.blocks() * 512;
                if platform::is_cloud_only(meta) {
                    dir.skipped = Some(SkipReason::CloudOnly);
                }
            }
            let descend = dir.skipped.is_none().then(|| path.clone());
            found.folders.push((dir, descend));
            continue;
        }

        let counted_before =
            meta.is_file() && meta.nlink() > 1 && !lock(&shared.hard_links).insert((meta.dev(), meta.ino()));
        let allocated = if counted_before { 0 } else { meta.blocks() * 512 };
        let has_other_names = meta.is_file() && meta.nlink() > 1;
        if has_other_names {
            found.hard_links.push(HardLink {
                file: (meta.dev(), meta.ino()),
                folder: task.id,
                allocated,
                counted: !counted_before,
            });
        }
        let private = if !shared.deep || allocated == 0 || meta.nlink() > 1 {
            // Another hard link would keep the contents, so promise nothing.
            0
        } else {
            platform::private_size(path).map_or(allocated, |size| size.min(allocated))
        };
        let totals = Totals {
            allocated,
            private,
            logical: if counted_before { 0 } else { meta.len() },
            files: 1,
            last_used: Some(meta.atime().max(meta.mtime())),
        };
        let external = if meta.is_symlink() { external_target(path) } else { None };
        // A cloud-only file is big by its logical size but uses no space here.
        if external.is_some() || totals.allocated >= shared.big_file {
            let inode = if has_other_names { 0 } else { meta.ino() };
            found.files.push(FileRecord { name, totals, class, external, inode });
        } else {
            found.small.add(&totals);
        }
    }
    found
}

fn skip_reason(error: &io::Error) -> Option<SkipReason> {
    match error.kind() {
        // Deleted while the scan was running.
        io::ErrorKind::NotFound => None,
        io::ErrorKind::PermissionDenied => Some(SkipReason::NoPermission),
        // What macOS answers when reading would download a cloud folder.
        _ if error.raw_os_error() == Some(libc::EDEADLK) => Some(SkipReason::CloudOnly),
        _ => Some(SkipReason::ReadError),
    }
}

/// Where a symlink points, if that is on another drive. Reads the link's text
/// only, so it works for a missing drive and never wakes a sleeping one.
fn external_target(link: &Path) -> Option<Box<str>> {
    let target = fs::read_link(link).ok()?;
    let mut parts = target.components();
    if parts.next() != Some(Component::RootDir)
        || parts.next() != Some(Component::Normal(OsStr::new("Volumes")))
    {
        return None;
    }
    let Some(Component::Normal(volume)) = parts.next() else { return None };
    // The startup disk is listed in /Volumes too, as a symlink to `/`.
    let is_startup_disk =
        fs::symlink_metadata(Path::new("/Volumes").join(volume)).is_ok_and(|meta| meta.is_symlink());
    (!is_startup_disk).then(|| target.to_string_lossy().into())
}
