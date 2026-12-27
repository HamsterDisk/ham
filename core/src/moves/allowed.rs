//! Which folders can move. Moving is in beta, so only kinds of folders that work
//! through a link are on the list, and the folders that apps keep for themselves. Everything else is refused, with
//! the reason.

use std::path::{Path, PathBuf};

use super::{Kind, Method, MoveError, Record, Result, npm};
use crate::platform;
use crate::rules::{Category, Label, Rules};

/// macOS or many programs expect these to be real folders.
const STANDARD: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "Library",
    "Applications",
    "Sites",
];

/// Folders of tools that work through a link.
const TOOLS: &[(&str, Kind)] = &[
    // Package caches.
    (".gradle/caches", Kind::Cache),
    (".cargo/registry", Kind::Cache),
    ("go/pkg/mod", Kind::Cache),
    (".m2/repository", Kind::Data),
    // AI models.
    (".cache/huggingface", Kind::Data),
    (".lmstudio/models", Kind::Data),
    (".cache/lm-studio/models", Kind::Data),
    // Games.
    ("Library/Application Support/EVE Online/SharedCache", Kind::Data),
    // Xcode.
    ("Library/Developer/Xcode/Archives", Kind::Data),
    ("Library/Developer/Xcode/iOS DeviceSupport", Kind::Data),
];

/// Tools with a setting of their own that only the tool itself can change.
const OWN_SETTING: &[(&str, &str)] = &[
    (
        "Library/Application Support/Steam",
        "Steam can do this itself, which is safer than a link: open Settings > Storage, add the drive, and move your games there.",
    ),
    (
        "Library/Application Support/CrossOver/Bottles",
        "CrossOver 24 and later can do this itself, which is safer than a link: open its Settings and change where bottles are stored.",
    ),
    (
        "Library/Android/sdk",
        "Android Studio has its own setting for this, which is safer than a link: open the SDK Manager and change Android SDK Location.",
    ),
    (
        ".ollama",
        "Ollama has its own setting for this, which is safer than a link: in the Ollama app, open Settings and change Model location.",
    ),
    (
        "Library/Developer/Xcode/DerivedData",
        "Xcode has its own setting for this, which is safer than a link: open Settings > Locations and change Derived Data. You can clean this folder afterwards.",
    ),
    (
        "Library/Containers/com.docker.docker",
        "Docker has its own setting for this, which is safer than a link: open Settings > Resources > Advanced and change the disk image location.",
    ),
];

/// Each app keeps a folder of its own in these. Such a folder moves as a whole.
const APP_FOLDERS: &[&str] = &["Library/Application Support", "Library/Caches"];

/// Folders of macOS among those of the apps, in lower case, next to all that start
/// with "com.apple.". Its services expect them in their place.
const MACOS: &[&str] = &[
    "addressbook",
    "ai_26_0",
    "animoji",
    "appplaceholdersyncd",
    "callhistorydb",
    "callhistorytransactions",
    "clouddocs",
    "cloudkit",
    "contactsd",
    "controlcenter",
    "crashreporter",
    "differentialprivacy",
    "diskimages",
    "dock",
    "facetime",
    "familycircle",
    "familycircled",
    "familysettings",
    "fileprovider",
    "gamekit",
    "geoservices",
    "homeenergyd",
    "icdd",
    "icloud",
    "icloudmailagent",
    "identityservicesd",
    "intelligenceflow",
    "knowledge",
    "locationaccessstored",
    "metadata",
    "mobilesync",
    "music",
    "networkserviceproxy",
    "passkit",
    "sesstorage",
    "siri",
    "sirientitycache",
    "spotlight",
    "stickersd",
    "syncservices",
    "temporaryitems",
    "tipsd",
    "tv",
    "videosubscriptionsd",
];

/// What apps that sync with a cloud call their folders, in lower case.
const CLOUD_APPS: &[&str] =
    &["dropbox", "onedrive", "google/drivefs", "com.microsoft.onedrive", "box", "pcloud"];

/// Files that show a folder is a project.
const PROJECT: &[&str] = &[
    ".git",
    "package.json",
    "Cargo.toml",
    "Package.swift",
    "Podfile",
    "go.mod",
    "pyproject.toml",
    "composer.json",
    "Gemfile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];

/// Files that show a folder is kept in sync by a cloud service.
const SYNCED: &[&str] = &[".dropbox", ".dropbox.cache", ".tmp.drivedownload", ".tmp.driveupload"];

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(MoveError::Refused(why.into()))
}

fn is_in(path: &str, base: &str) -> bool {
    path.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// What to do instead, for a folder whose own app can move it.
pub(super) fn own_setting(inside: &str) -> Option<&'static str> {
    OWN_SETTING.iter().find(|(path, _)| *path == inside).map(|(_, how)| *how)
}

/// The big part of an app's folder that can live elsewhere by itself, so that the
/// rest can stay.
pub(super) fn big_part(inside: &str) -> Option<&'static str> {
    let (_, "") = app_folder(inside)? else { return None };
    let known = OWN_SETTING.iter().map(|(path, _)| *path).chain(TOOLS.iter().map(|(path, _)| *path));
    known.into_iter().find(|path| *path != inside && is_in(path, inside))
}

/// The folder that an app has for itself in one of `APP_FOLDERS`, and what is below it.
fn app_folder(inside: &str) -> Option<(&str, &str)> {
    let rest = APP_FOLDERS.iter().find_map(|base| inside.strip_prefix(base)?.strip_prefix('/'))?;
    Some(rest.split_once('/').unwrap_or((rest, "")))
}

fn check_app_folder(folder: &Path, name: &str, below: &str) -> Result<()> {
    let lower = name.to_lowercase();
    if lower.starts_with("com.apple.") || MACOS.contains(&&*lower) {
        return refuse("This folder belongs to macOS, which expects it in its place.");
    }
    if lower.contains("hamsterdisk") {
        return refuse("HamsterDisk needs this folder to find what it moved.");
    }
    if !below.is_empty() {
        return refuse(format!("This is part of an app's folder. Move all of {name} instead."));
    }
    let syncs = CLOUD_APPS.iter().any(|app| match app.split_once('/') {
        Some((maker, app)) => lower == maker && folder.join(app).symlink_metadata().is_ok(),
        None => lower.starts_with(app) && !lower[app.len()..].starts_with(char::is_alphabetic),
    });
    if syncs || lower.starts_with("onedrive") {
        return refuse("This app keeps files in sync with a cloud. Moving its folder could confuse it.");
    }
    Ok(())
}

/// Decides about one folder. `folder` must have its links resolved.
pub(super) fn check(rules: &Rules, home: &Path, folder: &Path, records: &[Record]) -> Result<(Kind, Method)> {
    let Some(inside) = rules.inside_home(folder) else {
        return if rules.is_protected(folder) {
            refuse("This folder is on the never touch list.")
        } else {
            refuse("Only folders inside your home folder can move.")
        };
    };
    if let Some((_, how)) = OWN_SETTING.iter().find(|(path, _)| is_in(&inside, path)) {
        return refuse(*how);
    }
    let class = rules.classify_path(folder, true, false);
    if class.label == Label::DontTouch {
        return refuse(format!("This folder is on the never touch list. {}", class.reason));
    }
    if inside.is_empty() || STANDARD.contains(&&*inside) {
        return refuse("macOS expects this folder in its place. Move a folder inside it instead.");
    }
    for record in records {
        let places = [Some(&record.original_path), record.backup.as_ref().map(|backup| &backup.path)];
        if places.into_iter().flatten().any(|place| place.starts_with(folder) || folder.starts_with(place)) {
            return refuse(format!(
                "HamsterDisk has already moved {}, or is moving it.",
                record.original_path.display()
            ));
        }
    }
    let is_synced = |folder: &Path| SYNCED.iter().any(|name| folder.join(name).symlink_metadata().is_ok());
    if platform::is_in_icloud(folder) || folder.ancestors().take_while(|path| *path != home).any(is_synced) {
        return refuse(
            "A cloud service keeps this folder in sync. A link could remove it from your other devices.",
        );
    }

    if inside == npm::CACHE {
        return match npm::get(home)? {
            Some(place) if place != folder => {
                refuse(format!("npm keeps its cache in {}, so this folder is an old one.", place.display()))
            }
            _ => Ok((Kind::Cache, Method::ToolSetting)),
        };
    }
    if is_in(&inside, npm::CACHE) {
        return refuse("This is part of npm's cache. Move the whole .npm folder instead.");
    }
    if let Some((_, kind)) = TOOLS.iter().find(|(path, _)| *path == inside) {
        return Ok((*kind, Method::Symlink));
    }
    if let Some((name, below)) = app_folder(&inside) {
        check_app_folder(folder, name, below)?;
        // Only what the app creates again may be replaced without asking.
        return Ok((if class.label == Label::Safe { Kind::Cache } else { Kind::Data }, Method::Symlink));
    }
    const NOT_YET: &str = "Moving is in beta, and this kind of folder has not been tested yet.";
    let hidden_or_app =
        inside.split('/').any(|part| part.starts_with('.') || part.to_lowercase().ends_with(".app"));
    if hidden_or_app || is_in(&inside, "Library") || is_in(&inside, "Applications") {
        return refuse(NOT_YET);
    }

    // A project moves as a whole: git and most tools don't look through a link
    // in the middle of one.
    let holds = |folder: &Path, name: &str| folder.join(name).symlink_metadata().is_ok();
    let above = folder.ancestors().skip(1).take_while(|path| *path != home);
    let around: Option<PathBuf> = above.filter(|path| holds(path, ".git")).last().map(Path::to_path_buf);
    if let Some(project) = around {
        return refuse(format!(
            "This folder is part of a project. Move all of {} instead.",
            project.display()
        ));
    }
    let parts_of_project = folder
        .strip_prefix(home)
        .unwrap_or(folder)
        .iter()
        .any(|name| name.to_str().is_some_and(|name| rules.is_project_part(name)));
    if parts_of_project && matches!(class.category, Category::BuildOutput | Category::Dependencies) {
        return refuse("This folder is part of a project. Move the whole project instead.");
    }
    let is_project = PROJECT.iter().any(|name| holds(folder, name));
    Ok((if is_project { Kind::Project } else { Kind::Data }, Method::Symlink))
}
