//! Moved folders whose app is uninstalled. Without its drive such a folder waits,
//! and the user is asked again when the drive is back.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::repair::{Found, Place};
use super::store::{self, Lock, Store};
use super::transfer::refuse_if_used;
use super::{FOLDER, Method, MoveError, Moves, Record, Result, Step};
use crate::change;
use crate::volume::mounted;

/// Data of an uninstalled app that is still on its drive.
#[derive(Debug, Clone, Serialize)]
pub struct Waiting {
    pub app: String,
    /// The number of the uninstall.
    pub uninstall: u64,
    pub record: Record,
    /// Where it is now, if its drive is connected.
    pub found_at: Option<PathBuf>,
}

impl Record {
    /// A path on this folder's drive, as it was when the record was made, at the
    /// place where the drive is mounted now. `None` if the drive is away.
    pub(crate) fn now_at(&self, path: &Path) -> Option<PathBuf> {
        let inside = path.strip_prefix(self.mount_then()?).ok()?;
        let volumes = mounted().ok()?;
        let volume = volumes.into_iter().find(|volume| volume.uuid.as_ref() == Some(&self.volume_uuid))?;
        Some(volume.mount_point.join(inside))
    }

    fn mount_then(&self) -> Option<PathBuf> {
        let depth = self.target_path.iter().count();
        let mount = self.link_target.ancestors().nth(depth)?;
        (mount.join(&self.target_path) == self.link_target).then(|| mount.to_path_buf())
    }

    /// What goes to the drive's Trash: the folder with the ID file, or only the
    /// data if the user keeps it somewhere else.
    fn whole(&self, data: &Path) -> PathBuf {
        let own = data.parent().filter(|folder| folder.ends_with(Path::new(FOLDER).join(&self.move_id)));
        own.unwrap_or(data).to_path_buf()
    }
}

fn refuse<T>(why: &str) -> Result<T> {
    Err(MoveError::Refused(why.into()))
}

impl Moves {
    /// Held while an app and its data are removed or come back.
    pub(crate) fn lock(&self) -> Result<Lock> {
        Lock::take(&self.home)
    }

    /// Whether a moved folder can go with its app now. Changes nothing. Returns
    /// where the folder is, or `None` if its drive is away.
    pub(crate) fn can_remove(&self, record: &Record) -> Result<Option<PathBuf>> {
        if record.step != Step::Settled || record.method != Method::Symlink {
            return refuse("Its move is not finished. Confirm it or bring it back first.");
        }
        if !matches!(self.place(record)?, Place::OurLink | Place::Nothing) {
            return refuse("There is another item at its old place now. Decide which one to keep first.");
        }
        let volumes = self.connected()?;
        match self.find(record, &volumes) {
            Found::One(path) => Ok(Some(path)),
            Found::Several(_) => refuse("Several folders on your drives could be this one."),
            Found::Nothing
                if volumes.iter().any(|volume| volume.uuid.as_ref() == Some(&record.volume_uuid)) =>
            {
                refuse("It was not found on its drive.")
            }
            Found::Nothing => Ok(None),
        }
    }

    /// Takes a folder off the list of moved ones and removes its link. The data
    /// stays on the drive until `trash_waiting`. The caller holds the lock.
    pub(crate) fn set_aside(&self, id: &str, app: &str, uninstall: u64) -> Result<Record> {
        let mut store = Store::open(&self.home)?;
        let record = store.get(id)?;
        self.can_remove(&record)?;
        store.set_aside(&record, app, uninstall)?;
        let link = &record.original_path;
        if change::is_link_to(link, &record.link_target)
            && let Err(error) = change::remove_link(&self.rules, link, &record.link_target)
        {
            store.take_back(&record)?;
            return Err(MoveError::io(link, error));
        }
        Ok(record)
    }

    /// Moves waiting data to the Trash of its drive. Returns the record with the
    /// place it was found at, what was moved, where to, and its number. The caller
    /// holds the lock, and calls `forget_waiting` once this is written down.
    pub(crate) fn trash_waiting(&self, id: &str) -> Result<(Record, PathBuf, PathBuf, u64)> {
        use std::os::unix::fs::MetadataExt;
        let store = Store::open(&self.home)?;
        let Some((_, _, mut record)) = store.waiting()?.into_iter().find(|(_, _, other)| other.move_id == id)
        else {
            return refuse("This folder is no longer waiting.");
        };
        let volumes = self.connected()?;
        let data = match self.find(&record, &volumes) {
            Found::One(path) => path,
            Found::Several(_) => return refuse("Several folders on your drives could be this one."),
            Found::Nothing => return Err(MoveError::DriveGone(record.volume_name)),
        };
        refuse_if_used(&[&data])?;
        let volume = volumes
            .iter()
            .filter(|volume| data.starts_with(&volume.mount_point))
            .max_by_key(|volume| volume.mount_point.iter().count());
        let Some(volume) = volume.filter(|volume| volume.mount_point != data) else {
            return refuse("This folder is not on a drive.");
        };
        // It may be on another drive, or at another place, than it was at first.
        record.target_path = data.strip_prefix(&volume.mount_point).unwrap_or(&data).to_path_buf();
        record.volume_uuid = volume.uuid.clone().unwrap_or_default();
        record.volume_name = volume.name.clone();
        record.link_target = data.clone();
        let whole = record.whole(&data);
        let io = |error| MoveError::io(&whole, error);
        let inode = whole.symlink_metadata().map_err(io)?.ino();
        let trashed_to = change::trash(&self.rules, &*self.trash, &whole).map_err(io)?;
        Ok((record, whole, trashed_to, inode))
    }

    pub(crate) fn forget_waiting(&self, id: &str) -> Result<()> {
        Store::open(&self.home)?.stop_waiting(id)
    }

    /// Fails if the link has no place to go back to.
    pub(crate) fn can_take_back(&self, record: &Record) -> Result<()> {
        let place = &record.original_path;
        let parent = place.parent().unwrap_or(place);
        if parent.canonicalize().ok().as_deref() != Some(parent) {
            return refuse(
                "the folder its link was in is gone. If that was uninstalled too, put it back first",
            );
        }
        if place.symlink_metadata().is_ok() && !change::is_link_to(place, &record.link_target) {
            return refuse("there is a new item with this name now");
        }
        Ok(())
    }

    /// Puts a folder back on the list of moved ones, and its link back in place.
    /// The caller holds the lock.
    pub(crate) fn take_back(&self, record: Record) -> Result<()> {
        self.can_take_back(&record)?;
        Store::open(&self.home)?.take_back(&record)?;
        let place = &record.original_path;
        if !change::is_link_to(place, &record.link_target) {
            change::link(&self.rules, &record.link_target, place)
                .map_err(|error| MoveError::io(place, error))?;
        }
        Ok(())
    }

    /// The same for everything that waits since one uninstall.
    pub(crate) fn take_back_waiting(&self, uninstall: u64) -> Vec<(Record, Result<()>)> {
        let waiting = Store::open(&self.home).and_then(|store| store.waiting()).unwrap_or_default();
        let these = waiting.into_iter().filter(|(_, number, _)| *number == uninstall);
        these.map(|(_, _, record)| (record.clone(), self.take_back(record))).collect()
    }

    /// False if nothing was ever moved on this Mac.
    pub(super) fn has_list(&self) -> bool {
        self.home.join(store::FOLDER).join("moves.db").exists()
    }

    /// The data of uninstalled apps that is still on a drive. Changes nothing.
    pub fn waiting(&self) -> Result<Vec<Waiting>> {
        // Asked at each start, so it must not make a database for people who never
        // moved anything.
        if !self.has_list() {
            return Ok(Vec::new());
        }
        let waiting = Store::open(&self.home)?.waiting()?;
        let volumes = if waiting.is_empty() { Vec::new() } else { self.connected()? };
        let look = |(app, uninstall, record): (String, u64, Record)| {
            let found_at = match self.find(&record, &volumes) {
                Found::One(path) => Some(path),
                _ => None,
            };
            Waiting { app, uninstall, record, found_at }
        };
        Ok(waiting.into_iter().map(look).collect())
    }

    /// The user wants to keep the data. It stays on the drive, and is not asked
    /// about again.
    pub fn leave_on_drive(&self, id: &str) -> Result<()> {
        let _lock = self.lock()?;
        self.forget_waiting(id)
    }
}
