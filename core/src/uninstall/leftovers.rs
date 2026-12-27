//! What an app leaves behind, and how sure it is that it belongs to the app.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::apps::{App, plain};
use crate::moves::store::FOLDER as OWN_RECORDS;
use crate::rules::{About, Rules};

/// Ordered from least to most sure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundBy {
    /// Only the name fits, and another program can have the same one.
    Name,
    /// It has a longer ID that starts with the one of the app.
    StartOfId,
    /// The ID of the app or of one of its parts.
    Id,
    /// The app itself, or something that starts it.
    App,
}

pub(super) const APP: About = About {
    title: "The app",
    effect: "You have to download it again to use it, and may have to enter a license again.",
    advice: "",
    back: "",
};
const DATA: About = About {
    title: "App data",
    effect: "What the app stored for you. This can be documents, accounts, history or projects that exist nowhere else.",
    advice: "Look inside first if you are not sure.",
    back: "",
};
pub(super) const ON_DRIVE: About = About {
    title: "App data on a drive",
    effect: "A folder that you moved to a drive. It can hold documents or projects that exist nowhere else.",
    advice: "Look inside first if you are not sure.",
    back: "",
};
const PRIVATE: About = About {
    title: "Private app data",
    effect: "What the app stored for you in a folder that macOS guards. Apps from the App Store keep nearly everything here, also documents that exist nowhere else.",
    advice: "Look inside first if you are not sure.",
    back: "",
};
const HIDDEN: About = About {
    title: "Hidden folders in your home folder",
    effect: "Settings, sign-ins or downloads. Folders like these often belong to a command-line tool with the same name.",
    advice: "Tick it only if you don't use such a tool.",
    back: "",
};
const SETTINGS: About = About {
    title: "Settings",
    effect: "If you install the app again, it starts with its standard settings.",
    advice: "",
    back: "",
};
const CACHES: About = About {
    title: "Caches",
    effect: "Files that the app can usually create or download again.",
    advice: "",
    back: "",
};
const LOGS: About =
    About { title: "Logs", effect: "The old log entries of the app are gone.", advice: "", back: "" };
const WEB: About = About {
    title: "Website data",
    effect: "Cookies and data of websites in the app. If you install it again, you have to sign in again.",
    advice: "",
    back: "",
};
const WINDOWS: About = About {
    title: "Window positions",
    effect: "The app forgets which windows were open when you last quit it.",
    advice: "",
    back: "",
};
const LOGIN: About = About {
    title: "Login items",
    effect: "This starts a part of the app by itself. Without the app it has nothing to start.",
    advice: "",
    back: "",
};
const SCRIPTS: About = About {
    title: "Scripts",
    effect: "Scripts that the app may run. You may have written some of them yourself.",
    advice: "",
    back: "",
};

/// How the items of a folder are named.
#[derive(Clone, Copy, PartialEq)]
enum Names {
    /// By ID, or by the name of the app, maybe in a folder of the maker.
    Any,
    /// Only by ID. A name proves nothing here.
    Ids,
    /// Files that say themselves what they start.
    LoginItems,
}

/// Folders in a Library folder where apps leave things.
const PLACES: &[(&str, Names, About)] = &[
    ("Application Support", Names::Any, DATA),
    ("Containers", Names::Ids, PRIVATE),
    ("Group Containers", Names::Ids, DATA),
    ("Application Scripts", Names::Ids, SCRIPTS),
    ("Caches", Names::Any, CACHES),
    ("Logs", Names::Any, LOGS),
    ("Preferences", Names::Ids, SETTINGS),
    ("Preferences/ByHost", Names::Ids, SETTINGS),
    ("HTTPStorages", Names::Ids, WEB),
    ("WebKit", Names::Ids, WEB),
    ("Cookies", Names::Ids, WEB),
    ("Saved Application State", Names::Ids, WINDOWS),
    ("LaunchAgents", Names::LoginItems, LOGIN),
    ("LaunchDaemons", Names::LoginItems, LOGIN),
    ("PrivilegedHelperTools", Names::Ids, LOGIN),
];

/// Hidden folders that many programs share, or that are no app's.
const NOT_AN_APP: &[&str] = &[
    "aws", "bin", "bun", "cache", "cargo", "config", "git", "gnupg", "kube", "local", "npm", "nvm", "rustup",
    "ssh", "trash",
];

/// Folders in Application Support that macOS uses itself.
const OF_MACOS: &[&str] = &[
    "AddressBook",
    "App Store",
    "CallHistoryDB",
    "CallHistoryTransactions",
    "CloudDocs",
    "FileProvider",
    "Knowledge",
    "MobileSync",
    "SyncServices",
];

/// Names that apps give to a part of their own data. An app that is called the
/// same has nothing to do with them.
const GENERAL: &[&str] = &["app", "cache", "code", "data", "local", "logs", "messages", "store", "user"];

/// Endings that say what a file is, not whose.
const ENDS: &[&str] = &[".plist", ".savedstate", ".binarycookies", ".shipit"];

pub(super) struct Leftover {
    pub path: PathBuf,
    pub found_by: FoundBy,
    pub about: About,
}

/// The ID in the name of a file or folder, in lower case.
fn id_in(name: &str) -> String {
    let mut id = name.to_lowercase();
    loop {
        let end = ENDS.iter().find_map(|end| id.strip_suffix(end));
        // Settings for only this Mac carry its number.
        let number = || {
            id.rsplit_once('.').filter(|(_, last)| uuid::Uuid::try_parse(last).is_ok()).map(|(rest, _)| rest)
        };
        let Some(rest) = end.or_else(number) else { break };
        id.truncate(rest.len());
    }
    // Folders that apps of one maker can share start with "group" or the maker's code.
    if let Some((first, rest)) = id.split_once('.') {
        let is_code = |code: &str| code.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        let is_team = first.len() == 10 && name.get(..10).is_some_and(is_code);
        if first == "group" || is_team && rest.contains('.') {
            id = rest.to_owned();
        }
    }
    id
}

fn by_id(app: &App, name: &str) -> Option<FoundBy> {
    let id = id_in(name);
    if app.ids.contains(&id) {
        return Some(FoundBy::Id);
    }
    let own = app.id.as_ref()?.to_lowercase();
    id.strip_prefix(&own)?.starts_with('.').then_some(FoundBy::StartOfId)
}

/// "Google/Chrome" is Google Chrome, and "JetBrains/PhpStorm2026.2" is PhpStorm.
fn by_name(app: &App, maker: Option<&str>, name: &str) -> bool {
    let name = plain(name);
    if maker.is_some_and(|maker| app.names.contains(&(plain(maker) + &name))) {
        return true;
    }
    // In the folder of another program, these are parts of its data.
    if maker.is_some() && GENERAL.contains(&&*name) {
        return false;
    }
    let unversioned = name.trim_end_matches(|letter: char| letter.is_ascii_digit());
    app.names.contains(&name) || app.names.contains(unversioned)
}

/// True if a file for `launchd` starts something in the app.
fn starts(app: &App, file: &Path) -> bool {
    let Ok(plist::Value::Dictionary(job)) = plist::Value::from_file(file) else { return false };
    let first = job.get("ProgramArguments").and_then(|list| list.as_array()?.first()?.as_string());
    let programs = job.get("Program").and_then(|program| program.as_string()).into_iter().chain(first);
    programs.map(Path::new).any(|program| program.starts_with(&app.path))
}

/// The items in a folder, in a fixed order, with their names.
fn names(folder: &Path) -> Vec<(PathBuf, String)> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries
        .filter_map(|entry| Some((entry.path(), entry.file_name().into_string().ok()?)))
        .filter(|(_, name)| name != ".DS_Store" && name != ".localized")
        .collect();
    names.sort();
    names
}

/// True for a folder that a maker may use for several apps. The folders of macOS are
/// none, and for some of them it asks the user before a program may look inside.
fn is_makers(path: &Path, name: &str) -> bool {
    let is_of_macos = name.starts_with("com.apple.") || OF_MACOS.contains(&name);
    !is_of_macos && path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// Everything that belongs to `app`, or may belong to it.
pub(super) fn find(app: &App, home: &Path, library: &Path) -> Vec<Leftover> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |path: PathBuf, found_by, about| {
        if seen.insert(path.clone()) {
            found.push(Leftover { path, found_by, about });
        }
    };
    let own = home.join("Library");
    for library in [&*own, library] {
        for &(place, kind, about) in PLACES {
            for (path, name) in names(&library.join(place)) {
                // The way back for cleans, uninstalls and moves.
                if path == home.join(OWN_RECORDS) {
                    continue;
                }
                if let Some(found_by) = by_id(app, &name) {
                    add(path, found_by, about);
                } else if kind == Names::LoginItems && starts(app, &path) {
                    add(path, FoundBy::App, about);
                } else if kind == Names::Any && by_name(app, None, &name) {
                    add(path, FoundBy::Name, about);
                } else if kind == Names::Any && is_makers(&path, &name) {
                    // Look into the folder of a maker, but not further.
                    for (path, inner) in names(&path) {
                        if let Some(found_by) = by_id(app, &inner) {
                            add(path, found_by, about);
                        } else if by_name(app, Some(&name), &inner) {
                            add(path, FoundBy::Name, about);
                        }
                    }
                }
            }
        }
    }
    let hidden = names(home).into_iter().filter_map(|(path, name)| {
        let name = name.strip_prefix('.')?.to_owned();
        Some((path, name))
    });
    for (path, name) in hidden.chain(names(&home.join(".config"))) {
        if !NOT_AN_APP.contains(&&*name.to_lowercase()) && by_name(app, None, &name) {
            add(path, FoundBy::Name, HIDDEN);
        }
    }
    found
}

/// The app that uses an item too, by its ID or its name, or because its data is inside.
pub(super) fn shared_with<'a>(item: &Leftover, app: &App, others: &[&'a App]) -> Option<&'a App> {
    let name = item.path.file_name()?.to_str()?;
    let maker = item.path.parent().and_then(|parent| parent.file_name()?.to_str());
    let length = |app: &App| app.id.as_ref().map_or(0, String::len);
    let inside: Vec<String> = match item.path.symlink_metadata() {
        // Looking into it makes macOS ask the user, and only one app uses it anyway.
        _ if item.about == PRIVATE => Vec::new(),
        Ok(meta) if meta.is_dir() => names(&item.path).into_iter().map(|(_, name)| name).collect(),
        _ => Vec::new(),
    };
    others.iter().copied().find(|other| {
        // An ID says more than a name, and a whole ID more than the start of one.
        let same = match by_id(other, name) {
            Some(FoundBy::Id) => true,
            Some(_) if item.found_by == FoundBy::StartOfId => length(other) > length(app),
            Some(_) => item.found_by == FoundBy::Name,
            None => item.found_by == FoundBy::Name && by_name(other, maker, name),
        };
        same || inside.iter().any(|inner| {
            by_id(other, inner) == Some(FoundBy::Id) || other.names.contains(&(plain(name) + &plain(inner)))
        })
    })
}

/// Why an item can't go, whoever it belongs to.
pub(super) fn off_limits(item: &Leftover, rules: &Rules) -> Option<&'static str> {
    let meta = item.path.symlink_metadata().ok()?;
    if rules.is_protected(&item.path) && !rules.is_container(&item.path) {
        let is_shared = item.path.iter().any(|part| part == "Group Containers");
        return Some(if is_shared {
            "On the never touch list: private data that several apps can share. You can remove it yourself in Finder."
        } else {
            "On the never touch list."
        });
    }
    if meta.is_symlink() {
        return Some("A link to another place, so what it leads to may be used by something else.");
    }
    if meta.uid() != crate::clean::user() {
        return Some(
            "It belongs to macOS or another user, so removing it needs an administrator. You can do that in Finder.",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, id: &str) -> App {
        App {
            path: format!("/Applications/{name}.app").into(),
            name: name.into(),
            id: Some(id.into()),
            version: None,
            in_trash: false,
            is_background: false,
            names: [plain(name)].into(),
            ids: [id.to_lowercase()].into(),
        }
    }

    #[test]
    fn reads_the_id_in_a_name() {
        for name in [
            "org.example.Notes",
            "org.example.Notes.plist",
            "org.example.notes.ShipIt",
            "org.example.Notes.savedState",
            "org.example.Notes.0300C33C-2C91-4AFB-A2C1-736B8C33C8B9.plist",
            "org.example.Notes.ShipIt.0300C33C-2C91-4AFB-A2C1-736B8C33C8B9.plist",
            "group.org.example.Notes",
            "ABCDE12345.org.example.Notes",
        ] {
            assert_eq!(id_in(name), "org.example.notes", "{name}");
        }
        // Letters that take more than one byte.
        assert_eq!(id_in("ёжик.Ёжик"), "ёжик.ёжик");
        assert_eq!(id_in("абвгд.x.y"), "абвгд.x.y");
    }

    #[test]
    fn tells_ids_apart() {
        let chrome = app("Google Chrome", "com.google.Chrome");
        assert_eq!(by_id(&chrome, "com.google.chrome.plist"), Some(FoundBy::Id));
        assert_eq!(by_id(&chrome, "com.google.Chrome.canary.plist"), Some(FoundBy::StartOfId));
        for name in ["com.google.ChromeRemote.plist", "com.google", "Chrome", "com.google.Keystone"] {
            assert_eq!(by_id(&chrome, name), None, "{name}");
        }
    }

    #[test]
    fn tells_names_apart() {
        let chrome = app("Google Chrome", "com.google.Chrome");
        assert!(by_name(&chrome, Some("Google"), "Chrome") && by_name(&chrome, None, "Google Chrome"));
        assert!(!by_name(&chrome, None, "Google") && !by_name(&chrome, None, "Chrome"));
        assert!(by_name(&app("PhpStorm", "com.jetbrains.PhpStorm"), Some("JetBrains"), "PhpStorm2026.2"));
        // A number alone is not a version of everything.
        assert!(!by_name(&chrome, None, "2026"));
    }
}
