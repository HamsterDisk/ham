//! Uninstalling an app: finding what it left behind, showing all of it, and moving
//! what the user picks to the Trash.
//!
//! What the app's ID proves to be its own is ticked from the start. Whatever only
//! its name points to is shown without a tick. What another installed app uses too
//! stays. Everything is looked up a second time right before it goes.

mod apps;
mod leftovers;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::clean::{self, CleanError, Kept, Ledger, Moved, refuse_root, resolve, user};
use crate::moves::{MoveError, Moves, Record, Waiting};
use crate::rules::About;
use crate::scan::{CancelToken, ScanOptions, scan};
use crate::tree::ViewOptions;
use crate::volume::volume;
use crate::{change, platform};

pub use apps::App;
pub use leftovers::FoundBy;
use leftovers::Leftover;

/// Where apps and what they share is on this Mac.
pub struct Places {
    /// Folders with apps, also one or two levels down.
    pub apps: Vec<PathBuf>,
    /// The Library folder for all users.
    pub library: PathBuf,
    /// Ask Spotlight for apps in other places.
    pub spotlight: bool,
}

impl Places {
    fn of_this_mac(home: &Path) -> Self {
        let system = ["/Applications", "/System/Applications", "/System/Library/CoreServices"];
        let mut apps: Vec<PathBuf> = system.iter().map(PathBuf::from).collect();
        apps.push(home.join("Applications"));
        Places { apps, library: "/Library".into(), spotlight: true }
    }
}

/// The drive that a part of the app's data is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Drive {
    pub name: String,
    pub connected: bool,
    pub move_id: String,
}

/// One line of the preview. Only `plan` can make one.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// For data on a drive, the place it was moved from.
    pub path: PathBuf,
    pub is_folder: bool,
    pub allocated: u64,
    /// The part of `allocated` that no clone, snapshot or hard link shares.
    pub frees_at_least: u64,
    pub files: u64,
    pub last_used: Option<i64>,
    pub found_by: FoundBy,
    /// Whether it goes unless the user says otherwise.
    pub ticked: bool,
    #[serde(flatten)]
    pub about: About,
    /// The private folder of a sandboxed app. macOS asks the user before a program may
    /// look inside, so its size is not known, and it is never ticked from the start.
    pub is_private: bool,
    /// Something to know about just this item.
    pub note: Option<String>,
    pub drive: Option<Drive>,
    #[serde(skip)]
    identity: (u64, u64),
}

/// Something of the app that this can't move, or should not.
#[derive(Debug, Clone, Serialize)]
pub struct Stays {
    pub path: PathBuf,
    pub reason: String,
}

/// The preview of an uninstall. The app comes first, then the surest and biggest.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub app: App,
    pub items: Vec<Item>,
    pub stays: Vec<Stays>,
    /// It has to quit first.
    pub is_running: bool,
}

/// What really happened.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub clean: clean::Report,
    /// Data on drives that are away. The user is asked again when they are back.
    pub waiting: Vec<Waiting>,
}

#[derive(Debug)]
pub enum UninstallError {
    Refused(String),
    /// The app has to quit first.
    Running(String),
    Clean(CleanError),
    Move(MoveError),
}

impl fmt::Display for UninstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UninstallError::Refused(why) => f.write_str(why),
            UninstallError::Running(app) => {
                write!(f, "{app} is running, so nothing was changed. Quit it and try again")
            }
            UninstallError::Clean(error) => error.fmt(f),
            UninstallError::Move(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for UninstallError {}

impl From<CleanError> for UninstallError {
    fn from(error: CleanError) -> Self {
        UninstallError::Clean(error)
    }
}

impl From<MoveError> for UninstallError {
    fn from(error: MoveError) -> Self {
        UninstallError::Move(error)
    }
}

type Result<T> = std::result::Result<T, UninstallError>;

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(UninstallError::Refused(why.into()))
}

/// For apps from the App Store and from installers, which belong to an administrator.
const BY_FINDER: &str = "Removing this app may need an administrator. If it stays, move it to the Trash in Finder, which asks for your password. Then uninstall it here again to remove the rest.";

const GUARDED: &str =
    "macOS guards this folder, so its size is not known before it moves. macOS may ask you to allow it.";

/// Parts of macOS that hold folders open only to notice changes in them.
const WATCHERS: &[&str] = &["UserEventAgent"];

/// Size and age of an item.
struct Measured {
    is_folder: bool,
    allocated: u64,
    frees_at_least: u64,
    files: u64,
    last_used: Option<i64>,
    is_readable: bool,
    holds_protected: bool,
}

impl Measured {
    /// For a folder that can't be read without asking the user.
    fn unknown() -> Self {
        Measured {
            is_folder: true,
            allocated: 0,
            frees_at_least: 0,
            files: 0,
            last_used: None,
            is_readable: true,
            holds_protected: false,
        }
    }
}

pub struct Uninstaller {
    moves: Moves,
    places: Places,
}

impl Uninstaller {
    pub fn new(home: &Path) -> Result<Self> {
        refuse_root()?;
        let places = Places::of_this_mac(&resolve(home)?);
        Ok(Uninstaller { moves: Moves::new(home)?, places })
    }

    /// For tests: with other places, drives and another Trash.
    pub fn with(moves: Moves, places: Places) -> Self {
        Uninstaller { moves, places }
    }

    fn installed(&self) -> Vec<App> {
        apps::installed(&self.places.apps, self.places.spotlight)
    }

    /// The installed apps that are not part of macOS, by name. Leaves out helpers of
    /// apps, which `find` still finds by their path.
    pub fn apps(&self) -> Vec<App> {
        let mut apps = self.installed();
        apps.retain(|app| !self.moves.rules.is_protected(&app.path) && !app.is_helper());
        apps
    }

    /// Apps in the user's Trash, for what they left behind.
    pub fn trashed(&self) -> Vec<App> {
        let trash = std::fs::read_dir(self.moves.home.join(".Trash")).into_iter().flatten().flatten();
        let mut apps: Vec<App> = trash.filter_map(|entry| App::read(&entry.path())).collect();
        apps.sort_by_key(|app| app.name.to_lowercase());
        apps
    }

    /// Finds an app by its name, its ID or its path. Also one in the Trash, for what
    /// it left behind.
    pub fn find(&self, wish: &str) -> Result<App> {
        if wish.contains('/') {
            return self.app_at(Path::new(wish));
        }
        let name = apps::plain(wish.strip_suffix(".app").unwrap_or(wish));
        let fits = |app: &App| {
            apps::plain(&app.name) == name || app.id.as_ref().is_some_and(|id| id.eq_ignore_ascii_case(wish))
        };
        let installed = self.installed();
        let mut found: Vec<&App> = installed.iter().filter(|app| fits(app)).collect();
        // Part of macOS, unless there is another one.
        if found.len() > 1 {
            found.retain(|app| !self.moves.rules.is_protected(&app.path));
        }
        match found[..] {
            [app] => return self.app_at(&app.path),
            [] => {}
            _ => {
                let paths: Vec<_> = found.iter().map(|app| format!("  {}", app.path.display())).collect();
                return refuse(format!("there are several. Name one by its path:\n{}", paths.join("\n")));
            }
        }
        if let Some(app) = self.trashed().into_iter().find(fits) {
            return Ok(app);
        }
        let close: Vec<_> = installed
            .iter()
            .filter(|app| name.chars().count() > 1 && app.names.iter().any(|other| other.contains(&name)))
            .map(|app| app.name.clone())
            .take(5)
            .collect();
        let hint =
            if close.is_empty() { String::new() } else { format!(". Did you mean {}?", close.join(", ")) };
        refuse(format!("found no app called {wish}{hint}"))
    }

    /// The app at a path, if it may be uninstalled.
    fn app_at(&self, path: &Path) -> Result<App> {
        let path = resolve(path)?;
        if self.moves.rules.is_protected(&path) {
            return refuse(format!("{} is part of macOS or on the never touch list", path.display()));
        }
        let inside =
            path.ancestors().skip(1).find(|parent| parent.extension().is_some_and(|end| end == "app"));
        if let Some(app) = inside {
            return refuse(format!("{} is part of {}", path.display(), app.display()));
        }
        let Some(app) = App::read(&path) else {
            return refuse(format!("{} is not an app", path.display()));
        };
        if std::env::current_exe().is_ok_and(|me| me.starts_with(&app.path)) {
            return refuse(format!("{} can't uninstall itself while it runs", app.name));
        }
        Ok(app)
    }

    /// Finds everything of an app and measures it. Changes nothing.
    pub fn plan(&self, app: &Path, cancel: &CancelToken) -> Result<Plan> {
        refuse_root()?;
        let app = self.app_at(app)?;
        let installed = self.installed();
        let (home, rules) = (&self.moves.home, &self.moves.rules);
        let mut found = leftovers::find(&app, home, &self.places.library);
        // An app at another place, for example only in a folder of downloads, counts too.
        let others: Vec<&App> = installed.iter().filter(|other| other.path != app.path).collect();
        let is_left = |other: &App| found.iter().any(|item| other.path.starts_with(&item.path));
        let copy = others.iter().copied().find(|other| other.is_same(&app) && !is_left(other));
        let is_own = |other: &App| other.is_same(&app) || other.is_helper_of(&app) && is_left(other);
        let others: Vec<&App> = others.into_iter().filter(|other| !is_own(other)).collect();

        let mut stays: Vec<Stays> = Vec::new();
        let mut stay = |path: &Path, reason: String| stays.push(Stays { path: path.to_path_buf(), reason });
        let mut items = Vec::new();
        if !app.in_trash {
            let measured = self.measure(&app.path, cancel)?;
            let itself = Leftover { path: app.path.clone(), found_by: FoundBy::App, about: leftovers::APP };
            let is_mine = app.path.symlink_metadata().is_ok_and(|meta| meta.uid() == user());
            let note = (!is_mine).then(|| BY_FINDER.to_owned());
            items.extend(item(&itself, measured, note));
        }

        // Data that was moved to a drive, by the leftover it was part of.
        let mut moved: BTreeMap<PathBuf, (Record, FoundBy)> = BTreeMap::new();
        for record in self.moves.records()? {
            let place = &record.original_path;
            if let Some(item) = found.iter().find(|item| place.starts_with(&item.path)) {
                let shared = leftovers::shared_with(item, &app, &others).is_some();
                if !shared && copy.is_none() {
                    moved.insert(place.clone(), (record.clone(), item.found_by));
                }
            }
        }
        found.retain(|item| !moved.contains_key(&item.path));

        let mut open = None;
        for item in &found {
            if cancel.is_cancelled() {
                return Err(CleanError::Cancelled.into());
            }
            if let Some(copy) = copy {
                stay(&item.path, format!("Another copy of the app uses it: {}", copy.path.display()));
                continue;
            }
            // First, because looking into the private data of an app makes macOS ask the user.
            if let Some(why) = leftovers::off_limits(item, rules) {
                stay(&item.path, why.into());
                continue;
            }
            if let Some(other) = leftovers::shared_with(item, &app, &others) {
                stay(&item.path, format!("{} uses it too.", other.name));
                continue;
            }
            let is_private = rules.is_container(&item.path);
            let measured = if is_private { Measured::unknown() } else { self.measure(&item.path, cancel)? };
            if measured.holds_protected {
                stay(&item.path, "It holds something that is on the never touch list.".into());
                continue;
            }
            if !measured.is_readable {
                let why = "It can't be read completely. Full Disk Access in System Settings can change that.";
                stay(&item.path, why.into());
                continue;
            }
            if open.is_none() {
                open = Some(platform::open_files().map_err(CleanError::UseUnknown)?);
            }
            let user = open.iter().flatten().find(|(program, path)| {
                path.starts_with(&item.path)
                    && !WATCHERS.contains(&&*program.name)
                    && platform::app_of(program).as_ref() != Some(&app.path)
            });
            if let Some((program, _)) = user {
                stay(&item.path, format!("{} is using it. Quit it and try again.", program.name));
                continue;
            }
            let inside = others.iter().find(|other| other.path.starts_with(&item.path));
            let note = inside.map(|other| format!("Another app is in here too: {}.", other.name));
            let note = note.or_else(|| is_private.then(|| GUARDED.to_owned()));
            items.extend(self::item(item, measured, note).map(|item| Item {
                is_private,
                ticked: item.ticked && !is_private,
                ..item
            }));
        }
        for (place, (record, found_by)) in moved {
            match self.moves.can_remove(&record) {
                Ok(at) => items.push(Item {
                    path: place,
                    is_folder: true,
                    allocated: record.size_bytes,
                    // It frees space on the drive, not on this Mac.
                    frees_at_least: 0,
                    files: record.files,
                    last_used: None,
                    found_by,
                    // What is in Containers is never ticked, wherever it is now.
                    ticked: found_by >= FoundBy::Id && !rules.is_protected(&record.original_path),
                    is_private: false,
                    about: leftovers::ON_DRIVE,
                    note: None,
                    drive: Some(Drive {
                        name: record.volume_name,
                        connected: at.is_some(),
                        move_id: record.move_id,
                    }),
                    identity: (0, 0),
                }),
                Err(error) => stay(&place, format!("Moved to {}. {error}", record.volume_name)),
            }
        }
        // Each kind together: the surest and then the biggest kind first.
        let mut kinds: HashMap<&str, (FoundBy, u64)> = HashMap::new();
        for item in &items {
            let kind = kinds.entry(item.about.title).or_insert((item.found_by, 0));
            *kind = (kind.0.max(item.found_by), kind.1 + item.allocated);
        }
        items.sort_by_key(|item| {
            let kind = (kinds[item.about.title], item.about.title);
            (item.path != app.path, Reverse(kind), Reverse((item.found_by, item.allocated)))
        });
        let open = match open {
            Some(open) => open,
            None => platform::open_files().map_err(CleanError::UseUnknown)?,
        };
        let is_running = open.iter().any(|(program, path)| {
            path.starts_with(&app.path) && platform::app_of(program).as_ref() == Some(&app.path)
        });
        Ok(Plan { app, items, stays, is_running })
    }

    fn measure(&self, path: &Path, cancel: &CancelToken) -> Result<Measured> {
        let meta =
            path.symlink_metadata().map_err(|error| CleanError::Unreadable(path.to_path_buf(), error))?;
        if !meta.is_dir() {
            let allocated = meta.blocks() * 512;
            let private = if meta.nlink() > 1 { 0 } else { platform::private_size(path).unwrap_or(0) };
            return Ok(Measured {
                is_folder: false,
                allocated,
                frees_at_least: private.min(allocated),
                files: 1,
                last_used: Some(meta.atime().max(meta.mtime())),
                is_readable: true,
                holds_protected: false,
            });
        }
        let options = ScanOptions { deep: true, ..ScanOptions::new(&self.moves.home) };
        let scan = match scan(path, &options, cancel, &mut |_| {}) {
            Ok(scan) => scan,
            Err(error) => return Err(CleanError::from(error).into()),
        };
        if !scan.complete {
            return Err(CleanError::Cancelled.into());
        }
        let view = scan.view(0, &ViewOptions::default()).expect("a scan always has a root");
        Ok(Measured {
            is_folder: true,
            allocated: view.allocated,
            frees_at_least: view.frees_at_least.unwrap_or(0),
            files: view.files,
            last_used: view.last_used,
            is_readable: !view.incomplete,
            holds_protected: scan.holds_protected(),
        })
    }

    /// Moves the chosen items of a preview to the Trash, by their place in it. The
    /// app has to be one of them: without it, this would only reset the app.
    ///
    /// Everything is looked up again first. What is no longer the same, or no longer
    /// only this app's, stays. `on_item` gets the number of items dealt with so far.
    pub fn uninstall(&self, plan: &Plan, chosen: &[usize], on_item: &mut dyn FnMut(usize)) -> Result<Report> {
        refuse_root()?;
        let _lock = self.moves.lock()?;
        let name = &plan.app.name;
        let mut chosen: Vec<&Item> = plan
            .items
            .iter()
            .enumerate()
            .filter(|(at, _)| chosen.contains(at))
            .map(|(_, item)| item)
            .collect();
        if chosen.is_empty() {
            return refuse("nothing is chosen, so nothing was changed");
        }
        if !plan.app.in_trash && chosen.iter().all(|item| item.path != plan.app.path) {
            return refuse(format!("{name} itself has to go too, so nothing was changed"));
        }
        // First the app, so that its data stays if it does. Then data on drives, because
        // the folders around it can only go after it.
        chosen.sort_by_key(|item| (item.path != plan.app.path, item.drive.is_none()));
        let now = self.plan(&plan.app.path, &CancelToken::default())?;
        if now.is_running {
            return Err(UninstallError::Running(name.clone()));
        }

        let home = &self.moves.home;
        let free = || volume(home).map_or(0, |volume| volume.free);
        let mut ledger = Ledger::begin(home, Some(name.clone()))?;
        let mut report = Report::default();
        report.clean.id = ledger.id;
        report.clean.free_before = free();
        // Why nothing more may be moved.
        let mut stop: Option<String> = None;
        for (number, item) in chosen.into_iter().enumerate() {
            let result = match &stop {
                Some(why) => Err(why.clone()),
                None => self.remove(item, &now, ledger.id, &mut report),
            };
            match result {
                Ok(Some(moved)) => {
                    report.clean.moved.push(moved.clone());
                    let id = moved.record.as_ref().map(|record| record.move_id.clone());
                    if let Err(error) = ledger.add(moved) {
                        stop = Some(format!("stopped, because the undo record could not be saved: {error}"));
                    } else if let Some(id) = id {
                        self.moves.forget_waiting(&id)?;
                    }
                }
                Ok(None) => {}
                Err(reason) => {
                    if item.path == plan.app.path {
                        stop = Some(format!("{name} itself could not be moved, so its data stays too"));
                    }
                    report.clean.kept.push(Kept { path: item.path.clone(), reason });
                }
            }
            on_item(number + 1);
        }
        report.clean.free_after = free();
        Ok(report)
    }

    /// Moves one item, if it still is what the preview showed. `None` if it waits
    /// for its drive.
    fn remove(
        &self,
        item: &Item,
        now: &Plan,
        uninstall: u64,
        report: &mut Report,
    ) -> std::result::Result<Option<Moved>, String> {
        if let Some(stays) = now.stays.iter().find(|stays| stays.path == item.path) {
            return Err(stays.reason.clone());
        }
        let is_same = |other: &&Item| {
            let id = |item: &Item| item.drive.as_ref().map(|drive| drive.move_id.clone());
            other.path == item.path
                && other.identity == item.identity
                && other.found_by == item.found_by
                && id(other) == id(item)
        };
        now.items.iter().find(is_same).ok_or("it changed since the preview")?;
        if let Some(drive) = &item.drive {
            return self.remove_from_drive(&drive.move_id, &now.app.name, uninstall, report);
        }
        let records = self.moves.records().map_err(|error| error.to_string())?;
        if let Some(record) = records.iter().find(|record| record.original_path.starts_with(&item.path)) {
            return Err(format!(
                "it holds the link to {}, which is on {}",
                record.original_path.display(),
                record.volume_name
            ));
        }
        let (rules, trash) = (&self.moves.rules, &*self.moves.trash);
        let result = if item.is_private {
            change::trash_container(rules, trash, &item.path)
        } else {
            change::trash(rules, trash, &item.path).map(|trashed_to| (trashed_to, item.allocated))
        };
        let (trashed_to, allocated) = result.map_err(|error| error.to_string())?;
        let path = item.path.clone();
        Ok(Some(Moved { path, trashed_to, allocated, inode: item.identity.1, record: None }))
    }

    fn remove_from_drive(
        &self,
        id: &str,
        app: &str,
        uninstall: u64,
        report: &mut Report,
    ) -> std::result::Result<Option<Moved>, String> {
        let record = self.moves.set_aside(id, app, uninstall).map_err(|error| error.to_string())?;
        match self.trash_waiting(id) {
            Ok(moved) => Ok(Some(moved)),
            Err(MoveError::DriveGone(_)) => {
                report.waiting.push(Waiting { app: app.to_owned(), uninstall, record, found_at: None });
                Ok(None)
            }
            Err(error) => {
                self.moves.take_back(record).map_err(|error| error.to_string())?;
                Err(error.to_string())
            }
        }
    }

    fn trash_waiting(&self, id: &str) -> std::result::Result<Moved, MoveError> {
        let (record, path, trashed_to, inode) = self.moves.trash_waiting(id)?;
        let allocated = record.size_bytes;
        Ok(Moved { path, trashed_to, allocated, inode, record: Some(Box::new(record)) })
    }

    /// The user agreed: moves data that waited for its drive to the Trash there.
    pub fn finish(&self, id: &str) -> Result<clean::Report> {
        refuse_root()?;
        let _lock = self.moves.lock()?;
        let waiting = self.moves.waiting()?.into_iter().find(|waiting| waiting.record.move_id == id);
        let Some(waiting) = waiting else { return refuse("this data is no longer waiting") };
        if waiting.found_at.is_none() {
            return Err(MoveError::DriveGone(waiting.record.volume_name).into());
        }
        let mut ledger = Ledger::begin(&self.moves.home, Some(waiting.app))?;
        let moved = self.trash_waiting(id)?;
        ledger.add(moved.clone()).map_err(CleanError::NoRecord)?;
        self.moves.forget_waiting(id)?;
        Ok(clean::Report { id: ledger.id, moved: vec![moved], ..clean::Report::default() })
    }

    /// Undoes the latest uninstall that can be undone.
    pub fn undo_last(&self) -> Result<clean::Report> {
        let history = clean::history(&self.moves.home)?;
        let last = history.iter().rev().find(|past| past.app.is_some());
        let last = last.ok_or(CleanError::NothingToPutBack)?;
        Ok(clean::put_back(&self.moves.home, Some(last.id))?)
    }
}

fn item(found: &Leftover, measured: Measured, note: Option<String>) -> Option<Item> {
    // Gone meanwhile.
    let meta = found.path.symlink_metadata().ok()?;
    Some(Item {
        path: found.path.clone(),
        is_folder: measured.is_folder,
        allocated: measured.allocated,
        frees_at_least: measured.frees_at_least,
        files: measured.files,
        last_used: measured.last_used,
        found_by: found.found_by,
        ticked: found.found_by == FoundBy::App || found.found_by == FoundBy::Id && note.is_none(),
        is_private: false,
        about: found.about,
        note,
        drive: None,
        identity: (meta.dev(), meta.ino()),
    })
}
