//! Safety labels. A path is **Safe** only when a rule here says so, and the
//! "never touch" list wins over every other rule.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Ordered from least to most careful, so the label of a folder can be raised
/// to the most careful label found inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Label {
    Safe,
    CheckFirst,
    DontTouch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// What a kind of Safe item is, for somebody who decides whether to clean it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct About {
    pub title: &'static str,
    /// What stops working, or gets slower, once the item is gone.
    pub effect: &'static str,
    /// Whether cleaning it is worth it.
    pub advice: &'static str,
    /// How it comes back, in a few words.
    pub back: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub label: Label,
    pub category: Category,
    pub reason: &'static str,
    /// Empty unless the label is Safe.
    pub about: About,
    /// False for the fallback, which children do not inherit as a match.
    matched: bool,
}

const NOTHING: About = About { title: "", effect: "", advice: "", back: "" };

const UNMATCHED: Class = Class {
    label: Label::CheckFirst,
    category: Category::Other,
    reason: "No rule covers this, so look inside before you remove it.",
    about: NOTHING,
    matched: false,
};

/// A class that is not Safe.
const fn class(label: Label, category: Category, reason: &'static str) -> Class {
    Class { label, category, reason, about: NOTHING, matched: true }
}

const fn safe(category: Category, about: About, reason: &'static str) -> Class {
    Class { label: Label::Safe, category, reason, about, matched: true }
}

const APP_CACHES: About = About {
    title: "App caches",
    effect: "Apps can be slower the next time, while they create or download this again.",
    advice: "Helps for a while. They grow back as you use the apps.",
    back: "Apps make it again",
};
const LOGS: About = About {
    title: "Logs",
    effect: "Nothing stops working, but the old log entries are gone.",
    advice: "Worth it, unless you are looking into a problem.",
    back: "Only notes about errors",
};
const PACKAGES: About = About {
    title: "Downloaded packages",
    effect: "Your projects keep working. The next install or build needs the internet and takes longer.",
    advice: "Worth it when you need space now. If you build often, it comes right back.",
    back: "Downloaded when needed",
};
const GRADLE: About = About {
    title: "Gradle downloads",
    effect: "The next Android or Java build downloads its libraries again and takes much longer.",
    advice: "If you build often, it comes right back. Keep it for a very old project: some libraries it needs may no longer be online.",
    back: "The next build gets it",
};
const GRADLE_VERSIONS: About = About {
    title: "Copies of Gradle",
    effect: "A project that needs one of these versions downloads it again on its next build.",
    advice: "Worth it if you rarely build Android or Java projects. Otherwise they come right back.",
    back: "Downloaded when needed",
};
const UPDATES: About = About {
    title: "Downloaded updates",
    effect: "Nothing stops working. An update that is not installed yet is downloaded again.",
    advice: "Worth it. They come back only with the next update.",
    back: "Leftovers of updates",
};
const TEST_BROWSERS: About = About {
    title: "Browsers for automated tests",
    effect: "Browser tests and scripts won't run until you install these browsers again.",
    advice: "Worth it if you no longer run such tests.",
    back: "Can be downloaded again",
};
const DEPENDENCIES: About = About {
    title: "Packages of projects",
    effect: "A project won't run until you install its packages again.",
    advice: "Worth it for projects you no longer work on. An active one needs them right back.",
    back: "One command brings it back",
};
const BUILDS: About = About {
    title: "Build output",
    effect: "A project won't run until you build it again.",
    advice: "Worth it for projects you no longer work on. An active one creates it right back.",
    back: "The next build makes it",
};
const BUILD_CACHES: About = About {
    title: "Build caches",
    effect: "Nothing stops working, but the next build takes longer.",
    advice: "Worth it for projects you no longer work on. Active ones fill it again.",
    back: "The next build makes it",
};
const MARKED: About = About {
    title: "Folders marked as caches",
    effect: "The program that made it has to create it again, which can take a while.",
    advice: "Worth it if you no longer use that program or project.",
    back: "Its program makes it again",
};

use Category as C;
use Label::{CheckFirst, DontTouch, Safe};

const APP_CACHE: &str = "The app rebuilds its cache when it needs it.";
const REDOWNLOAD: &str = "Downloaded packages. The tool downloads them again when needed.";
const LOG_FILES: &str = "Logs written by apps. New ones are created as needed.";
const UNKNOWN_CACHES: &str = "Apps keep their caches here. HamsterDisk doesn't know this one, and some apps keep more than a cache here.";
const MODELS: &str = "Downloaded AI models. Large to download again, and some may no longer be available.";

/// Paths relative to a home folder. The most specific match on a path wins.
const HOME_RULES: &[(&str, Class)] = &[
    ("Library/Caches", class(CheckFirst, C::Cache, UNKNOWN_CACHES)),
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
    ("Library/Logs", safe(C::Logs, LOGS, LOG_FILES)),
    (".cache", class(CheckFirst, C::Cache, UNKNOWN_CACHES)),
    ("Library/Caches/llama.cpp", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/gpt4all", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/kagglehub", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/llama.cpp", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/modelscope", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/huggingface", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/lm-studio", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/torch", class(CheckFirst, C::AiModels, MODELS)),
    (".cache/whisper", class(CheckFirst, C::AiModels, MODELS)),
    (".ollama", class(CheckFirst, C::AiModels, MODELS)),
    (".lmstudio", class(CheckFirst, C::AiModels, MODELS)),
    (".npm/_cacache", safe(C::Cache, PACKAGES, REDOWNLOAD)),
    (".npm/_logs", safe(C::Logs, LOGS, "Logs written by npm.")),
    (
        ".gradle/caches",
        safe(C::Cache, GRADLE, "Libraries and build results that Gradle keeps for all projects."),
    ),
    (
        ".gradle/wrapper/dists",
        safe(C::Cache, GRADLE_VERSIONS, "Versions of the build tool that your projects asked for."),
    ),
    (".cargo/registry", safe(C::Cache, PACKAGES, REDOWNLOAD)),
    (".cargo/git", safe(C::Cache, PACKAGES, REDOWNLOAD)),
    ("go/pkg/mod", safe(C::Cache, PACKAGES, REDOWNLOAD)),
    ("Library/pnpm/store", safe(C::Cache, PACKAGES, REDOWNLOAD)),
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
        safe(C::BuildOutput, BUILD_CACHES, "Xcode build output. The next build creates it again."),
    ),
    (
        "Library/Developer/Xcode/iOS DeviceSupport",
        class(
            CheckFirst,
            C::DeveloperTools,
            "Debug symbols for reading crash reports. Xcode can copy them again only from a device with the same iOS version.",
        ),
    ),
    (
        "Library/Developer/Xcode/Archives",
        class(CheckFirst, C::DeveloperTools, "Archived app builds. You may need them to read crash reports."),
    ),
    ("Library/Developer/CoreSimulator/Caches", safe(C::Cache, APP_CACHES, APP_CACHE)),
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
        safe(C::Cache, APP_CACHES, "Prepared graphics code. Steam and the games create it again."),
    ),
    (
        "Library/Application Support/Steam/userdata",
        class(CheckFirst, C::AppData, "Saved games, screenshots and settings."),
    ),
    ("Library/Application Support/Steam/logs", safe(C::Logs, LOGS, "Logs written by Steam.")),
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
    ("/Library/Caches", class(CheckFirst, C::Cache, UNKNOWN_CACHES)),
    ("/Library/Logs", safe(C::Logs, LOGS, LOG_FILES)),
    ("/Applications", class(CheckFirst, C::Apps, "Installed apps.")),
    ("/opt/homebrew", class(CheckFirst, C::DeveloperTools, "Homebrew and the tools it installed.")),
    ("/usr/local", class(CheckFirst, C::DeveloperTools, "Command-line tools installed on this Mac.")),
    ("/private/var", class(CheckFirst, C::System, "Files macOS and running apps are using.")),
];

/// Names in `~/Library/Caches` and `~/.cache` whose makers are known to create them
/// again. Anything else there needs a look: apps do keep other things in there.
const KNOWN_CACHES: &[(&[&str], Class)] = &[
    (
        &[
            "CocoaPods",
            "Homebrew",
            "Yarn",
            "composer",
            "deno",
            "dotslash",
            "electron",
            "electron-builder",
            "node-gyp",
            "org.carthage.CarthageKit",
            "org.swift.swiftpm",
            "pip",
            "pnpm",
            "typescript",
            "uv",
            "yarn",
        ],
        safe(C::Cache, PACKAGES, REDOWNLOAD),
    ),
    (
        &["Mozilla.sccache", "ccache", "go-build", "sccache"],
        safe(C::Cache, BUILD_CACHES, "Results of earlier builds. The next build creates them again."),
    ),
    (
        &["Cypress", "ms-playwright", "puppeteer"],
        safe(
            C::Cache,
            TEST_BROWSERS,
            "Browsers downloaded for automated tests. The tool can download them again.",
        ),
    ),
    (
        &[
            "BraveSoftware/Brave-Browser",
            "Chromium",
            "Firefox",
            "Google/Chrome",
            "Microsoft Edge",
            "Vivaldi",
            "com.apple.Safari",
            "com.apple.dt.Xcode",
            "com.microsoft.VSCode",
        ],
        safe(C::Cache, APP_CACHES, APP_CACHE),
    ),
];

/// The two updaters that most apps outside the App Store use name their folders
/// like this: electron-updater and Squirrel.
const UPDATER_NAMES: &[&str] = &["-updater", ".ShipIt"];

fn known_cache(tail: &str) -> Option<Class> {
    let name = tail.strip_prefix("Library/Caches/").or_else(|| tail.strip_prefix(".cache/"))?;
    if !name.contains('/') && UPDATER_NAMES.iter().any(|end| name.ends_with(end)) {
        return Some(UPDATER);
    }
    KNOWN_CACHES.iter().find(|(names, _)| names.contains(&name)).map(|(_, class)| *class)
}

/// Folder names that are rebuildable only next to the file that rebuilds them.
const PROJECT_RULES: &[(&str, &[&str], Class)] = &[
    (
        "node_modules",
        &["package.json"],
        safe(C::Dependencies, DEPENDENCIES, "Installed again from package.json."),
    ),
    (
        "target",
        &["Cargo.toml"],
        safe(C::BuildOutput, BUILDS, "Rust build output. The next build creates it again."),
    ),
    (
        ".next",
        &["package.json"],
        safe(C::BuildOutput, BUILDS, "Next.js build output. The next build creates it again."),
    ),
    (
        ".nuxt",
        &["package.json"],
        safe(C::BuildOutput, BUILDS, "Nuxt build output. The next build creates it again."),
    ),
    (
        ".turbo",
        &["package.json"],
        safe(C::Cache, BUILD_CACHES, "Turborepo cache. The next build creates it again."),
    ),
    (
        ".build",
        &["Package.swift"],
        safe(C::BuildOutput, BUILDS, "Swift build output. The next build creates it again."),
    ),
    ("Pods", &["Podfile"], safe(C::Dependencies, DEPENDENCIES, "Installed again from the Podfile.")),
    (
        ".gradle",
        &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"],
        safe(C::Cache, BUILD_CACHES, "Gradle's project cache. The next build creates it again."),
    ),
];

/// Looks like one of the folders above, but nothing shows that somebody develops
/// the project. An installed program has the same files, and can't rebuild them.
const fn maybe_a_program(category: Category) -> Class {
    class(
        CheckFirst,
        category,
        "This may be part of an installed program, which stops working without it. Only projects in a Git repository are Safe.",
    )
}

/// Installers keep each version of a program in a folder like these.
const VERSION_FOLDERS: &[&str] = &["versions", "releases"];

/// Files that show a folder is a Chromium profile. Browsers and Electron apps,
/// such as Claude, Notion and VS Code, all have these.
const CHROMIUM: &[&str] = &["Local Storage", "Local State", "Preferences", "Network Persistent State"];
const WEB_CACHE: Class =
    safe(C::Cache, APP_CACHES, "Web content the app saved to load faster. It downloads it again.");
const GPU_CACHE: Class = safe(C::Cache, APP_CACHES, "Prepared graphics code. The app creates it again.");
const CODE_CACHE: Class = safe(C::Cache, APP_CACHES, "Prepared program code. The app creates it again.");
const UPDATER: Class =
    safe(C::Cache, UPDATES, "Downloaded updates that are already installed or can be downloaded again.");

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
        safe(
            C::Cache,
            APP_CACHES,
            "Installers of extensions. The installed extensions are stored elsewhere.",
        ),
    ),
    ("logs", &["User"], safe(C::Logs, LOGS, "Logs written by the editor.")),
    // The updater that Google apps, Dropbox and others share.
    ("crx_cache", &["updater.log"], UPDATER),
];

/// For a folder with a valid CACHEDIR.TAG file, see https://bford.info/cachedir/
const TAGGED: Class =
    safe(C::Cache, MARKED, "The program that made this folder marked it as a cache it can create again.");

const APP_BUNDLE: Class =
    class(CheckFirst, C::Apps, "An installed app. Parts of it can't be removed on their own.");

/// IntelliJ, Android Studio and others keep this among their caches.
const LOCAL_HISTORY: Class = class(
    CheckFirst,
    C::DeveloperTools,
    "Local History: the IDE's own record of your edits. It can't be created again.",
);

const BROWSER_PROFILE: Class =
    class(CheckFirst, C::AppData, "A browser profile. It can hold sign-ins, history and settings.");

const PYTHON: Class = class(
    CheckFirst,
    C::Dependencies,
    "A Python environment. Programs and projects that use it stop working without it.",
);

/// Folders that apps and macOS expect to find. Clean empties them, item by item.
const KEPT_IN_HOME: &[&str] = &["Library/Caches", "Library/Logs", ".cache"];
const KEPT: &[&str] = &["/Library/Caches", "/Library/Logs"];

/// Folders in the home folder that macOS asks the user about when an app without
/// Full Disk Access opens them.
const ASKED_ABOUT: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Library/Application Support/AddressBook",
    "Library/Calendars",
    "Library/CloudStorage",
    "Library/Containers",
    "Library/Group Containers",
    "Library/Mobile Documents",
    "Library/Reminders",
    "Music/Music",
];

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
    exists: fn(&Path) -> bool,
}

impl Rules {
    /// `home` must have its symlinks resolved. Rules for home folders also apply
    /// to every folder in `/Users`.
    pub fn new(home: &Path) -> Self {
        Rules { home: normalize(home), exists: |path| path.symlink_metadata().is_ok() }
    }

    /// Classifies an item by its whole path, reading what the folders above it
    /// hold. `path` must have its symlinks and `..` parts resolved. Folders marked
    /// as caches count only if `use_tags` is set.
    ///
    /// The contents of `path` itself are not looked at, see `by_contents`.
    pub fn classify_path(&self, path: &Path, is_dir: bool, use_tags: bool) -> Class {
        let path = PathBuf::from(normalize(path));
        let mut current = UNMATCHED;
        let mut so_far = PathBuf::new();
        for part in path.components() {
            let parent = so_far.clone();
            so_far.push(part);
            let has_sibling = |name: &str| parent.join(name).symlink_metadata().is_ok();
            current = self.classify(&so_far, is_dir || so_far != path, current, &has_sibling);
            if so_far != path {
                let holds = |name: &str| so_far.join(name).symlink_metadata().is_ok();
                current = self.by_contents(&so_far, current, &holds, &|| use_tags && has_cache_tag(&so_far));
            }
        }
        current
    }

    /// Corrects the class of a folder by what is in it. `holds` tells whether it
    /// holds an item with a given name, `is_tagged` whether it has a valid
    /// CACHEDIR.TAG file.
    pub fn by_contents(
        &self,
        path: &Path,
        class: Class,
        holds: &dyn Fn(&str) -> bool,
        is_tagged: &dyn Fn() -> bool,
    ) -> Class {
        if class.label == Safe {
            let profile =
                holds("Preferences") && (holds("Cookies") || holds("Login Data") || holds("History"));
            return if profile || holds("Local State") {
                BROWSER_PROFILE
            } else if holds("pyvenv.cfg") {
                PYTHON
            } else {
                class
            };
        }
        // Python environments carry the mark too, but nothing recreates those by
        // itself. A repository is somebody's work, whatever it is marked as.
        let maybe = holds("CACHEDIR.TAG") && !holds("pyvenv.cfg") && !holds(".git");
        if maybe && self.may_be_tagged(path) && is_tagged() { self.tagged(class) } else { class }
    }

    /// A mark can't turn a whole home folder, or a well-known folder such as
    /// Documents, into a cache.
    fn may_be_tagged(&self, path: &Path) -> bool {
        let path = normalize(path);
        let is_home = path.strip_prefix("/Users/").is_some_and(|rest| !rest.contains('/'));
        !is_home && !is_in(&self.home, path.trim_end_matches('/')) && self.location_rule(&path).is_none()
    }

    /// True for anything on the "never touch" list. `path` must have its symlinks
    /// and `..` parts resolved.
    pub fn is_protected(&self, path: &Path) -> bool {
        self.protected(&normalize(path)).is_some()
    }

    /// True if opening this folder makes macOS ask the user for permission.
    pub(crate) fn makes_macos_ask(&self, path: &Path) -> bool {
        self.inside_home(path).is_some_and(|inside| ASKED_ABOUT.contains(&&*inside))
            || self.protected_by_name(&normalize(path).to_lowercase()).is_some_and(|class| class == PHOTOS)
    }

    /// The part of `path` below this user's own home folder. Empty for the home
    /// folder itself.
    pub fn inside_home(&self, path: &Path) -> Option<String> {
        let path = normalize(path);
        if path == self.home {
            Some(String::new())
        } else {
            Some(path.strip_prefix(&self.home)?.strip_prefix('/')?.to_owned())
        }
    }

    /// True for a folder inside a project that its tools create, such as `target`.
    pub fn is_project_part(&self, name: &str) -> bool {
        PROJECT_RULES.iter().any(|(folder, _, _)| *folder == name)
    }

    /// True for a folder that must stay, although what is in it can go.
    pub fn keeps_folder(&self, path: &Path) -> bool {
        let path = normalize(path);
        match home_tail(&path, &self.home, "/Users/") {
            Some(tail) => KEPT_IN_HOME.contains(&tail),
            None => KEPT.contains(&&*path),
        }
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
            let name = path.rsplit('/').next().unwrap_or("");
            if name == "LocalHistory" && parent.label == Safe {
                return LOCAL_HISTORY;
            }
            if parent.label != Safe {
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
                    let is_project = !self.in_project_area(&path) || self.is_developed(&path);
                    return if is_project { *class } else { maybe_a_program(class.category) };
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
        self.protected_by_name(&path)
    }

    /// The private folder of one app, right in this user's Containers folder. It is
    /// on the "never touch" list, and only uninstalling its app may move it.
    pub fn is_container(&self, path: &Path) -> bool {
        self.inside_home(path).is_some_and(|inside| {
            let inside = inside.to_lowercase();
            inside
                .strip_prefix("library/containers/")
                .is_some_and(|name| !name.is_empty() && !name.contains('/'))
        })
    }

    /// True for photo libraries and backups, which are off limits wherever they are.
    pub(crate) fn is_protected_by_name(&self, path: &Path) -> bool {
        self.protected_by_name(&normalize(path).to_lowercase()).is_some()
    }

    fn protected_by_name(&self, path: &str) -> Option<Class> {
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
            Some(tail) => match HOME_RULES.iter().find(|(p, _)| *p == tail) {
                None => return known_cache(tail),
                found => found,
            },
            None => ABSOLUTE_RULES.iter().find(|(p, _)| *p == path),
        };
        table.map(|(_, class)| *class)
    }

    /// The class of a folder that is marked as a cache by a CACHEDIR.TAG file.
    /// The mark counts only where no specific rule applies.
    fn tagged(&self, class: Class) -> Class {
        let general = matches!(class.category, C::Other | C::AppData | C::Documents | C::Cache);
        if class.label == CheckFirst && general { TAGGED } else { class }
    }

    fn in_app_data(&self, path: &str) -> bool {
        home_tail(path, &self.home, "/Users/").is_some_and(|tail| {
            is_in(tail, "Library/Application Support") && !tail.split('/').any(|part| part.ends_with(".app"))
        })
    }

    /// True if a folder made by project tools belongs to a project that somebody
    /// develops: one in a Git repository. A repository of the whole home folder,
    /// as some people keep for their settings, says nothing.
    fn is_developed(&self, path: &str) -> bool {
        let Some(tail) = home_tail(path, &self.home, "/Users/") else { return false };
        let mut parents: Vec<&str> = tail.split('/').collect();
        parents.pop();
        !parents.iter().any(|part| VERSION_FOLDERS.contains(part)) && self.repository(path).is_some()
    }

    fn repository(&self, path: &str) -> Option<PathBuf> {
        let parents = home_tail(path, &self.home, "/Users/")?.split('/').count() - 1;
        let mut folders = Path::new(path).ancestors().skip(1).take(parents);
        folders.find(|folder| (self.exists)(&folder.join(".git"))).map(Path::to_path_buf)
    }

    /// The Git repository of the project that `path` was made for by project
    /// tools, or `None` for anything else.
    pub fn project_of(&self, path: &Path) -> Option<PathBuf> {
        let made_by_tools = self.is_project_part(path.file_name()?.to_str()?);
        let path = normalize(path);
        if made_by_tools && self.in_project_area(&path) { self.repository(&path) } else { None }
    }

    /// Project rules match by name, so they apply only where people keep
    /// projects. A `node_modules` inside an app or an editor extension is part
    /// of that program, and nobody can rebuild it from there.
    fn in_project_area(&self, path: &str) -> bool {
        let Some(tail) = home_tail(path, &self.home, "/Users/") else { return false };
        let Some((parents, _)) = tail.rsplit_once('/') else { return false };
        !is_in(parents, "Library")
            && !is_in(parents, "Applications")
            && !parents
                .split('/')
                .any(|part| part.starts_with('.') || part.ends_with(".app") || part == "node_modules")
    }
}

pub(crate) fn has_cache_tag(folder: &Path) -> bool {
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let path = folder.join("CACHEDIR.TAG");
    // Never open a symlink, or something that could block, such as a pipe.
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut start = [0; SIGNATURE.len()];
    File::open(path).and_then(|mut file| file.read_exact(&mut start)).is_ok() && start == SIGNATURE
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

    /// `code` and `Documents/app` are Git repositories. So is the home folder.
    fn rules() -> Rules {
        let exists = |path: &Path| {
            let repositories = ["/Users/me/.git", "/Users/me/code/.git", "/Users/me/Documents/app/.git"];
            repositories.iter().any(|git| path == Path::new(git))
        };
        Rules { exists, ..Rules::new(Path::new("/Users/me")) }
    }

    fn label(path: &str, siblings: &[&str]) -> Label {
        let rules = rules();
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
            "/Users/me/Library/Caches/Homebrew/deep/down",
            "/Users/other/Library/Caches/pip",
            "/Users/me/Library/Logs",
            "/Users/me/.npm/_cacache",
            "/Users/me/Library/Developer/Xcode/DerivedData/App-abc",
            "/Users/me/.gradle/wrapper/dists",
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
    fn project_folders_need_a_repository() {
        let safe = |path: &str| label(&format!("/Users/me/{path}"), &["package.json", "Cargo.toml"]) == Safe;
        assert!(safe("code/node_modules"));
        assert!(safe("code/deep/down/web/node_modules"));
        // A program installed with Ghost-CLI, and a folder that could be either.
        assert!(!safe("site/versions/5.32.0/node_modules"));
        assert!(!safe("site/content/themes/one/node_modules"));
        for name in ["node_modules", "target", ".next", "Pods"] {
            assert!(!safe(&format!("Downloads/thing/{name}")), "{name}");
        }
        // Versions of a program that was put inside a repository.
        assert!(!safe("code/site/versions/5.32.0/node_modules"));
        assert!(!safe("code/app/releases/20260101/node_modules"));
        // Neither the outer nor any inner folder of an installed program.
        assert!(!safe("site/versions/5.32.0/node_modules/x/node_modules"));
    }

    #[test]
    fn other_dependency_folders_are_not_safe() {
        for name in ["vendor", ".venv", "venv", "env"] {
            let siblings = ["package.json", "composer.json", "go.mod", "requirements.txt", "pyproject.toml"];
            assert_eq!(label(&format!("/Users/me/code/{name}"), &siblings), CheckFirst, "{name}");
        }
        // A Python environment, even among caches.
        let cache = safe(C::Cache, APP_CACHES, "");
        let holds = |name: &str| name == "pyvenv.cfg";
        let inside = rules().by_contents(Path::new("/Users/me/.cache/x"), cache, &holds, &|| false);
        assert_eq!(inside.label, CheckFirst);
    }

    #[test]
    fn every_safe_rule_says_what_happens_without_it() {
        let named = HOME_RULES.iter().chain(ABSOLUTE_RULES).map(|(_, class)| class);
        let found = PROJECT_RULES.iter().chain(APP_DATA_RULES).map(|(_, _, class)| class);
        for class in named
            .chain(found)
            .chain([&TAGGED, &UPDATER])
            .chain(KNOWN_CACHES.iter().map(|(_, class)| class))
            .filter(|class| class.label == Safe)
        {
            let About { title, effect, advice, back } = class.about;
            let is_complete = [title, effect, advice, back].iter().all(|text| !text.is_empty());
            assert!(is_complete, "{}", class.reason);
        }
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
    }

    #[test]
    fn only_known_caches_are_safe() {
        for name in ["Library/Caches/some-updater", "Library/Caches/notion.id.ShipIt", ".cache/go-build"] {
            assert_eq!(label(&format!("/Users/me/{name}"), &[]), Safe, "{name}");
        }
        for name in [
            "Library/Caches",
            ".cache",
            "Library/Caches/com.example.notes",
            "Library/Caches/Google",
            "Library/Caches/pypoetry/virtualenvs",
            // The same names somewhere deeper prove nothing.
            "Library/Caches/com.example.notes/Homebrew",
            "Library/Caches/com.example.notes/x-updater",
        ] {
            assert_eq!(label(&format!("/Users/me/{name}"), &[]), CheckFirst, "{name}");
        }
        // Unless the program itself marks the folder as a cache.
        let unknown = class(CheckFirst, C::Cache, "");
        let inside = rules().by_contents(
            Path::new("/Users/me/.cache/ruff"),
            unknown,
            &|name| name == "CACHEDIR.TAG",
            &|| true,
        );
        assert_eq!(inside.label, Safe);
    }

    #[test]
    fn items_made_for_a_project_know_it() {
        let project = |path: &str| rules().project_of(Path::new(path));
        assert_eq!(project("/Users/me/code/web/node_modules"), Some("/Users/me/code".into()));
        assert_eq!(project("/Users/me/code/web"), None);
        assert_eq!(project("/Users/me/other/node_modules"), None);
        assert_eq!(project("/Users/me/Library/Caches/pip"), None);
    }

    #[test]
    fn real_data_among_caches_is_not_safe() {
        let caches = "/Users/me/Library/Caches";
        assert_eq!(label(&format!("{caches}/Google/AndroidStudio2026.1/LocalHistory/x"), &[]), CheckFirst);
        assert_eq!(label(&format!("{caches}/Google/AndroidStudio2026.1/index"), &[]), CheckFirst);
        assert_eq!(label(&format!("{caches}/llama.cpp"), &[]), CheckFirst);

        let rules = Rules::new(Path::new("/Users/me"));
        let profile = |names: &[&str]| {
            let holds = |name: &str| names.contains(&name);
            let cache = safe(C::Cache, APP_CACHES, "");
            rules.by_contents(Path::new("/Users/me/Library/Caches/x"), cache, &holds, &|| false).label
        };
        assert_eq!(profile(&["Preferences", "Cookies"]), CheckFirst);
        assert_eq!(profile(&["Local State", "Default"]), CheckFirst);
        assert_eq!(profile(&["Cache", "Code Cache"]), Safe);
    }

    #[test]
    fn a_cache_mark_does_not_cover_homes_or_repositories() {
        let rules = Rules::new(Path::new("/Users/me"));
        let marked = |path: &str, names: &[&str]| {
            let holds = |name: &str| name == "CACHEDIR.TAG" || names.contains(&name);
            rules.by_contents(Path::new(path), UNMATCHED, &holds, &|| true).label
        };
        assert_eq!(marked("/Users/me/work/out", &[]), Safe);
        assert_eq!(marked("/Users/me/work/out", &[".git"]), CheckFirst);
        assert_eq!(marked("/Users/me/work/out", &["pyvenv.cfg"]), CheckFirst);
        for path in ["/", "/Users", "/Users/me", "/Users/other", "/Users/me/Documents"] {
            assert_eq!(marked(path, &[]), CheckFirst, "{path}");
        }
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
