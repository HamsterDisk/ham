//! The apps on this Mac: what they are called, and where they are.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

/// Folders in an app that hold its parts, which have IDs of their own.
const PARTS: &[&str] = &[
    "Contents/Frameworks",
    "Contents/Helpers",
    "Contents/Library/LoginItems",
    "Contents/Library/SystemExtensions",
    "Contents/PlugIns",
    "Contents/Resources",
    "Contents/XPCServices",
];
const PART_ENDS: &[&str] = &["app", "appex", "xpc", "systemextension"];

/// Last parts of IDs that say nothing about the app.
const GENERAL: &[&str] = &[
    "agent",
    "app",
    "application",
    "browser",
    "client",
    "code",
    "desktop",
    "electron",
    "helper",
    "ios",
    "launcher",
    "mac",
    "macos",
    "main",
    "osx",
    "player",
    "viewer",
];

/// How deep to look for apps in a folder such as Applications.
const DEPTH: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct App {
    pub path: PathBuf,
    /// As Finder shows it.
    pub name: String,
    pub id: Option<String>,
    pub version: Option<String>,
    /// It is in the Trash already, so only what it left behind can go.
    pub in_trash: bool,
    /// It says itself that it never shows a window.
    #[serde(skip)]
    pub(super) is_background: bool,
    /// Every name it goes by, only letters and digits.
    #[serde(skip)]
    pub(super) names: BTreeSet<String>,
    /// Its own ID and those of its parts, in lower case.
    #[serde(skip)]
    pub(super) ids: BTreeSet<String>,
}

/// A name without what people and programs write differently.
pub(super) fn plain(name: &str) -> String {
    name.chars().filter(|letter| letter.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn info(bundle: &Path) -> Option<plist::Dictionary> {
    let read = |path: PathBuf| plist::Value::from_file(path).ok()?.into_dictionary();
    read(bundle.join("Contents/Info.plist")).or_else(|| {
        // Apps made for iPhone and iPad come in a wrapper.
        let mut inner = fs::read_dir(bundle.join("Wrapper")).ok()?.flatten();
        let app = inner.find(|entry| entry.path().extension().is_some_and(|end| end == "app"))?;
        read(app.path().join("Info.plist"))
    })
}

fn text(info: &plist::Dictionary, key: &str) -> Option<String> {
    info.get(key)?.as_string().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

pub(super) fn is_trash(path: &Path) -> bool {
    path.iter().any(|part| part == ".Trash" || part == ".Trashes")
}

/// An ID without a dot, such as "app", could be anybody's.
fn is_whole(id: &str) -> bool {
    id.trim_matches('.').contains('.')
}

impl App {
    /// `None` if this is no app.
    pub(super) fn read(path: &Path) -> Option<App> {
        if path.extension().is_none_or(|end| end != "app") {
            return None;
        }
        let info = info(path)?;
        let name = path.file_stem()?.to_string_lossy().into_owned();
        let id = text(&info, "CFBundleIdentifier").filter(|id| is_whole(id));
        let keys = ["CFBundleName", "CFBundleDisplayName", "CFBundleExecutable"];
        let names = keys.iter().filter_map(|key| text(&info, key)).chain([name.clone()]);
        // The last part of "com.microsoft.VSCode" is what some of its folders are called.
        let last = id.as_ref().and_then(|id| id.rsplit('.').next()).map(plain);
        let last = last.filter(|name| !GENERAL.contains(&&**name));
        let names = names.map(|name| plain(&name)).chain(last);
        let names = names.filter(|name| name.chars().count() > 2).collect();
        let mut ids = BTreeSet::new();
        if let Some(id) = &id {
            let id = id.to_lowercase();
            let below = format!("{id}.");
            ids.extend(parts(path).into_iter().filter(|part| part.starts_with(&below)));
            ids.insert(id);
        }
        let version = text(&info, "CFBundleShortVersionString");
        let is_background = info.get("LSBackgroundOnly").is_some_and(|value| {
            value.as_boolean() == Some(true) || matches!(value.as_string(), Some("1" | "true" | "YES"))
        });
        Some(App {
            name,
            id,
            version,
            in_trash: is_trash(path),
            is_background,
            names,
            ids,
            path: path.to_path_buf(),
        })
    }

    /// An app that was not looked into, so its parts and other names are unknown.
    fn known(path: PathBuf, id: Option<String>) -> Option<App> {
        let name = path.file_stem()?.to_string_lossy().into_owned();
        let id = id.filter(|id| is_whole(id));
        let names = [plain(&name)].into_iter().filter(|name| name.chars().count() > 2).collect();
        let ids = id.iter().map(|id| id.to_lowercase()).collect();
        Some(App { name, id, version: None, in_trash: false, is_background: false, names, ids, path })
    }

    /// True for a program that another one brought along and starts by itself.
    pub(super) fn is_helper(&self) -> bool {
        let hidden = ["/Users/Shared", "/usr", "/opt", "/private/var"];
        // Makers such as Adobe keep helpers in folders of their own there.
        let in_utilities = self.path.strip_prefix("/Applications/Utilities");
        self.is_background
            || self.path.iter().any(|part| part == "Library")
            || hidden.iter().any(|folder| self.path.starts_with(folder))
            || in_utilities.is_ok_and(|inside| inside.iter().count() > 1)
            || plain(&self.name).ends_with("helper")
    }

    /// True for a helper of `app` that it keeps outside of itself.
    pub(super) fn is_helper_of(&self, app: &App) -> bool {
        let (Some(own), Some(id)) = (&self.id, &app.id) else { return false };
        let own = own.to_lowercase();
        own.strip_prefix(&id.to_lowercase()).is_some_and(|rest| rest.starts_with('.'))
    }

    /// True if this app is known by the same ID.
    pub(super) fn is_same(&self, other: &App) -> bool {
        match (&self.id, &other.id) {
            (Some(one), Some(two)) => one.eq_ignore_ascii_case(two),
            _ => false,
        }
    }
}

/// The IDs of helpers and extensions in an app.
fn parts(app: &Path) -> Vec<String> {
    let folders = PARTS.iter().flat_map(|folder| fs::read_dir(app.join(folder)).into_iter().flatten());
    let is_part = |path: &PathBuf| {
        path.extension().is_some_and(|end| PART_ENDS.iter().any(|part| end.eq_ignore_ascii_case(part)))
    };
    let parts = folders.flatten().map(|entry| entry.path()).filter(is_part);
    parts.filter_map(|part| Some(text(&info(&part)?, "CFBundleIdentifier")?.to_lowercase())).collect()
}

fn look_in(folder: &Path, depth: usize, found: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if path.extension().is_some_and(|end| end == "app") {
            found.insert(path);
        } else if depth > 1 {
            look_in(&path, depth - 1, found);
        }
    }
}

/// Apps in other places, such as Downloads or another drive. Without an answer
/// from Spotlight, only the usual places count.
///
/// The IDs come from Spotlight too: macOS asks the user before a program may read
/// anything in folders such as Desktop.
fn ask_spotlight() -> Vec<(PathBuf, Option<String>)> {
    let query = "kMDItemContentType == 'com.apple.application-bundle'";
    let command = Command::new("/usr/bin/mdfind").args(["-0", "-attr", ID_KEY, query]).output();
    let Ok(output) = command else { return Vec::new() };
    let text = String::from_utf8_lossy(&output.stdout);
    let lines = text.split('\0').filter(|line| !line.is_empty());
    lines.map(|line| (PathBuf::from(path_and_id(line).0), path_and_id(line).1)).collect()
}

const ID_KEY: &str = "kMDItemCFBundleIdentifier";

fn path_and_id(line: &str) -> (&str, Option<String>) {
    match line.rsplit_once(&format!("   {ID_KEY} = ")) {
        Some((path, "(null)")) => (path, None),
        Some((path, id)) => (path, Some(id.to_owned())),
        None => (line, None),
    }
}

/// Every installed app, sorted by name. Those in the Trash don't count.
pub(super) fn installed(folders: &[PathBuf], spotlight: bool) -> Vec<App> {
    let mut paths = BTreeSet::new();
    for folder in folders {
        look_in(folder, DEPTH, &mut paths);
    }
    let mut elsewhere = if spotlight { ask_spotlight() } else { Vec::new() };
    elsewhere.retain(|(path, _)| !paths.contains(path));
    let is_own = |path: &PathBuf| {
        let inside_app =
            path.ancestors().skip(1).any(|parent| parent.extension().is_some_and(|end| end == "app"));
        let in_simulator = path.iter().any(|part| part == "CoreSimulator");
        !inside_app && !in_simulator && !is_trash(path)
    };
    // Links lead to an app that is found by itself.
    let is_real = |path: &PathBuf| path.canonicalize().is_ok_and(|real| real == *path);
    let read = paths.iter().filter(|path| is_own(path) && is_real(path)).filter_map(|path| App::read(path));
    let known = elsewhere.into_iter().filter(|(path, _)| is_own(path) && is_real(path));
    let mut apps: Vec<App> = read.chain(known.filter_map(|(path, id)| App::known(path, id))).collect();
    apps.sort_by_key(|app| (app.name.to_lowercase(), app.path.clone()));
    apps
}

#[cfg(test)]
mod tests {
    use super::{App, path_and_id, plain};

    #[test]
    fn tells_helpers_from_apps() {
        let is_helper = |path: &str| App::known(path.into(), None).unwrap().is_helper();
        for path in [
            "/Users/Shared/Game.net/Agent/Agent.app",
            "/Applications/Utilities/Maker Sync/Sync/Loader.app",
            "/Applications/Maker/cai-helper.app",
            "/Users/me/Library/Application Support/x/Updater.app",
            "/usr/local/Cellar/python/3/IDLE 3.app",
        ] {
            assert!(is_helper(path), "{path}");
        }
        for path in [
            "/Applications/Notes.app",
            "/Applications/Maker Paint 2022/Paint.app",
            "/Applications/Utilities/Tool.app",
            "/Users/me/Applications/Games/Game.app",
            "/Volumes/SSD/Games/Game.app",
        ] {
            assert!(!is_helper(path), "{path}");
        }
    }

    #[test]
    fn reads_what_spotlight_says() {
        let line = "/Users/me/My   Game.app   kMDItemCFBundleIdentifier = org.example.Game";
        assert_eq!(path_and_id(line), ("/Users/me/My   Game.app", Some("org.example.Game".into())));
        assert_eq!(path_and_id("/x.app   kMDItemCFBundleIdentifier = (null)"), ("/x.app", None));
    }

    #[test]
    fn names_compare_without_spaces_and_signs() {
        assert_eq!(plain("Brave-Browser"), plain("Brave Browser"));
        assert_eq!(plain("zoom.us"), "zoomus");
        assert_eq!(plain("Жук 2"), "жук2");
    }
}
