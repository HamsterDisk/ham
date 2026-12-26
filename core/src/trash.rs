//! What is in the Trash of the home folder, and emptying it for good. The Trash of
//! other drives is left alone.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::change;
use crate::clean::{CleanError, Kept, history, resolve, user};
use crate::volume::volume;

/// Finder's own file, which is no item to the user.
const IGNORED: &str = ".DS_Store";

/// One look into the Trash. Only what it saw can be deleted with it.
#[derive(Debug, Clone, Serialize)]
pub struct Contents {
    pub items: usize,
    pub allocated: u64,
    /// False if macOS did not allow a look. Then this is only what HamsterDisk
    /// moved there itself, and nothing can be deleted.
    pub complete: bool,
    #[serde(skip)]
    seen: Vec<(PathBuf, u64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Emptied {
    pub items: usize,
    /// Items that could not be deleted, at least not completely, and why.
    pub kept: Vec<Kept>,
    pub free_before: u64,
    pub free_after: u64,
    #[serde(skip)]
    pub gone: Vec<PathBuf>,
}

/// Looks into the Trash and measures it. Changes nothing.
pub fn look(home: &Path) -> Result<Contents, CleanError> {
    let home = resolve(home)?;
    let folder = home.join(".Trash");
    let unreadable = |error| CleanError::Unreadable(folder.clone(), error);
    let mut found = Contents { items: 0, allocated: 0, complete: true, seen: Vec::new() };
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let past = history(&home)?;
            let moved = past.iter().flat_map(|clean| &clean.moved).filter(|moved| moved.record.is_none());
            for moved in moved {
                found.items += 1;
                found.allocated += moved.allocated;
            }
            found.complete = false;
            return Ok(found);
        }
        Err(error) => return Err(unreadable(error)),
    };
    let device = folder.symlink_metadata().map_err(unreadable)?.dev();
    let mut linked = HashSet::new();
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        let Ok(meta) = entry.metadata() else { continue };
        found.allocated += used(&entry.path(), &meta, device, &mut linked);
        found.items += usize::from(entry.file_name() != IGNORED);
        found.seen.push((entry.path(), meta.ino()));
    }
    Ok(found)
}

/// Space used by an item. A file with several names counts once.
fn used(path: &Path, meta: &fs::Metadata, device: u64, linked: &mut HashSet<u64>) -> u64 {
    if meta.dev() != device || (!meta.is_dir() && meta.nlink() > 1 && !linked.insert(meta.ino())) {
        return 0;
    }
    let mut sum = meta.blocks() * 512;
    if meta.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            sum += entry.metadata().map_or(0, |meta| used(&entry.path(), &meta, device, linked));
        }
    }
    sum
}

/// Deletes for good what `look` saw, and nothing that came to the Trash later.
/// `on_item` is called with the number of items dealt with so far.
pub fn empty(
    home: &Path,
    contents: &Contents,
    on_item: &mut dyn FnMut(usize),
) -> Result<Emptied, CleanError> {
    if user() == 0 {
        return Err(CleanError::Root);
    }
    let home = resolve(home)?;
    let free = || volume(&home).map_or(0, |volume| volume.free);
    let mut report =
        Emptied { items: 0, kept: Vec::new(), free_before: free(), free_after: 0, gone: Vec::new() };
    for (number, (path, inode)) in contents.seen.iter().enumerate() {
        match change::delete_from_trash(&home, path, *inode) {
            Ok(()) => {
                report.items += usize::from(path.file_name().is_some_and(|name| name != IGNORED));
                report.gone.push(path.clone());
            }
            // Put back or deleted meanwhile, so there is nothing left to do.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => report.kept.push(Kept { path: path.clone(), reason: error.to_string() }),
        }
        on_item(number + 1);
    }
    report.free_after = free();
    Ok(report)
}
