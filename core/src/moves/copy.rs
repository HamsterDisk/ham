//! Lists, copies and compares folders. It only ever writes to its own copy.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use super::MoveError;
use crate::change::{self, Trash};
use crate::platform;
use crate::rules::Rules;
use crate::scan::CancelToken;

const THREADS: usize = 4;
const CHUNK: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Kind {
    Folder,
    File,
    Link(PathBuf),
}

#[derive(Debug, Clone)]
pub(super) struct Entry {
    /// Relative to the folder. Empty for the folder itself.
    pub path: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub allocated: u64,
    pub modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
    /// The same for all names of one file.
    identity: (u64, u64),
    names: u64,
    compressed: bool,
    pub owner: u32,
}

impl Entry {
    /// The space this will need on the other drive.
    pub fn needs(&self) -> u64 {
        // The copy is not compressed.
        if self.compressed { self.size.max(self.allocated) } else { self.allocated }
    }
    /// True if nothing at all happened to the item between two looks at it.
    fn is_untouched(&self, before: &Entry) -> bool {
        match self.kind {
            // A folder's own dates change whenever something in it does.
            Kind::Folder => self.kind == before.kind && self.mode == before.mode,
            _ => {
                (&self.kind, self.size, self.modified, self.changed, self.identity)
                    == (&before.kind, before.size, before.modified, before.changed, before.identity)
            }
        }
    }
    /// True if a copy looks the same from the outside.
    fn looks_like(&self, original: &Entry) -> bool {
        let same = self.kind == original.kind && self.mode == original.mode;
        same && (self.kind != Kind::File || (self.size, self.modified) == (original.size, original.modified))
    }
}

/// Everything in a folder. A folder always comes before what is in it.
#[derive(Debug, Clone, Default)]
pub(super) struct Listing {
    pub entries: Vec<Entry>,
}

impl Listing {
    pub fn files(&self) -> u64 {
        self.entries.iter().filter(|entry| entry.kind == Kind::File).count() as u64
    }
    /// Counts a file with several names once.
    fn once(&self) -> impl Iterator<Item = &Entry> {
        let mut seen = HashSet::new();
        self.entries.iter().filter(move |entry| entry.names < 2 || seen.insert(entry.identity))
    }
    pub fn allocated(&self) -> u64 {
        self.once().map(|entry| entry.allocated).sum()
    }
    pub fn needs(&self) -> u64 {
        self.once().map(Entry::needs).sum()
    }
    /// Bytes to read, for the progress.
    pub fn bytes(&self) -> u64 {
        self.entries.iter().filter(|entry| entry.kind == Kind::File).map(|entry| entry.size).sum()
    }

    fn by_path(&self) -> HashMap<&Path, &Entry> {
        self.entries.iter().map(|entry| (&*entry.path, entry)).collect()
    }

    /// Files and links that are new or different since `before`. `None` if
    /// nothing changed, also nothing removed.
    pub fn changes_since(&self, before: &Listing) -> Option<HashSet<PathBuf>> {
        let old = before.by_path();
        let mut same = self.entries.len() == before.entries.len();
        let mut changed = HashSet::new();
        for entry in &self.entries {
            if !old.get(&*entry.path).is_some_and(|old| entry.is_untouched(old)) {
                same = false;
                changed.insert(entry.path.clone());
            }
        }
        (!same).then_some(changed)
    }

    /// One number for what the folder looks like. Finder's own files don't count.
    pub fn stamp(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        let mut entries: Vec<&Entry> =
            self.entries.iter().filter(|entry| !entry.path.ends_with(".DS_Store")).collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        for entry in entries {
            let (size, modified) =
                if entry.kind == Kind::File { (entry.size, entry.modified) } else { (0, (0, 0)) };
            let line = format!("{:?} {:?} {size} {modified:?}\n", entry.path, entry.kind);
            hasher.update(line.as_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }

    /// When anything in the folder was last changed, in seconds since 1970.
    pub fn last_change(&self) -> i64 {
        self.entries.iter().map(|entry| entry.modified.0).max().unwrap_or(0)
    }
}

/// Lists a folder. `check` sees each folder inside and can refuse the whole.
pub(super) fn list(
    root: &Path,
    cancel: &CancelToken,
    check: &dyn Fn(&Path) -> Result<(), MoveError>,
) -> Result<Listing, MoveError> {
    let device = root.symlink_metadata().map_err(|error| MoveError::io(root, error))?.dev();
    let mut listing = Listing::default();
    let mut queue = vec![PathBuf::new()];
    while let Some(folder) = queue.pop() {
        let full = root.join(&folder);
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            // It went away since its parent was read.
            Err(error) if error.kind() == io::ErrorKind::NotFound && !folder.as_os_str().is_empty() => {
                continue;
            }
            Err(error) => return Err(MoveError::io(&full, error)),
        };
        check(&full)?;
        listing.entries.push(entry(folder.clone(), Kind::Folder, &meta));
        for item in fs::read_dir(&full).map_err(|error| MoveError::io(&full, error))? {
            if cancel.is_cancelled() {
                return Err(MoveError::Cancelled);
            }
            let item = item.map_err(|error| MoveError::io(&full, error))?;
            let path = item.path();
            let meta = match item.metadata() {
                Ok(meta) => meta,
                // It went away between the two calls.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(MoveError::io(&path, error)),
            };
            if meta.dev() != device {
                let text =
                    format!("{} is another disk inside this folder. Disconnect it first.", path.display());
                return Err(MoveError::Refused(text));
            }
            let inside = folder.join(item.file_name());
            if meta.is_dir() {
                queue.push(inside);
            } else if meta.is_symlink() {
                let target = fs::read_link(&path).map_err(|error| MoveError::io(&path, error))?;
                listing.entries.push(entry(inside, Kind::Link(target), &meta));
            } else if meta.is_file() {
                if platform::is_cloud_only(&meta) {
                    let text = format!("{} is only in the cloud. Download it first.", path.display());
                    return Err(MoveError::Refused(text));
                }
                listing.entries.push(entry(inside, Kind::File, &meta));
            }
            // What is left are sockets and pipes. They hold no data, and the
            // program that uses one makes it again.
        }
    }
    Ok(listing)
}

fn entry(path: PathBuf, kind: Kind, meta: &fs::Metadata) -> Entry {
    use std::os::macos::fs::MetadataExt as _;
    const UF_COMPRESSED: u32 = 0x20;
    Entry {
        path,
        size: if kind == Kind::File { meta.len() } else { 0 },
        // Hard links to folders don't exist here, so their count means nothing.
        names: if kind == Kind::File { meta.nlink() } else { 1 },
        kind,
        allocated: meta.blocks() * 512,
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
        mode: meta.mode(),
        identity: (meta.dev(), meta.ino()),
        owner: meta.uid(),
        compressed: meta.st_flags() & UF_COMPRESSED != 0,
    }
}

/// How far a copy or a check is. Threads add to it.
#[derive(Default)]
pub(super) struct Counter {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    /// The file that each thread reads.
    names: Mutex<[String; THREADS]>,
    turn: AtomicUsize,
}

impl Counter {
    fn starts(&self, thread: usize, path: &Path) {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
        self.names.lock().unwrap_or_else(|error| error.into_inner())[thread] = name.unwrap_or_default();
    }

    /// The name of one of the files, another one each time.
    pub fn file(&self) -> String {
        let names = self.names.lock().unwrap_or_else(|error| error.into_inner());
        let turn = self.turn.fetch_add(1, Ordering::Relaxed);
        let mut names = names.iter().cycle().skip(turn % THREADS).take(THREADS);
        names.find(|name| !name.is_empty()).cloned().unwrap_or_default()
    }
}

pub(super) type Hashes = HashMap<PathBuf, blake3::Hash>;

pub(super) struct Job<'a> {
    pub rules: &'a Rules,
    pub trash: &'a dyn Trash,
    pub from: &'a Path,
    pub to: &'a Path,
    pub cancel: &'a CancelToken,
}

impl Job<'_> {
    /// Makes `to` the same as `from`, as listed. Files that a stopped copy has
    /// finished are kept, except those in `changed`. Returns the hash of each
    /// file that was read.
    pub fn copy(
        &self,
        listing: &Listing,
        changed: &HashSet<PathBuf>,
        report: &mut dyn FnMut(&Counter),
    ) -> Result<Hashes, MoveError> {
        let counter = Counter::default();
        if !self.to.exists() {
            fs::create_dir(self.to).map_err(|error| MoveError::io(self.to, error))?;
        }
        let there = list(self.to, self.cancel, &|_| Ok(()))?;
        self.remove_others(&there, listing)?;
        let there = there.by_path();

        let mut first_names: HashMap<(u64, u64), &Path> = HashMap::new();
        let mut files = Vec::new();
        let mut more_names = Vec::new();
        for entry in &listing.entries {
            let to = self.to.join(&entry.path);
            match &entry.kind {
                Kind::Folder => {
                    match fs::create_dir(&to) {
                        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                            return Err(MoveError::io(&to, error));
                        }
                        _ => {}
                    }
                    make_writable(&to, 0o700).map_err(|error| MoveError::io(&to, error))?;
                }
                Kind::File => match first_names.get(&entry.identity) {
                    Some(first) if entry.names > 1 => more_names.push((*first, entry)),
                    _ => {
                        first_names.insert(entry.identity, &entry.path);
                        files.push(entry);
                    }
                },
                Kind::Link(_) => {}
            }
        }

        let hashes = Mutex::new(Hashes::new());
        self.in_parallel(&files, &counter, report, &|entry| {
            let is_done = !changed.contains(&entry.path)
                && there.get(&*entry.path).is_some_and(|there| there.looks_like(entry));
            if is_done {
                counter.bytes.fetch_add(entry.size, Ordering::Relaxed);
            } else {
                let hash = self.copy_file(entry, &counter)?;
                hashes.lock().unwrap_or_else(|error| error.into_inner()).insert(entry.path.clone(), hash);
            }
            counter.files.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })?;

        for (first, entry) in more_names {
            let (first, to) = (self.to.join(first), self.to.join(&entry.path));
            let inode = |path: &Path| path.symlink_metadata().ok().map(|meta| meta.ino());
            if inode(&to) != inode(&first) {
                self.make_room(&to)?;
                change::hard_link(self.rules, &first, &to).map_err(|error| MoveError::io(&to, error))?;
            }
            counter.bytes.fetch_add(entry.size, Ordering::Relaxed);
            counter.files.fetch_add(1, Ordering::Relaxed);
        }
        for entry in &listing.entries {
            let Kind::Link(target) = &entry.kind else { continue };
            let (from, to) = (self.from.join(&entry.path), self.to.join(&entry.path));
            if !change::is_link_to(&to, target) {
                self.make_room(&to)?;
                change::link(self.rules, target, &to).map_err(|error| MoveError::io(&to, error))?;
            }
            match platform::copy_metadata(&from, &to) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(MoveError::io(&to, error));
                }
                _ => {}
            }
        }
        // The deepest first: a folder's dates change while its contents are written.
        for entry in listing.entries.iter().rev().filter(|entry| entry.kind == Kind::Folder) {
            let (from, to) = (self.from.join(&entry.path), self.to.join(&entry.path));
            match platform::copy_metadata(&from, &to) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(MoveError::io(&to, error));
                }
                _ => {}
            }
        }
        report(&counter);
        platform::flush_volume(self.to).map_err(|error| MoveError::io(self.to, error))?;
        Ok(hashes.into_inner().unwrap_or_else(|error| error.into_inner()))
    }

    /// Reads every file of the copy back from the drive and compares it with the
    /// original. `known` holds hashes of originals from the copy.
    pub fn verify(
        &self,
        listing: &Listing,
        known: &Hashes,
        report: &mut dyn FnMut(&Counter),
    ) -> Result<(), MoveError> {
        let counter = Counter::default();
        let there = list(self.to, self.cancel, &|_| Ok(()))?;
        let copies = there.by_path();
        for entry in &listing.entries {
            if !copies.get(&*entry.path).is_some_and(|copy| copy.looks_like(entry)) {
                return Err(MoveError::Different(self.to.join(&entry.path)));
            }
        }
        // Finder leaves its own file in any folder that is looked at.
        let wanted = listing.by_path();
        let is_extra =
            |entry: &Entry| !wanted.contains_key(&*entry.path) && !entry.path.ends_with(".DS_Store");
        if there.entries.iter().any(is_extra) {
            return Err(MoveError::Different(self.to.to_path_buf()));
        }
        let files: Vec<&Entry> = listing.entries.iter().filter(|entry| entry.kind == Kind::File).collect();
        self.in_parallel(&files, &counter, report, &|entry| {
            let to = self.to.join(&entry.path);
            let original = match known.get(&entry.path) {
                Some(hash) => *hash,
                None => {
                    let from = self.from.join(&entry.path);
                    self.hash(&from, None).map_err(|error| self.failed(&from, error))?
                }
            };
            let copy = self.hash(&to, Some(&counter)).map_err(|error| self.failed(&to, error))?;
            counter.files.fetch_add(1, Ordering::Relaxed);
            if copy == original { Ok(()) } else { Err(MoveError::Different(to)) }
        })?;
        report(&counter);
        Ok(())
    }

    fn failed(&self, path: &Path, error: io::Error) -> MoveError {
        if self.cancel.is_cancelled() { MoveError::Cancelled } else { MoveError::io(path, error) }
    }

    /// Items of an earlier, stopped copy that the original no longer has.
    fn remove_others(&self, there: &Listing, wanted: &Listing) -> Result<(), MoveError> {
        let wanted = wanted.by_path();
        let mut gone: Option<&Path> = None;
        let mut entries: Vec<&Entry> = there.entries.iter().collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        for entry in entries {
            if gone.is_some_and(|gone| entry.path.starts_with(gone)) {
                continue;
            }
            let fits = wanted.get(&*entry.path).is_some_and(|wanted| {
                std::mem::discriminant(&wanted.kind) == std::mem::discriminant(&entry.kind)
            });
            if !fits {
                self.make_room(&self.to.join(&entry.path))?;
                gone = Some(&entry.path);
            }
        }
        Ok(())
    }

    fn make_room(&self, path: &Path) -> Result<(), MoveError> {
        if path.symlink_metadata().is_err() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            make_writable(parent, 0o700).map_err(|error| MoveError::io(parent, error))?;
        }
        make_writable(path, 0o600).map_err(|error| MoveError::io(path, error))?;
        change::trash(self.rules, self.trash, path).map_err(|error| MoveError::io(path, error)).map(|_| ())
    }

    fn copy_file(&self, entry: &Entry, counter: &Counter) -> Result<blake3::Hash, MoveError> {
        let (from, to) = (self.from.join(&entry.path), self.to.join(&entry.path));
        let mut source = match File::open(&from) {
            Ok(file) => file,
            // Removed since it was listed. The next look at the folder notices.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(blake3::hash(b"")),
            Err(error) => return Err(MoveError::io(&from, error)),
        };
        platform::skip_cache(&source);
        // Another name of the same file must not be written through.
        if to.symlink_metadata().is_ok_and(|meta| meta.nlink() > 1) {
            self.make_room(&to)?;
        }
        if to.symlink_metadata().is_ok() {
            make_writable(&to, 0o600).map_err(|error| MoveError::io(&to, error))?;
        }
        let mut target = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&to)
            .map_err(|error| MoveError::io(&to, error))?;
        platform::skip_cache(&target);
        let sparse = entry.allocated < entry.size && !entry.compressed;
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; CHUNK.min(entry.size as usize + 1)];
        let mut length = 0;
        loop {
            if self.cancel.is_cancelled() {
                return Err(MoveError::Cancelled);
            }
            let count = source.read(&mut buffer).map_err(|error| MoveError::io(&from, error))?;
            if count == 0 {
                break;
            }
            let part = &buffer[..count];
            hasher.update(part);
            // Holes in the file stay holes.
            let written = if sparse && part.iter().all(|byte| *byte == 0) {
                target.seek(SeekFrom::Current(count as i64)).map(|_| ())
            } else {
                target.write_all(part)
            };
            written.map_err(|error| MoveError::io(&to, error))?;
            length += count as u64;
            counter.bytes.fetch_add(count as u64, Ordering::Relaxed);
        }
        target.set_len(length).map_err(|error| MoveError::io(&to, error))?;
        drop(target);
        match platform::copy_metadata(&from, &to) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(MoveError::io(&to, error)),
            _ => Ok(hasher.finalize()),
        }
    }

    fn hash(&self, path: &Path, counter: Option<&Counter>) -> io::Result<blake3::Hash> {
        let file = File::open(path)?;
        platform::skip_cache(&file);
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; CHUNK.min(file.metadata()?.len() as usize + 1)];
        let mut at = 0;
        loop {
            if self.cancel.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let count = match file.read_at(&mut buffer, at) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if count == 0 {
                return Ok(hasher.finalize());
            }
            hasher.update(&buffer[..count]);
            at += count as u64;
            if let Some(counter) = counter {
                counter.bytes.fetch_add(count as u64, Ordering::Relaxed);
            }
        }
    }

    /// Runs `work` on each file with a few threads, and `report` on this one.
    /// The first error stops everything.
    fn in_parallel(
        &self,
        files: &[&Entry],
        counter: &Counter,
        report: &mut dyn FnMut(&Counter),
        work: &(dyn Fn(&Entry) -> Result<(), MoveError> + Sync),
    ) -> Result<(), MoveError> {
        let next = AtomicUsize::new(0);
        let running = AtomicUsize::new(THREADS);
        let failed = AtomicBool::new(false);
        let error = Mutex::new(None);
        thread::scope(|scope| {
            for thread in 0..THREADS {
                let (next, failed, error, running) = (&next, &failed, &error, &running);
                scope.spawn(move || {
                    platform::read_without_side_effects();
                    while !failed.load(Ordering::Relaxed) {
                        let Some(entry) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        counter.starts(thread, &entry.path);
                        let result =
                            if self.cancel.is_cancelled() { Err(MoveError::Cancelled) } else { work(entry) };
                        if let Err(reason) = result {
                            failed.store(true, Ordering::Relaxed);
                            error.lock().unwrap_or_else(|error| error.into_inner()).get_or_insert(reason);
                        }
                    }
                    running.fetch_sub(1, Ordering::Release);
                });
            }
            while running.load(Ordering::Acquire) > 0 {
                report(counter);
                thread::sleep(Duration::from_millis(30));
            }
        });
        match error.into_inner().unwrap_or_else(|error| error.into_inner()) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// For items of our own copy only.
fn make_writable(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::macos::fs::MetadataExt as _;
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(());
    }
    if meta.st_flags() != 0 {
        platform::set_flags(path, 0)?;
    }
    platform::remove_access_list(path);
    if meta.permissions().mode() & mode != mode {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
