//! Safety labels. A path is **Safe** only when a rule here says so, and the
//! "never touch" list wins over every other rule.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Ordered from least to most careful, so the label of a folder can be raised
/// to the most careful label found inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Label {
    Safe,
    CheckFirst,
    DontTouch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Cache,
    Logs,
    BuildOutput,
    Dependencies,
    DeveloperTools,
    AiModels,
    Apps,
    AppData,
    Documents,
    Media,
    Backups,
    Trash,
    System,
    Private,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub label: Label,
    pub category: Category,
    pub reason: &'static str,
    /// False for the fallback, which children do not inherit as a match.
    matched: bool,
}

const UNMATCHED: Class = Class {
    label: Label::CheckFirst,
    category: Category::Other,
    reason: "No rule covers this, so look inside before you remove it.",
    matched: false,
};

const fn class(label: Label, category: Category, reason: &'static str) -> Class {
    Class { label, category, reason, matched: true }
}

use Category as C;
use Label::{CheckFirst, DontTouch, Safe};

const APP_CACHE: &str = "Apps rebuild their caches when they need them.";
const REDOWNLOAD: &str = "Downloaded packages. The tool downloads them again when needed.";
const MODELS: &str = "Downloaded AI models. Large to download again, and some may no longer be available.";

/// Paths relative to a home folder. The most specific match on a path wins.
const HOME_RULES: &[(&str, Class)] = &[
    ("Library/Caches", class(Safe, C::Cache, APP_CACHE)),
    // Not Safe, although it is in Caches: the IDE keeps real history here.
    (
        "Library/Caches/JetBrains",
        class(
            CheckFirst,
            C::DeveloperTools,
            "IDE caches, mixed with Local History: the IDE's own record of your edits.",
        ),
    ),
    (
        "Library/Caches/pypoetry/virtualenvs",
        class(CheckFirst, C::Dependencies, "Python environments that your projects use."),
    ),
    ("Library/Logs", class(Safe, C::Logs, "Logs written by apps. New ones are created as needed.")),
    (".cache", class(Safe, C::Cache, APP_CACHE)),
    (".cache/huggingface", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/lm-studio", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/torch", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/whisper", class(CheckFirst, C::AiModels, MODELS)),
    (".ollama", class(CheckFirst, C::AiModels, MODELS)),
    (".lmstudio", class(CheckFirst, C::AiModels, MODELS)),
    (".npm/_cacache", class(Safe, C::Cache, REDOWNLOAD)),
    (".npm/_logs", class(Safe, C::Logs, "Logs written by npm.")),
    (".gradle/caches", class(Safe, C::Cache, REDOWNLOAD)),
    (".cargo/registry", class(Safe, C::Cache, REDOWNLOAD)),
    (".cargo/git", class(Safe, C::Cache, REDOWNLOAD)),
    ("go/pkg/mod", class(Safe, C::Cache, REDOWNLOAD)),
    ("Library/pnpm/store", class(Safe, C::Cache, REDOWNLOAD)),
    (
        ".m2/repository",
        class(
            CheckFirst,
            C::Dependencies,
            "Maven packages. Ones you built and installed yourself can't be downloaded again.",
        ),
    ),
    (
        "Library/Developer",
        class(CheckFirst, C::DeveloperTools, "Files from Xcode and other developer tools."),
    ),
    (
        "Library/Developer/Xcode/DerivedData",
        class(Safe, C::BuildOutput, "Xcode build output. The next build creates it again."),
    ),
    (
        "Library/Developer/Xcode/iOS DeviceSupport",
        class(Safe, C::DeveloperTools, "Debug symbols. Xcode copies them again when you connect the device."),
    ),
    (
        "Library/Developer/Xcode/Archives",
        class(CheckFirst, C::DeveloperTools, "Archived app builds. You may need them to read crash reports."),
    ),
    ("Library/Developer/CoreSimulator/Caches", class(Safe, C::Cache, APP_CACHE)),
    (
        "Library/Developer/CoreSimulator/Devices",
        class(CheckFirst, C::DeveloperTools, "Simulators, with the apps and data installed in them."),
    ),
    ("Library/Android/sdk", class(CheckFirst, C::DeveloperTools, "Android SDK and emulator images.")),
    ("Library/Application Support", class(CheckFirst, C::AppData, "Data that apps store for you.")),
    (
        "Library/Application Support/MobileSync/Backup",
        class(CheckFirst, C::Backups, "iPhone and iPad backups."),
    ),
    (
        "Library/Application Support/Claude/vm_bundles",
        class(
            CheckFirst,
            C::AppData,
            "The virtual machine Claude runs tasks in. Its disk can hold files from your sessions.",
        ),
    ),
    ("Library/Application Support/Postgres", class(CheckFirst, C::AppData, "Your databases.")),
    (
        "Library/Application Support/Steam/steamapps",
        class(CheckFirst, C::Apps, "Installed games. Some keep saved games or mods in here."),
    ),
    (
        "Library/Application Support/Steam/steamapps/shadercache",
        class(Safe, C::Cache, "Prepared graphics code. Steam and the games create it again."),
    ),
    (
        "Library/Application Support/Steam/userdata",
        class(CheckFirst, C::AppData, "Saved games, screenshots and settings."),
    ),
    ("Library/Application Support/Steam/logs", class(Safe, C::Logs, "Logs written by Steam.")),
    (".rustup", class(CheckFirst, C::DeveloperTools, "Installed Rust toolchains.")),
    (".nvm", class(CheckFirst, C::DeveloperTools, "Installed Node.js versions.")),
    (".Trash", class(CheckFirst, C::Trash, "Items you already moved to the Trash.")),
    ("Applications", class(CheckFirst, C::Apps, "Installed apps.")),
    ("Desktop", class(CheckFirst, C::Documents, "Your own files.")),
    ("Documents", class(CheckFirst, C::Documents, "Your own files.")),
    ("Downloads", class(CheckFirst, C::Documents, "Files you downloaded.")),
    ("Movies", class(CheckFirst, C::Media, "Your own files.")),
    ("Music", class(CheckFirst, C::Media, "Your own files.")),
    ("Pictures", class(CheckFirst, C::Media, "Your own files.")),
];

const ABSOLUTE_RULES: &[(&str, Class)] = &[
    ("/Library/Caches", class(Safe, C::Cache, APP_CACHE)),
    ("/Library/Logs", class(Safe, C::Logs, "Logs written by apps. New ones are created as needed.")),
    ("/Applications", class(CheckFirst, C::Apps, "Installed apps.")),
    ("/opt/homebrew", class(CheckFirst, C::DeveloperTools, "Homebrew and the tools it installed.")),
    ("/usr/local", class(CheckFirst, C::DeveloperTools, "Command-line tools installed on this Mac.")),
    ("/private/var", class(CheckFirst, C::System, "Files macOS and running apps are using.")),
];

/// Folder names that are rebuildable only next to the file that rebuilds them.
const PROJECT_RULES: &[(&str, &[&str], Class)] = &[
    ("node_modules", &["package.json"], class(Safe, C::Dependencies, "Installed again from package.json.")),
    (
        "target",
        &["Cargo.toml"],
        class(Safe, C::BuildOutput, "Rust build output. The next build creates it again."),
    ),
    (
        ".next",
        &["package.json"],
        class(Safe, C::BuildOutput, "Next.js build output. The next build creates it again."),
    ),
    (
        ".nuxt",
        &["package.json"],
        class(Safe, C::BuildOutput, "Nuxt build output. The next build creates it again."),
    ),
    (".turbo", &["package.json"], class(Safe, C::Cache, "Turborepo cache. The next build creates it again.")),
    (
        ".build",
        &["Package.swift"],
        class(Safe, C::BuildOutput, "Swift build output. The next build creates it again."),
    ),
    ("Pods", &["Podfile"], class(Safe, C::Dependencies, "Installed again from the Podfile.")),
    (
        ".gradle",
        &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"],
        class(Safe, C::Cache, "Gradle's project cache. The next build creates it again."),
    ),
];

/// Files that show a folder is a Chromium profile. Browsers and Electron apps,
/// such as Claude, Notion and VS Code, all have these.
const CHROMIUM: &[&str] = &["Local Storage", "Local State", "Preferences", "Network Persistent State"];
const WEB_CACHE: Class =
    class(Safe, C::Cache, "Web content the app saved to load faster. It downloads it again.");
const GPU_CACHE: Class = class(Safe, C::Cache, "Prepared graphics code. The app creates it again.");
const CODE_CACHE: Class = class(Safe, C::Cache, "Prepared program code. The app creates it again.");
const UPDATES: Class =
    class(Safe, C::Cache, "Downloaded updates that are already installed or can be downloaded again.");

/// Caches that apps keep among their data in Application Support. Like project
/// folders, they count only next to files that prove what they are.
const APP_DATA_RULES: &[(&str, &[&str], Class)] = &[
    ("Cache", CHROMIUM, WEB_CACHE),
    ("Cache.noindex", CHROMIUM, WEB_CACHE),
    ("Code Cache", CHROMIUM, CODE_CACHE),
    ("GPUCache", CHROMIUM, GPU_CACHE),
    ("GPUPersistentCache", CHROMIUM, GPU_CACHE),
    ("DawnCache", CHROMIUM, GPU_CACHE),
    ("DawnGraphiteCache", CHROMIUM, GPU_CACHE),
    ("DawnWebGPUCache", CHROMIUM, GPU_CACHE),
    ("GraphiteDawnCache", CHROMIUM, GPU_CACHE),
    ("GrShaderCache", CHROMIUM, GPU_CACHE),
    ("ShaderCache", CHROMIUM, GPU_CACHE),
    // Offline copies can hold changes that were not sent yet.
    ("Service Worker", CHROMIUM, class(CheckFirst, C::AppData, "Pages and files saved for working offline.")),
    // VS Code and editors built on it, such as Cursor. "User" holds the settings.
    ("CachedData", &["User"], CODE_CACHE),
    (
        "CachedExtensionVSIXs",
        &["User"],
        class(Safe, C::Cache, "Installers of extensions. The installed extensions are stored elsewhere."),
    ),
    ("logs", &["User"], class(Safe, C::Logs, "Logs written by the editor.")),
    // The updater that Google apps, Dropbox and others share.
    ("crx_cache", &["updater.log"], UPDATES),
];

/// For a folder with a valid CACHEDIR.TAG file, see https://bford.info/cachedir/
const TAGGED: Class =
    class(Safe, C::Cache, "The program that made this folder marked it as a cache it can create again.");

const APP_BUNDLE: Class =
    class(CheckFirst, C::Apps, "An installed app. Parts of it can't be removed on their own.");

const PROTECTED_ROOTS: &[&str] = &["/system", "/bin", "/sbin", "/usr", "/private/var/db"];

const PROTECTED_IN_HOME: &[(&str, Class)] = &[
    ("library/keychains", class(DontTouch, C::Private, "Your passwords and keys.")),
    (".ssh", class(DontTouch, C::Private, "Your SSH keys.")),
    (".gnupg", class(DontTouch, C::Private, "Your encryption keys.")),
    ("library/mail", class(DontTouch, C::Private, "Your email.")),
    ("library/messages", class(DontTouch, C::Private, "Your messages.")),
    (
        "library/mobile documents",
        class(DontTouch, C::Private, "Your iCloud Drive files. Removing them here removes them everywhere."),
    ),
    (
        "library/cloudstorage",
        class(
            DontTouch,
            C::Private,
            "Files synced with a cloud drive. Removing them here removes them everywhere.",
        ),
    ),
    ("library/containers", class(DontTouch, C::AppData, "Private data of sandboxed apps, managed by macOS.")),
    (
        "library/group containers",
        class(DontTouch, C::AppData, "Private data shared between apps, managed by macOS."),
    ),
];

const SYSTEM: Class = class(DontTouch, C::System, "Part of macOS.");
const PHOTOS: Class = class(DontTouch, C::Media, "A photo library. Manage it in the Photos app.");
const TIME_MACHINE: Class =
    class(DontTouch, C::Backups, "Time Machine backups. Manage them in System Settings.");

#[derive(Debug, Clone)]
pub struct Rules {
    home: String,
}

impl Rules {
    /// `home` must have its symlinks resolved. Rules for home folders also apply
    /// to every folder in `/Users`.
    pub fn new(home: &Path) -> Self {
        Rules { home: normalize(home) }
    }

    /// Classifies the folder where a scan starts. `path` must have its symlinks
    /// and `..` parts resolved.
    pub fn classify_start(&self, path: &Path) -> Class {
        let mut current = UNMATCHED;
        let mut so_far = PathBuf::new();
        for part in Path::new(&normalize(path)).components() {
            let parent = so_far.clone();
            so_far.push(part);
            current = self.classify(&so_far, true, current, &|name| parent.join(name).exists());
        }
        current
    }

    /// Classifies one item, given the class of the folder it is in.
    /// `has_sibling` tells whether that folder holds an item with a given name.
    pub fn classify(
        &self,
        path: &Path,
        is_dir: bool,
        parent: Class,
        has_sibling: &dyn Fn(&str) -> bool,
    ) -> Class {
        let path = normalize(path);
        if let Some(class) = self.protected(&path) {
            return class;
        }
        if is_dir {
            if path == self.home {
                return UNMATCHED;
            }
            if let Some(class) = self.location_rule(&path) {
                return class;
            }
            if parent.label != Safe {
                let name = path.rsplit('/').next().unwrap_or("");
                if name.ends_with(".app") {
                    return APP_BUNDLE;
                }
                let rules = if self.in_project_area(&path) {
                    PROJECT_RULES
                } else if self.in_app_data(&path) {
                    APP_DATA_RULES
                } else {
                    &[]
                };
                let rule = rules.iter().find(|(folder, evidence, _)| {
                    *folder == name && evidence.iter().any(|file| has_sibling(file))
                });
                if let Some((_, _, class)) = rule {
                    return *class;
                }
            }
        }
        if parent.matched { parent } else { UNMATCHED }
    }

    /// The "never touch" list. macOS disks usually ignore case, so this does too.
    fn protected(&self, path: &str) -> Option<Class> {
        let path = path.to_lowercase();
        if PROTECTED_ROOTS.iter().any(|root| is_in(&path, root)) && !is_in(&path, "/usr/local") {
            return Some(SYSTEM);
        }
        if let Some(tail) = home_tail(&path, &self.home.to_lowercase(), "/users/")
            && let Some((_, class)) = PROTECTED_IN_HOME.iter().find(|(base, _)| is_in(tail, base))
        {
            return Some(*class);
        }
        for part in path.split('/') {
            if [".photoslibrary", ".photolibrary", ".migratedphotolibrary", ".aplibrary"]
                .iter()
                .any(|ext| part.ends_with(ext))
            {
                return Some(PHOTOS);
            }
            if part == "backups.backupdb" || part == ".timemachine" || part.ends_with(".backupbundle") {
                return Some(TIME_MACHINE);
            }
        }
        None
    }

    fn location_rule(&self, path: &str) -> Option<Class> {
        let table = match home_tail(path, &self.home, "/Users/") {
            Some(tail) => HOME_RULES.iter().find(|(p, _)| *p == tail),
            None => ABSOLUTE_RULES.iter().find(|(p, _)| *p == path),
        };
        table.map(|(_, class)| *class)
    }

    /// The class of a folder that is marked as a cache by a CACHEDIR.TAG file.
    /// The mark counts only where no specific rule applies.
    pub fn tagged(&self, class: Class) -> Class {
        let general = matches!(class.category, C::Other | C::AppData | C::Documents);
        if class.label == CheckFirst && general { TAGGED } else { class }
    }

    fn in_app_data(&self, path: &str) -> bool {
        home_tail(path, &self.home, "/Users/").is_some_and(|tail| {
            is_in(tail, "Library/Application Support") && !tail.split('/').any(|part| part.ends_with(".app"))
        })
    }

    /// Project rules match by name, so they apply only where people keep
    /// projects. A `node_modules` inside an app or an editor extension is part
    /// of that program, and nobody can rebuild it from there.
    fn in_project_area(&self, path: &str) -> bool {
        let Some(tail) = home_tail(path, &self.home, "/Users/") else { return false };
        let Some((parents, _)) = tail.rsplit_once('/') else { return false };
        !is_in(parents, "Library")
            && !is_in(parents, "Applications")
            && !parents.split('/').any(|part| part.starts_with('.') || part.ends_with(".app"))
    }
}

/// `/System/Volumes/Data/Users/me` and `/Users/me` are the same folder on macOS.
fn normalize(path: &Path) -> String {
    let text = path.to_string_lossy();
    match text.strip_prefix("/System/Volumes/Data") {
        Some("") => "/".into(),
        Some(rest) if rest.starts_with('/') => rest.into(),
        _ => text.into_owned(),
    }
}

fn is_in(path: &str, base: &str) -> bool {
    path.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The part of `path` below a home folder, or `None` outside of one.
fn home_tail<'a>(path: &'a str, home: &str, users: &str) -> Option<&'a str> {
    if let Some(rest) = path.strip_prefix(home).and_then(|rest| rest.strip_prefix('/')) {
        return Some(rest);
    }
    path.strip_prefix(users)?.split_once('/').map(|(_, tail)| tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(path: &str, siblings: &[&str]) -> Label {
        let rules = Rules::new(Path::new("/Users/me"));
        let mut current = UNMATCHED;
        let mut so_far = PathBuf::new();
        for part in Path::new(&normalize(Path::new(path))).components() {
            so_far.push(part);
            current = rules.classify(&so_far, true, current, &|name| siblings.contains(&name));
        }
        current.label
    }

    #[test]
    fn unknown_paths_are_check_first() {
        for path in ["/", "/Users/me", "/Users/me/whatever", "/opt/thing", "/Library/Foo"] {
            assert_eq!(label(path, &[]), CheckFirst, "{path}");
        }
    }

    #[test]
    fn caches_and_logs_are_safe() {
        for path in [
            "/Users/me/Library/Caches",
            "/Users/me/Library/Caches/com.example/deep/down",
            "/Users/other/Library/Caches",
            "/Users/me/Library/Logs",
            "/Users/me/.npm/_cacache",
            "/Users/me/Library/Developer/Xcode/DerivedData/App-abc",
            "/Library/Caches",
        ] {
            assert_eq!(label(path, &[]), Safe, "{path}");
        }
    }

    #[test]
    fn specific_rules_override_a_safe_parent() {
        assert_eq!(label("/Users/me/.cache/uv", &[]), Safe);
        assert_eq!(label("/Users/me/.cache/huggingface/hub", &[]), CheckFirst);
    }

    #[test]
    fn project_folders_need_evidence() {
        assert_eq!(label("/Users/me/code/app/node_modules", &["package.json"]), Safe);
        assert_eq!(label("/Users/me/code/app/node_modules", &[]), CheckFirst);
        assert_eq!(label("/Users/me/Documents/app/target", &["Cargo.toml"]), Safe);
        assert_eq!(label("/Users/me/photos/target", &["package.json"]), CheckFirst);
    }

    #[test]
    fn dependencies_of_installed_programs_are_not_safe() {
        for path in [
            "/Applications/Some.app/Contents/Resources/app/node_modules",
            "/Users/me/Downloads/Some.app/Contents/Resources/app/node_modules",
            "/Users/me/Applications/tool/node_modules",
            "/Users/me/.vscode/extensions/x/node_modules",
            "/Users/me/Library/Application Support/x/node_modules",
            "/opt/homebrew/lib/x/node_modules",
        ] {
            assert_eq!(label(path, &["package.json"]), CheckFirst, "{path}");
        }
    }

    #[test]
    fn caches_inside_app_data_need_evidence() {
        let app = "/Users/me/Library/Application Support";
        for (path, siblings, expected) in [
            ("Claude/Cache.noindex", "Local Storage", Safe),
            ("Notion/Partitions/notion/Cache/Cache_Data", "Preferences", Safe),
            ("Steam/config/htmlcache/Default/Code Cache", "Local Storage", Safe),
            ("Cursor/CachedData", "User", Safe),
            ("Code/CachedExtensionVSIXs", "User", Safe),
            ("Google/GoogleUpdater/crx_cache", "updater.log", Safe),
            ("Steam/steamapps/shadercache/1", "", Safe),
            // The same names without proof of what they are.
            ("SomeGame/Cache", "saves", CheckFirst),
            ("SomeApp/logs", "Local Storage", CheckFirst),
            ("Tool/CachedData", "Local Storage", CheckFirst),
            // Data next to those caches.
            ("Notion/Partitions/notion/IndexedDB", "Local Storage", CheckFirst),
            ("Notion/Partitions/notion/Service Worker/CacheStorage", "Local Storage", CheckFirst),
            ("Cursor/User/globalStorage", "User", CheckFirst),
            ("Claude/vm_bundles", "Local Storage", CheckFirst),
            ("Steam/steamapps/common", "", CheckFirst),
            ("Tool/My.app/Contents/Cache", "Preferences", CheckFirst),
        ] {
            assert_eq!(label(&format!("{app}/{path}"), &[siblings]), expected, "{path}");
        }
        // Sandboxed apps stay off limits, whatever is in there.
        let sandboxed = "/Users/me/Library/Containers/x/Data/Library/Application Support/y/GPUCache";
        assert_eq!(label(sandboxed, &["Local Storage"]), DontTouch);
        // The rules are for app data only.
        assert_eq!(label("/Users/me/code/x/Cache", &["Preferences"]), CheckFirst);
    }

    #[test]
    fn jetbrains_local_history_is_not_a_cache() {
        assert_eq!(label("/Users/me/Library/Caches/JetBrains/PhpStorm2026.2/LocalHistory", &[]), CheckFirst);
        assert_eq!(label("/Users/me/Library/Caches", &[]), Safe);
    }

    #[test]
    fn a_cache_mark_does_not_override_specific_rules() {
        let rules = Rules::new(Path::new("/Users/me"));
        assert_eq!(rules.tagged(UNMATCHED).label, Safe);
        assert_eq!(rules.tagged(class(CheckFirst, C::AiModels, "")).label, CheckFirst);
        assert_eq!(rules.tagged(SYSTEM).label, DontTouch);
    }

    #[test]
    fn the_whole_never_touch_list_is_protected() {
        for path in [
            "/System",
            "/System/Library/Caches",
            "/bin",
            "/sbin",
            "/usr",
            "/usr/lib",
            "/private/var/db",
            "/Users/me/Library/Keychains",
            "/Users/me/.ssh",
            "/Users/me/.gnupg/private",
            "/Users/me/Library/Mail",
            "/Users/me/Library/Messages",
            "/Users/me/Library/Mobile Documents/x",
            "/Users/me/Library/CloudStorage",
            "/Users/me/Library/Containers/com.docker.docker/Data",
            "/Users/me/Library/Group Containers",
            "/Users/other/.ssh",
            "/Users/me/Pictures/Photos Library.photoslibrary/originals",
            "/Volumes/TM/Backups.backupdb",
            "/Volumes/NAS/Mac.backupbundle",
            // Same folders under another spelling.
            "/Users/me/.SSH",
            "/users/ME/library/keychains",
            "/System/Volumes/Data/Users/me/.ssh",
        ] {
            assert_eq!(label(path, &["package.json"]), DontTouch, "{path}");
        }
    }

    #[test]
    fn protection_does_not_leak_to_neighbours() {
        for path in ["/usr/local/bin", "/usrdata", "/Users/me/.sshfoo", "/System/Volumes/Data/Users/me/code"]
        {
            assert_eq!(label(path, &[]), CheckFirst, "{path}");
        }
    }

    #[test]
    fn protection_wins_inside_a_safe_folder() {
        assert_eq!(label("/Users/me/Library/Caches/Old.photoslibrary", &[]), DontTouch);
    }
}
