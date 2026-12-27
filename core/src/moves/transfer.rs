//! Moving a folder to a drive, moving it back, and what follows after each.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde::Serialize;
use uuid::Uuid;

use super::copy::{Counter, Hashes, Job, Kind as EntryKind, Listing, list};
use super::store::{Lock, Store};
use super::{
    Backup, DATA, FOLDER, ID_FILE, Kind, Method, MoveError, Moves, Progress, Record, Result, Stage, State,
    Step, allowed, now, npm,
};
use crate::fingerprint::{self, Candidate, Fingerprint};
use crate::scan::CancelToken;
use crate::volume::{Mounted, mounted_at};
use crate::{change, platform};

/// Slower drives still work, but apps that use the folder will feel it.
const SLOW: u64 = 100_000_000;
/// How often to start over with a folder that changes during the copy.
const ROUNDS: usize = 3;

/// What a move would do. Made by `Moves::plan`, which changes nothing.
#[derive(Debug, Clone, Serialize)]
pub struct MovePlan {
    pub folder: PathBuf,
    /// Space it uses on the system disk.
    pub size_bytes: u64,
    pub files: u64,
    pub kind: Kind,
    pub method: Method,
    pub drive_name: String,
    pub drive: PathBuf,
    pub drive_free: u64,
    /// Bytes per second, measured with a short test.
    pub speed: Option<u64>,
    pub is_slow: bool,
    /// Links inside that lead out of the folder by a relative path, which would
    /// no longer work from the drive.
    pub outside_links: Vec<PathBuf>,
    #[serde(skip)]
    inode: u64,
}

pub(super) fn check_drive(volume: &Mounted, system: &Mounted) -> Result<()> {
    let refuse = |why: &str| Err(MoveError::Refused(format!("{} {why}", volume.name)));
    if volume.mount_point == system.mount_point || volume.container == system.container {
        return refuse("is on the same disk as your home folder, so moving there would free nothing.");
    }
    if volume.is_part_of_macos() {
        return refuse("belongs to macOS.");
    }
    if !volume.is_apfs() || volume.uuid.is_none() {
        return refuse("is not an APFS drive. You can change that in Disk Utility, which erases the drive.");
    }
    if !volume.writable {
        return refuse("is read-only.");
    }
    if volume.is_time_machine() {
        return refuse("is used by Time Machine.");
    }
    Ok(())
}

/// The programs that have something open in one of the folders.
pub(super) fn users_of(folders: &[&Path]) -> Result<Vec<String>> {
    let open = platform::open_files().map_err(|error| MoveError::io(folders[0], error))?;
    let mut names: Vec<String> = open
        .into_iter()
        .filter(|(_, path)| folders.iter().any(|folder| path.starts_with(folder)))
        .map(|(program, _)| program.name)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Like `users_of`, but gives a program that only looks for a moment, such as
/// Spotlight, the time to finish.
fn lasting_users_of(folders: &[&Path]) -> Result<Vec<String>> {
    for _ in 0..3 {
        if users_of(folders)?.is_empty() {
            return Ok(Vec::new());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    users_of(folders)
}

pub(super) fn refuse_if_used(folders: &[&Path]) -> Result<()> {
    let programs = lasting_users_of(folders)?;
    if programs.is_empty() { Ok(()) } else { Err(MoveError::InUse(programs)) }
}

fn inode(path: &Path) -> Option<u64> {
    path.symlink_metadata().ok().filter(|meta| meta.is_dir()).map(|meta| meta.ino())
}

pub(super) fn take_fingerprint(folder: &Path, listing: &Listing) -> Option<Fingerprint> {
    let files = listing.entries.iter().filter(|entry| entry.kind == EntryKind::File);
    let files =
        files.map(|entry| Candidate { path: &entry.path, size: entry.size, modified: entry.modified.0 });
    fingerprint::take(folder, files, now()).ok()
}

/// Passes on what the copy counts, as stages that never run backwards.
struct Reporter<'a> {
    send: &'a mut dyn FnMut(Progress),
    last: Stage,
}

impl<'a> Reporter<'a> {
    fn new(send: &'a mut dyn FnMut(Progress)) -> Self {
        let mut reporter = Reporter { send, last: Stage::Preparing };
        reporter.stage(Stage::Preparing);
        reporter
    }

    fn stage(&mut self, stage: Stage) {
        // A second round because of a change belongs to the later stage.
        if stage >= self.last {
            self.last = stage;
            (self.send)(Progress { stage, done: 0, total: 0, files: 0, total_files: 0, file: String::new() });
        }
    }

    fn count(&mut self, stage: Stage, listing: (u64, u64), counter: &Counter) {
        use std::sync::atomic::Ordering::Relaxed;
        if stage < self.last {
            return;
        }
        let (total, total_files) = listing;
        let done = counter.bytes.load(Relaxed).min(total);
        self.last = stage;
        let files = counter.files.load(Relaxed);
        (self.send)(Progress { stage, done, total, files, total_files, file: counter.file() });
    }
}

impl Moves {
    /// Checks a folder and a drive, and measures both. Changes nothing, apart from
    /// a small file on the drive that is written to test its speed and removed.
    pub fn plan(&self, folder: &Path, drive: &Path, cancel: &CancelToken) -> Result<MovePlan> {
        platform::read_without_side_effects();
        let mut plan = self.check(folder, drive, None, cancel)?.0;
        refuse_if_used(&[&plan.folder])?;
        plan.speed = self.measure(&plan.drive, plan.drive_free);
        plan.is_slow = plan.speed.is_some_and(|speed| speed < SLOW);
        Ok(plan)
    }

    /// The checks that both the preview and the move itself make.
    fn check(
        &self,
        folder: &Path,
        drive: &Path,
        except: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<(MovePlan, Listing)> {
        let refuse = |why: String| Err(MoveError::Refused(why));
        // From here on only the real path counts, whatever links led to it.
        let Ok(folder) = folder.canonicalize() else {
            return refuse(format!("There is no folder at {}.", folder.display()));
        };
        let meta = folder.symlink_metadata().map_err(|error| MoveError::io(&folder, error))?;
        if !meta.is_dir() {
            return refuse("Only whole folders can move, not single files.".into());
        }
        let mut records = Store::open(&self.home)?.all()?;
        records.retain(|record| Some(&*record.move_id) != except);
        if let Some(record) = records.iter().find(|record| folder.starts_with(&record.link_target)) {
            return refuse(format!("This folder is already on {}.", record.volume_name));
        }
        let (kind, method) = allowed::check(&self.rules, &self.home, &folder, &records)?;
        let system = self.system_disk()?;
        if meta.dev() != self.home.metadata().map_err(|error| MoveError::io(&self.home, error))?.dev() {
            return refuse("This folder is not on the same disk as your home folder.".into());
        }
        if meta.uid() != crate::clean::user() {
            return refuse("This folder belongs to another user of this Mac.".into());
        }
        let drive = drive.canonicalize().map_err(|_| MoveError::DriveGone(drive.display().to_string()))?;
        let volumes = self.connected()?;
        let Some(volume) = volumes.into_iter().find(|volume| volume.mount_point == drive) else {
            return refuse(format!("{} is not a drive.", drive.display()));
        };
        check_drive(&volume, &system)?;

        let listing = list(&folder, cancel, &|inside| {
            if self.rules.is_protected(inside) {
                let why =
                    format!("{} is on the never touch list, so this folder can't move.", inside.display());
                return Err(MoveError::Refused(why));
            }
            Ok(())
        })?;
        // External drives forget who owns a file.
        if let Some(entry) = listing.entries.iter().find(|entry| entry.owner != crate::clean::user()) {
            let path = folder.join(&entry.path);
            return refuse(format!("{} belongs to another user, so this folder can't move.", path.display()));
        }
        let needed = listing.needs() / 10 * 11;
        if except.is_none() && needed > volume.free {
            return Err(MoveError::NoSpace { needed, free: volume.free });
        }
        let outside_links = listing
            .entries
            .iter()
            .filter(|entry| match &entry.kind {
                EntryKind::Link(target) => leads_outside(&entry.path, target),
                _ => false,
            })
            .map(|entry| entry.path.clone())
            .collect();
        let plan = MovePlan {
            size_bytes: listing.allocated(),
            files: listing.files(),
            kind,
            method,
            drive_name: volume.name,
            drive: volume.mount_point,
            drive_free: volume.free,
            speed: None,
            is_slow: false,
            outside_links,
            inode: meta.ino(),
            folder,
        };
        Ok((plan, listing))
    }

    fn measure(&self, drive: &Path, free: u64) -> Option<u64> {
        const LENGTH: u64 = 32 * 1024 * 1024;
        const PART: usize = 1024 * 1024;
        if free < LENGTH * 4 {
            return None;
        }
        let path = drive.join(format!(".hamsterdisk-speed-{}", Uuid::new_v4()));
        change::with_scratch_file(&self.rules, &path, |file| {
            platform::skip_cache(file);
            // Different everywhere, so that the drive can't shortcut it.
            let mut part = vec![0; PART];
            blake3::Hasher::new().finalize_xof().fill(&mut part);
            let start = Instant::now();
            for number in 0..LENGTH / PART as u64 {
                part[..8].copy_from_slice(&number.to_le_bytes());
                file.write_all_at(&part, number * PART as u64)?;
            }
            file.sync_all()?;
            Ok((LENGTH as f64 / start.elapsed().as_secs_f64()) as u64)
        })
        .ok()
    }

    /// Moves a folder as previewed. The original stays as a backup until `confirm`.
    pub fn stash(
        &self,
        plan: &MovePlan,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<Record> {
        let _lock = Lock::take(&self.home)?;
        platform::read_without_side_effects();
        let mut reporter = Reporter::new(on_progress);
        let (now_plan, listing) = self.check(&plan.folder, &plan.drive, None, cancel)?;
        if now_plan.inode != plan.inode || now_plan.folder != plan.folder {
            return Err(MoveError::Refused(
                "The folder was replaced since the preview. Look at it again.".into(),
            ));
        }
        refuse_if_used(&[&plan.folder])?;
        let volume = mounted_at(&plan.drive).map_err(|error| MoveError::io(&plan.drive, error))?;
        let id = Uuid::new_v4().to_string();
        let target_path = Path::new(FOLDER).join(&id).join(DATA);
        let mut record = Record {
            link_target: volume.mount_point.join(&target_path),
            move_id: id,
            original_path: plan.folder.clone(),
            target_path,
            volume_uuid: volume.uuid.unwrap_or_default(),
            volume_name: volume.name,
            bookmark: None,
            kind: now_plan.kind,
            method: now_plan.method,
            owner_bundle_id: None,
            state: State::Moving,
            step: Step::Copying,
            fingerprint: None,
            size_bytes: now_plan.size_bytes,
            files: now_plan.files,
            created_at: now(),
            last_seen_at: now(),
            backup: None,
            copy_stamp: None,
            returning: None,
            stand_in: None,
            note: None,
        };
        record.backup = Some(Backup {
            path: record.beside("backup"),
            inode: now_plan.inode,
            stamp: String::new(),
            allocated: now_plan.size_bytes,
        });
        let store = Store::open(&self.home)?;
        store.save(&record)?;
        self.copy_out(&store, record, listing, cancel, &mut reporter)
    }

    /// Goes on with a move that was stopped by a problem.
    pub fn resume(
        &self,
        id: &str,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<Record> {
        let lock = Lock::take(&self.home)?;
        platform::read_without_side_effects();
        let store = Store::open(&self.home)?;
        let mut record = self.settle(&store, store.get(id)?)?;
        if record.step == Step::CopyingBack {
            drop(lock);
            return self.fetch(id, cancel, on_progress);
        }
        if record.step != Step::Copying {
            return Ok(record);
        }
        let volume = self.drive_of(&record)?;
        let mut reporter = Reporter::new(on_progress);
        let (plan, listing) = self.check(&record.original_path, &volume.mount_point, Some(id), cancel)?;
        if record.backup.as_ref().is_none_or(|backup| backup.inode != plan.inode) {
            return Err(MoveError::Refused(
                "There is another folder at this place now. Cancel this move.".into(),
            ));
        }
        refuse_if_used(&[&plan.folder])?;
        record.link_target = volume.mount_point.join(&record.target_path);
        store.save(&record)?;
        self.copy_out(&store, record, listing, cancel, &mut reporter)
    }

    /// Steps 2 to 7 of a move: everything from the copy to the link.
    fn copy_out(
        &self,
        store: &Store,
        mut record: Record,
        listing: Listing,
        cancel: &CancelToken,
        reporter: &mut Reporter,
    ) -> Result<Record> {
        let (from, to) = (record.original_path.clone(), record.link_target.clone());
        let made = self.make_place(&record);
        let copied = made.and_then(|()| {
            let place = to.parent().unwrap_or(&to);
            let volume = mounted_at(place).map_err(|error| MoveError::io(place, error))?;
            // The drive could have gone, and left an ordinary folder behind.
            if volume.uuid.as_ref() != Some(&record.volume_uuid) {
                return Err(MoveError::DriveGone(record.volume_name.clone()));
            }
            self.copy_until_same(&from, &to, listing, cancel, reporter)
        });
        let listing = match copied {
            Ok(listing) => listing,
            Err(MoveError::Cancelled) => {
                self.throw_away_copy(store, &record)?;
                return Err(MoveError::Cancelled);
            }
            Err(error) => return Err(self.explain(&record, error)),
        };

        record.fingerprint = take_fingerprint(&to, &listing);
        record.bookmark = platform::bookmark(&to);
        record.size_bytes = listing.allocated();
        record.files = listing.files();
        record.copy_stamp = Some(listing.stamp());
        if let Some(backup) = &mut record.backup {
            backup.stamp = listing.stamp();
            backup.allocated = listing.allocated();
        }
        let problem = |error| self.explain(&record, error);
        write_id_file(&record).map_err(problem)?;
        platform::flush_volume(&to).map_err(|error| problem(MoveError::io(&to, error)))?;
        store.save(&record)?;
        reporter.stage(Stage::Recorded);
        refuse_if_used(&[&from])?;
        if cancel.is_cancelled() {
            self.throw_away_copy(store, &record)?;
            return Err(MoveError::Cancelled);
        }

        record.step = Step::Switching;
        store.save(&record)?;
        reporter.stage(Stage::Switching);
        let backup = record.beside("backup");
        if let Err(error) = self.switch_out(&record, &backup) {
            record = self.settle(store, record)?;
            if record.step == Step::Copying {
                return Err(error);
            }
        }
        reporter.stage(Stage::Switched);

        // Something may have been written in the very last moment. It is only in
        // the backup, so go back to it.
        let is_same = list(&backup, &CancelToken::default(), &|_| Ok(()))
            .is_ok_and(|now| now.changes_since(&listing).is_none());
        let used = lasting_users_of(&[&backup]).unwrap_or_default();
        if !is_same || !used.is_empty() {
            let copy = list(&to, &CancelToken::default(), &|_| Ok(()));
            if copy.is_ok_and(|copy| Some(copy.stamp()) == record.copy_stamp)
                && self.switch_undo(&record).is_ok()
            {
                record.step = Step::Copying;
                store.save(&record)?;
                return Err(if used.is_empty() { MoveError::KeepsChanging } else { MoveError::InUse(used) });
            }
            record.note = Some(format!(
                "Some files changed while the folder was moving. The newest ones may be in {}, so compare before you delete it.",
                backup.display()
            ));
        }
        record.step = Step::Moved;
        record.state = State::Healthy;
        store.save(&record)?;
        reporter.stage(Stage::Finished);
        Ok(record)
    }

    /// Copies, checks every file, and looks whether the original changed meanwhile.
    /// Starts over with what changed.
    fn copy_until_same(
        &self,
        from: &Path,
        to: &Path,
        mut listing: Listing,
        cancel: &CancelToken,
        reporter: &mut Reporter,
    ) -> Result<Listing> {
        let job = Job { rules: &self.rules, trash: &*self.trash, from, to, cancel };
        let mut hashes = Hashes::new();
        let mut changed = HashSet::new();
        for _ in 0..ROUNDS {
            let size = (listing.bytes(), listing.files());
            reporter.stage(Stage::Copying);
            let copied = job.copy(&listing, &changed, &mut |counter| {
                reporter.count(Stage::Copying, size, counter);
            });
            let result = copied.and_then(|new| {
                hashes.extend(new);
                reporter.stage(Stage::Verifying);
                job.verify(&listing, &hashes, &mut |counter| reporter.count(Stage::Verifying, size, counter))
            });
            if let Err(error) = &result
                && !matches!(error, MoveError::Different(_))
            {
                return result.map(|()| listing);
            }
            reporter.stage(Stage::Rechecking);
            let now = list(from, cancel, &|_| Ok(()))?;
            match now.changes_since(&listing) {
                // A difference without any change is the drive's fault.
                None => return result.map(|()| listing),
                Some(new) => changed = new,
            }
            hashes.retain(|path, _| !changed.contains(path));
            listing = now;
        }
        Err(MoveError::KeepsChanging)
    }

    fn make_place(&self, record: &Record) -> Result<()> {
        let folder = record.link_target.parent().unwrap_or(&record.link_target);
        // Not the drive itself: if it is gone, this must fail.
        for path in [folder.parent().unwrap_or(folder), folder] {
            match fs::create_dir(path) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(MoveError::io(path, error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Says that the drive is gone, instead of naming the file that failed.
    fn explain(&self, record: &Record, error: MoveError) -> MoveError {
        let is_file_problem =
            matches!(error, MoveError::Io(..) | MoveError::Different(_) | MoveError::Refused(_));
        match self.drive_of(record) {
            Err(gone) if is_file_problem => gone,
            _ => error,
        }
    }

    /// The moment in which the drive takes over. With a link, it is one step.
    fn switch_out(&self, record: &Record, backup: &Path) -> Result<()> {
        let original = &record.original_path;
        match record.method {
            Method::Symlink => {
                change::link(&self.rules, &record.link_target, backup)
                    .map_err(|error| MoveError::io(backup, error))?;
                change::swap(&self.rules, original, backup).map_err(|error| MoveError::io(original, error))
            }
            Method::ToolSetting => {
                npm::set(&self.rules, &self.home, Some(&record.link_target))?;
                change::rename(&self.rules, original, backup).map_err(|error| MoveError::io(original, error))
            }
        }
    }

    fn switch_undo(&self, record: &Record) -> Result<()> {
        let (original, backup) = (&record.original_path, record.beside("backup"));
        match record.method {
            Method::Symlink => change::replace_link(&self.rules, original, &record.link_target, &backup)
                .map_err(|error| MoveError::io(original, error)),
            Method::ToolSetting => {
                change::rename(&self.rules, &backup, original)
                    .map_err(|error| MoveError::io(original, error))?;
                npm::set(&self.rules, &self.home, None)
            }
        }
    }

    /// Finishes or undoes a step that a crash has cut short. Decides only by what
    /// is really on the disk.
    pub(super) fn settle(&self, store: &Store, mut record: Record) -> Result<Record> {
        let original = record.original_path.clone();
        let io = |error| MoveError::io(&original, error);
        match record.step {
            Step::Switching => {
                let backup = record.beside("backup");
                let number = record.backup.as_ref().map(|backup| backup.inode);
                if number.is_some() && inode(&backup) == number {
                    if record.method == Method::ToolSetting {
                        npm::set(&self.rules, &self.home, Some(&record.link_target))?;
                    }
                    record.step = Step::Moved;
                    record.state = State::Healthy;
                } else {
                    // The original is still in its place.
                    if change::is_link_to(&backup, &record.link_target) {
                        change::remove_link(&self.rules, &backup, &record.link_target).map_err(io)?;
                    }
                    if record.method == Method::ToolSetting {
                        npm::set(&self.rules, &self.home, None)?;
                    }
                    record.step = Step::Copying;
                    record.state = State::Moving;
                }
                store.save(&record)?;
            }
            Step::SwitchingBack => {
                let returning = record.beside("returning");
                if record.returning.is_some() && inode(&original) == record.returning {
                    if change::is_link_to(&returning, &record.link_target) {
                        change::remove_link(&self.rules, &returning, &record.link_target).map_err(io)?;
                    }
                    if record.method == Method::ToolSetting {
                        npm::set(&self.rules, &self.home, None)?;
                    }
                    self.finish_return(&mut record);
                } else {
                    self.keep_backup_name(&record)?;
                    record.step = if record.backup.is_some() { Step::Moved } else { Step::Settled };
                    if inode(&returning).is_some() {
                        record.step = Step::CopyingBack;
                    }
                }
                store.save(&record)?;
            }
            Step::DeletingBackup => {
                if let Some(backup) = record.backup.clone() {
                    self.delete(&backup.path, &record.move_id, backup.inode)?;
                }
                record.backup = None;
                record.step = Step::Settled;
                store.save(&record)?;
            }
            Step::DeletingCopy => {
                // Needs the drive. Without it, this waits.
                if let Ok(volume) = self.drive_of(&record) {
                    self.delete_copy(&volume.mount_point, &record)?;
                    if let Some(backup) = record.backup.clone() {
                        self.delete(&backup.path, &record.move_id, backup.inode)?;
                    }
                    store.remove(&record.move_id)?;
                }
            }
            _ => {}
        }
        Ok(record)
    }

    fn delete(&self, path: &Path, id: &str, number: u64) -> Result<()> {
        if path.symlink_metadata().is_err() {
            return Ok(());
        }
        change::delete_confirmed_copy(&self.rules, path, id, number)
            .map_err(|error| MoveError::io(path, error))
    }

    /// The folder on the drive with the copy and its ID file.
    fn delete_copy(&self, mount: &Path, record: &Record) -> Result<()> {
        let place = mount.join(&record.target_path);
        let Some(folder) = place.parent().filter(|folder| folder.ends_with(&record.move_id)) else {
            return Ok(());
        };
        match inode(folder) {
            Some(number) => self.delete(folder, &record.move_id, number),
            None => Ok(()),
        }
    }

    /// Gives up a move that has not switched yet. The unfinished copy goes to the
    /// Trash, and the folder stays where it is used now.
    pub fn discard(&self, id: &str) -> Result<()> {
        let _lock = Lock::take(&self.home)?;
        let store = Store::open(&self.home)?;
        let record = self.settle(&store, store.get(id)?)?;
        match record.step {
            Step::Copying => self.throw_away_copy(&store, &record),
            Step::CopyingBack => self.throw_away_return(&store, record),
            _ => Err(MoveError::Refused("This move is already done. Move the folder back instead.".into())),
        }
    }

    fn throw_away_copy(&self, store: &Store, record: &Record) -> Result<()> {
        // Without its drive the copy stays there. It has its own folder, so it
        // is in nobody's way.
        if let Ok(volume) = self.drive_of(record) {
            let folder = volume.mount_point.join(FOLDER).join(&record.move_id);
            if folder.symlink_metadata().is_ok() {
                change::trash(&self.rules, &*self.trash, &folder)
                    .map_err(|error| MoveError::io(&folder, error))?;
            }
        }
        store.remove(&record.move_id)
    }

    fn throw_away_return(&self, store: &Store, mut record: Record) -> Result<()> {
        let returning = record.beside("returning");
        if inode(&returning).is_some() {
            change::trash(&self.rules, &*self.trash, &returning)
                .map_err(|error| MoveError::io(&returning, error))?;
        }
        record.step = if record.backup.is_some() { Step::Moved } else { Step::Settled };
        record.returning = None;
        store.save(&record)
    }

    /// The user confirmed that the folder works from its new place. Deletes the
    /// other copy for good, and returns how much space it used.
    pub fn confirm(&self, id: &str) -> Result<u64> {
        let _lock = Lock::take(&self.home)?;
        let store = Store::open(&self.home)?;
        let mut record = self.settle(&store, store.get(id)?)?;
        let changed = |path: &Path| {
            let why = "changed after the move. Compare it with the folder in use, then delete it yourself in Finder.";
            Err(MoveError::Refused(format!("{} {why}", path.display())))
        };
        let stamp =
            |path: &Path| list(path, &CancelToken::default(), &|_| Ok(())).map(|listing| listing.stamp());
        let volume = self.drive_of(&record)?;
        match record.step {
            Step::Moved => {
                let place = volume.mount_point.join(&record.target_path);
                let is_working = inode(&place).is_some() && self.leads_to(&record, &place)?;
                if !is_working {
                    let why = "The moved folder can't be reached from its old place, so the backup stays. Repair the link first.";
                    return Err(MoveError::Refused(why.into()));
                }
                let Some(backup) = record.backup.clone() else { return Ok(0) };
                if inode(&backup.path).is_some() {
                    if stamp(&backup.path)? != backup.stamp {
                        return changed(&backup.path);
                    }
                    refuse_if_used(&[&backup.path])?;
                }
                record.step = Step::DeletingBackup;
                store.save(&record)?;
                record = self.settle(&store, record)?;
                record.note = None;
                store.save(&record)?;
                Ok(backup.allocated)
            }
            Step::MovedBack => {
                if inode(&record.original_path).is_none() {
                    let why = "The folder is not in its place, so the copy on the drive stays.";
                    return Err(MoveError::Refused(why.into()));
                }
                let place = volume.mount_point.join(&record.target_path);
                if inode(&place).is_some() {
                    if record.returning.is_some() && inode(&record.original_path) != record.returning {
                        let why = "The folder in its place is another one than the one that came back, so the copy on the drive stays.";
                        return Err(MoveError::Refused(why.into()));
                    }
                    if Some(stamp(&place)?) != record.copy_stamp {
                        return changed(&place);
                    }
                    refuse_if_used(&[&place])?;
                }
                // The original from before the move goes too. Something may have been
                // written into it that never got to the drive.
                if let Some(backup) = record.backup.as_ref().filter(|backup| inode(&backup.path).is_some()) {
                    if stamp(&backup.path)? != backup.stamp {
                        return changed(&backup.path);
                    }
                    refuse_if_used(&[&backup.path])?;
                }
                let freed = record.size_bytes;
                record.step = Step::DeletingCopy;
                store.save(&record)?;
                self.settle(&store, record)?;
                Ok(freed)
            }
            Step::Copying | Step::CopyingBack => {
                Err(MoveError::Refused("This move is not finished yet.".into()))
            }
            _ => Err(MoveError::Refused("There is nothing left to confirm.".into())),
        }
    }

    /// True if programs that use the old place end up at `place`.
    pub(super) fn leads_to(&self, record: &Record, place: &Path) -> Result<bool> {
        Ok(match record.method {
            Method::Symlink => change::is_link_to(&record.original_path, place),
            Method::ToolSetting => npm::get(&self.home)?.as_deref() == Some(place),
        })
    }

    /// Moves a folder back to the system disk, with all changes made meanwhile.
    /// The copy on the drive stays until `confirm`.
    pub fn fetch(
        &self,
        id: &str,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<Record> {
        let _lock = Lock::take(&self.home)?;
        platform::read_without_side_effects();
        let store = Store::open(&self.home)?;
        let mut record = self.settle(&store, store.get(id)?)?;
        if !matches!(record.step, Step::Moved | Step::Settled | Step::CopyingBack) {
            return Err(MoveError::Refused("This folder is not on a drive now.".into()));
        }
        let mut reporter = Reporter::new(on_progress);
        let volume = self.drive_of(&record)?;
        let from = volume.mount_point.join(&record.target_path);
        if inode(&from).is_none() || !self.leads_to(&record, &from)? {
            return Err(MoveError::Refused("The link to this folder needs a repair first.".into()));
        }
        refuse_if_used(&[&from])?;
        let listing = list(&from, cancel, &|_| Ok(()))?;
        let returning = record.beside("returning");
        let stamp = listing.stamp();

        // Nothing changed since the move, so the original can simply come back.
        let backup = record.backup.clone().filter(|backup| {
            record.step == Step::Moved
                && stamp == backup.stamp
                && inode(&backup.path) == Some(backup.inode)
                && list(&backup.path, cancel, &|_| Ok(())).is_ok_and(|now| now.stamp() == backup.stamp)
        });
        if let Some(backup) = backup {
            record.copy_stamp = Some(stamp);
            record.returning = Some(backup.inode);
            record.step = Step::SwitchingBack;
            store.save(&record)?;
            reporter.stage(Stage::Switching);
            change::rename(&self.rules, &backup.path, &returning)
                .map_err(|error| MoveError::io(&backup.path, error))?;
            return self.switch_back(&store, record, &mut reporter);
        }

        let system = self.system_disk()?;
        let needed = listing.needs() / 10 * 11;
        if record.step != Step::CopyingBack && needed > system.free {
            return Err(MoveError::NoSpace { needed, free: system.free });
        }
        record.step = Step::CopyingBack;
        store.save(&record)?;
        let listing = match self.copy_until_same(&from, &returning, listing, cancel, &mut reporter) {
            Ok(listing) => listing,
            Err(MoveError::Cancelled) => {
                self.throw_away_return(&store, record)?;
                return Err(MoveError::Cancelled);
            }
            Err(error) => return Err(self.explain(&record, error)),
        };
        reporter.stage(Stage::Recorded);
        refuse_if_used(&[&from])?;
        if cancel.is_cancelled() {
            self.throw_away_return(&store, record)?;
            return Err(MoveError::Cancelled);
        }
        record.copy_stamp = Some(listing.stamp());
        record.size_bytes = listing.allocated();
        record.returning = inode(&returning);
        record.step = Step::SwitchingBack;
        store.save(&record)?;
        reporter.stage(Stage::Switching);
        self.switch_back(&store, record, &mut reporter)
    }

    fn switch_back(&self, store: &Store, record: Record, reporter: &mut Reporter) -> Result<Record> {
        let (original, returning) = (record.original_path.clone(), record.beside("returning"));
        let switched = match record.method {
            Method::Symlink => change::replace_link(&self.rules, &original, &record.link_target, &returning)
                .map_err(|error| MoveError::io(&original, error)),
            Method::ToolSetting => self.switch_tool_back(&original, &returning),
        };
        reporter.stage(Stage::Switched);
        let record = self.settle(store, record)?;
        if record.step == Step::MovedBack {
            reporter.stage(Stage::Finished);
            return Ok(record);
        }
        Err(switched.err().unwrap_or(MoveError::KeepsChanging))
    }

    fn switch_tool_back(&self, original: &Path, returning: &Path) -> Result<()> {
        if original.symlink_metadata().is_ok() {
            // The tool made a new cache here meanwhile.
            change::trash(&self.rules, &*self.trash, original)
                .map_err(|error| MoveError::io(original, error))?;
        }
        change::rename(&self.rules, returning, original).map_err(|error| MoveError::io(original, error))?;
        npm::set(&self.rules, &self.home, None)
    }

    fn finish_return(&self, record: &mut Record) {
        // The backup itself came back, so there is none any more.
        if record.backup.as_ref().map(|backup| backup.inode) == record.returning {
            record.backup = None;
        }
        record.step = Step::MovedBack;
        record.state = State::Healthy;
    }

    /// Undoes the first half of a quick return, in which the backup gets the name
    /// of a returning folder.
    fn keep_backup_name(&self, record: &Record) -> Result<()> {
        let Some(backup) = &record.backup else { return Ok(()) };
        let returning = record.beside("returning");
        if inode(&returning) == Some(backup.inode) {
            change::rename(&self.rules, &returning, &backup.path)
                .map_err(|error| MoveError::io(&backup.path, error))?;
        }
        Ok(())
    }
}

pub(super) fn write_id_file(record: &Record) -> Result<()> {
    let Some(folder) = record.link_target.parent() else { return Ok(()) };
    let path = folder.join(ID_FILE);
    let copy = Record { bookmark: None, state: State::Healthy, step: Step::Settled, ..record.clone() };
    let text = serde_json::to_vec_pretty(&copy).map_err(|error| MoveError::Record(error.to_string()))?;
    let file = fs::File::create(&path).map_err(|error| MoveError::io(&path, error))?;
    file.write_all_at(&text, 0).and_then(|()| file.sync_all()).map_err(|error| MoveError::io(&path, error))
}

/// Follows a link by its text alone, from where it is in the folder.
fn leads_outside(link: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut depth = link.components().count() as i64 - 1;
    for part in target.components() {
        match part {
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            _ => {}
        }
        if depth < 0 {
            return true;
        }
    }
    false
}
