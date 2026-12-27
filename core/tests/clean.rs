//! Cleaning temporary folders into a temporary Trash. Never the real ones.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use hamsterdisk_core::CancelToken;
use hamsterdisk_core::clean::{
    CleanError, LeftOutReason, Plan, Report, Trash, clean, history, plan, put_back,
};
use tempfile::TempDir;

/// Stands in for the macOS Trash.
struct TestTrash {
    folder: PathBuf,
    count: AtomicU32,
}

impl Trash for TestTrash {
    fn trash(&self, path: &Path) -> io::Result<PathBuf> {
        if path.ends_with("refused") {
            return Err(io::Error::other("the Trash refused it"));
        }
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        let name = path.file_name().unwrap().to_string_lossy();
        let target = self.folder.join(format!("{name} {number}"));
        fs::rename(path, &target)?;
        Ok(target)
    }
}

struct Home {
    _temp: TempDir,
    base: PathBuf,
    path: PathBuf,
    trash: TestTrash,
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let folder = base.join("trash");
        let path = base.join("home");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&path).unwrap();
        Home { _temp: temp, base, path, trash: TestTrash { folder, count: AtomicU32::new(0) } }
    }

    fn file(&self, path: &str) -> PathBuf {
        let path = self.path.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![7; 20_000]).unwrap();
        path
    }

    fn try_plan(&self, target: impl AsRef<Path>) -> Result<Plan, CleanError> {
        plan(&[self.path.join(target)], &self.path, &CancelToken::default())
    }

    fn plan(&self, target: &str) -> Plan {
        self.try_plan(target).unwrap()
    }

    fn clean(&self, plan: &Plan) -> Report {
        clean(&plan.items, &self.path, &self.trash, &mut |_| {}).unwrap()
    }

    /// The planned paths, relative to the home folder.
    fn paths(&self, plan: &Plan) -> Vec<String> {
        let mut paths: Vec<_> = plan
            .items
            .iter()
            .map(|item| item.path.strip_prefix(&self.path).unwrap().to_string_lossy().into_owned())
            .collect();
        paths.sort();
        paths
    }

    fn trashed(&self) -> usize {
        fs::read_dir(&self.trash.folder).unwrap().count()
    }
}

#[test]
fn a_plan_lists_only_safe_items_and_changes_nothing() {
    let home = Home::new();
    home.file("Library/Caches/Homebrew/blob");
    home.file("Library/Caches/loose");
    home.file("Library/Caches/com.example.notes/data");
    home.file("Library/Logs/loose");
    home.file("Library/Caches/JetBrains/Idea/LocalHistory/data");
    home.file("Library/Caches/Google/AndroidStudio2026.1/LocalHistory/data");
    home.file("Library/Caches/Google/AndroidStudio2026.1/index/data");
    home.file("Library/Keychains/login");
    home.file("Documents/letter");
    home.file("code/.git/HEAD");
    home.file("code/web/package.json");
    home.file("code/web/node_modules/x/index.js");
    home.file("code/old/node_modules/x/index.js");
    let plan = home.plan("");
    assert_eq!(
        home.paths(&plan),
        ["Library/Caches/Homebrew", "Library/Logs/loose", "code/web/node_modules",]
    );
    assert!(plan.items.iter().all(|item| item.allocated >= 20_000));
    assert_eq!(plan.allocated(), plan.items.iter().map(|item| item.allocated).sum::<u64>());
    assert_eq!(home.trashed(), 0);
}

#[test]
fn cleaning_moves_items_to_the_trash_whole_and_keeps_the_rest() {
    let home = Home::new();
    home.file("Library/Logs/app/deep/blob");
    let kept = home.file("Library/Logs/JetBrains/Idea/LocalHistory/data");
    let report = home.clean(&home.plan("Library/Logs"));
    assert_eq!((report.moved.len(), report.kept.len()), (1, 0));
    assert!(report.allocated() >= 20_000);
    // The folder itself stays, because apps expect it.
    assert!(home.path.join("Library/Logs").is_dir());
    assert!(!home.path.join("Library/Logs/app").exists());
    assert!(kept.exists());
    assert_eq!(fs::read(report.moved[0].trashed_to.join("deep/blob")).unwrap().len(), 20_000);
}

#[test]
fn one_folder_or_file_can_be_the_target() {
    let home = Home::new();
    home.file("code/.git/HEAD");
    home.file("code/web/package.json");
    home.file("code/web/node_modules/x/index.js");
    home.file("Library/Logs/app/blob");
    assert_eq!(home.paths(&home.plan("code/web/node_modules")), ["code/web/node_modules"]);
    assert_eq!(home.paths(&home.plan("Library/Logs/app/blob")), ["Library/Logs/app/blob"]);
    assert!(home.plan("code/web/package.json").items.is_empty());
    // Overlapping targets give each item once.
    let targets = ["code", "code/web/node_modules", "code"].map(|target| home.path.join(target));
    assert_eq!(plan(&targets, &home.path, &CancelToken::default()).unwrap().items.len(), 1);
}

#[test]
fn a_marked_cache_is_safe_as_a_target_too() {
    let home = Home::new();
    home.file("work/out/blob");
    fs::write(home.path.join("work/out/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55")
        .unwrap();
    assert_eq!(home.paths(&home.plan("work/out")), ["work/out"]);
    let plan = home.plan("work");
    assert_eq!(home.paths(&plan), ["work/out"]);
    assert_eq!(home.clean(&plan).moved.len(), 1);
}

#[test]
fn never_touch_folders_are_refused_through_links_and_dots_too() {
    let home = Home::new();
    home.file(".ssh/id");
    home.file("code/x");
    symlink(home.path.join(".ssh"), home.path.join("code/innocent")).unwrap();
    for target in [".ssh", "code/innocent", "code/../.ssh", ".ssh/id"] {
        assert!(matches!(home.try_plan(target), Err(CleanError::Protected(..))), "{target}");
    }
    assert!(matches!(home.try_plan("/System/Library"), Err(CleanError::Protected(..))));
    assert!(matches!(home.try_plan("nope"), Err(CleanError::Unreadable(..))));
}

#[test]
fn links_among_caches_are_left_alone() {
    let home = Home::new();
    let letter = home.file("Documents/letter");
    fs::create_dir_all(home.path.join("Library/Logs")).unwrap();
    symlink(home.path.join("Documents"), home.path.join("Library/Logs/link")).unwrap();
    symlink("/Volumes/No Such Drive 4711/x", home.path.join("Library/Logs/moved")).unwrap();
    assert!(home.plan("Library/Logs").items.is_empty());
    assert!(letter.exists());
}

#[test]
fn unread_folders_are_not_offered() {
    let home = Home::new();
    home.file("Library/Logs/app/locked/data");
    let locked = home.path.join("Library/Logs/app/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let plan = home.plan("Library/Logs");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(plan.items.is_empty());
}

#[test]
fn items_in_use_are_left_out() {
    let home = Home::new();
    let busy = home.file("Library/Logs/büsy app/blob");
    home.file("Library/Logs/idle/blob");
    let open = File::open(&busy).unwrap();
    let first = home.plan("Library/Logs");
    assert_eq!(home.paths(&first), ["Library/Logs/idle"]);
    assert_eq!(first.left_out.len(), 1);
    assert_eq!(first.left_out[0].reason, LeftOutReason::InUse);
    assert!(first.left_out[0].used_by.is_some());
    drop(open);

    // Opened between the preview and the clean.
    let second = home.plan("Library/Logs");
    assert_eq!(second.items.len(), 2);
    let _open = File::open(&busy).unwrap();
    let report = home.clean(&second);
    assert_eq!((report.moved.len(), report.kept.len()), (1, 1));
    assert!(busy.exists());
}

#[test]
fn an_item_that_changed_since_the_preview_is_kept() {
    let home = Home::new();
    for name in ["replaced", "linked", "history", "gone"] {
        home.file(&format!("Library/Logs/{name}/blob"));
    }
    home.file("code/.git/HEAD");
    home.file("code/web/package.json");
    home.file("code/web/node_modules/x/index.js");
    home.file("code/moved/package.json");
    home.file("code/moved/node_modules/x/index.js");
    let plan = home.plan("");
    assert_eq!(plan.items.len(), 6);

    let caches = home.path.join("Library/Logs");
    fs::rename(caches.join("replaced"), home.base.join("old")).unwrap();
    home.file("Library/Logs/replaced/new");
    fs::rename(caches.join("linked"), home.path.join("elsewhere")).unwrap();
    symlink(home.path.join("elsewhere"), caches.join("linked")).unwrap();
    home.file("Library/Logs/history/LocalHistory/data");
    fs::remove_dir_all(caches.join("gone")).unwrap();
    fs::remove_file(home.path.join("code/web/package.json")).unwrap();
    // The same folder, now reached through a link.
    fs::rename(home.path.join("code/moved"), home.path.join("real")).unwrap();
    symlink(home.path.join("real"), home.path.join("code/moved")).unwrap();

    let report = home.clean(&plan);
    assert_eq!((report.moved.len(), report.kept.len()), (0, 6), "{:?}", report.moved);
    assert_eq!(home.trashed(), 0);
}

#[test]
fn a_refused_item_stays_and_the_others_go_on() {
    let home = Home::new();
    let refused = home.file("Library/Logs/refused/blob");
    home.file("Library/Logs/fine/blob");
    let report = home.clean(&home.plan("Library/Logs"));
    assert_eq!((report.moved.len(), report.kept.len()), (1, 1));
    assert!(report.kept[0].reason.contains("the Trash refused it"));
    assert!(refused.exists());
}

#[test]
fn a_clean_can_be_put_back() {
    let home = Home::new();
    let one = home.file("Library/Logs/one/blob");
    let two = home.file("Library/Logs/two/blob");
    let three = home.file("Library/Logs/three/blob");
    let report = home.clean(&home.plan("Library/Logs"));
    assert_eq!(report.moved.len(), 3);
    // An app made a new one, and one was removed from the Trash.
    fs::create_dir(two.parent().unwrap()).unwrap();
    fs::write(&two, "new").unwrap();
    let emptied = report.moved.iter().find(|moved| three.starts_with(&moved.path)).unwrap();
    fs::remove_dir_all(&emptied.trashed_to).unwrap();

    let undone = put_back(&home.path, None).unwrap();
    assert_eq!((undone.moved.len(), undone.kept.len()), (1, 2));
    assert_eq!(fs::read(&one).unwrap().len(), 20_000);
    assert_eq!(fs::read(&two).unwrap(), b"new");

    // What could not go back can be tried again.
    fs::remove_dir_all(two.parent().unwrap()).unwrap();
    assert_eq!(put_back(&home.path, None).unwrap().moved.len(), 1);
    assert_eq!(fs::read(&two).unwrap().len(), 20_000);
}

#[test]
fn without_a_record_for_undo_nothing_is_moved() {
    let home = Home::new();
    let blob = home.file("Library/Logs/one/blob");
    let plan = home.plan("Library/Logs");
    // A file where the record's folder should be.
    home.file("Library/Application Support");
    assert!(clean(&plan.items, &home.path, &home.trash, &mut |_| {}).is_err());
    assert!(blob.exists());
    assert!(matches!(put_back(&home.path, None), Err(CleanError::NoRecord(_))));
    assert!(matches!(put_back(&Home::new().path, None), Err(CleanError::NothingToPutBack)));
}

#[test]
fn every_clean_can_be_put_back_not_only_the_last() {
    let home = Home::new();
    let first = home.file("Library/Logs/first/blob");
    let one = home.clean(&home.plan("Library/Logs"));
    let second = home.file("Library/Logs/second/blob");
    let two = home.clean(&home.plan("Library/Logs"));
    let third = home.file("Library/Logs/third/blob");
    let three = home.clean(&home.plan("Library/Logs"));
    let ids = |home: &Home| history(&home.path).unwrap().iter().map(|past| past.id).collect::<Vec<_>>();
    assert_eq!(ids(&home), [one.id, two.id, three.id]);

    // One in the middle, by its id.
    assert_eq!(put_back(&home.path, Some(two.id)).unwrap().moved.len(), 1);
    assert!(second.exists() && !first.exists() && !third.exists());
    assert!(matches!(put_back(&home.path, Some(two.id)), Err(CleanError::NothingToPutBack)));

    // The latest was removed from the Trash, so it must not block the way.
    fs::remove_dir_all(&three.moved[0].trashed_to).unwrap();
    assert_eq!(ids(&home), [one.id]);
    assert_eq!(put_back(&home.path, None).unwrap().id, one.id);
    assert!(first.exists());
    assert!(ids(&home).is_empty());
}

#[test]
fn two_cleans_at_a_time_never_lose_a_way_back() {
    let home = Home::new();
    let blob = home.file("Library/Logs/one/blob");
    let plan = home.plan("Library/Logs");
    /// Starts another clean and an undo while this one is running.
    struct Meanwhile<'a>(&'a Home, &'a Plan);
    impl Trash for Meanwhile<'_> {
        fn trash(&self, path: &Path) -> io::Result<PathBuf> {
            let Meanwhile(home, plan) = self;
            let other = clean(&plan.items, &home.path, &home.trash, &mut |_| {});
            assert!(matches!(other, Err(CleanError::NoRecord(_))));
            assert!(matches!(put_back(&home.path, None), Err(CleanError::NoRecord(_))));
            home.trash.trash(path)
        }
    }
    let report = clean(&plan.items, &home.path, &Meanwhile(&home, &plan), &mut |_| {}).unwrap();
    assert_eq!(report.moved.len(), 1);
    put_back(&home.path, None).unwrap();
    assert!(blob.exists());
}

#[test]
fn the_record_of_version_0_1_still_counts() {
    let home = Home::new();
    let blob = home.file("Library/Logs/one/blob");
    let report = home.clean(&home.plan("Library/Logs"));
    let folder = home.path.join("Library/Application Support/HamsterDisk");
    fs::remove_file(folder.join("cleans.json")).unwrap();
    fs::write(folder.join("last-clean.json"), serde_json::to_vec(&report.moved).unwrap()).unwrap();
    // A new clean keeps it.
    home.file("Library/Logs/two/blob");
    home.clean(&home.plan("Library/Logs"));
    let past = history(&home.path).unwrap();
    assert_eq!(past.len(), 2);
    put_back(&home.path, Some(past[0].id)).unwrap();
    assert!(blob.exists());
}

#[test]
fn a_damaged_record_is_never_written_over() {
    let home = Home::new();
    let blob = home.file("Library/Logs/one/blob");
    let record = home.path.join("Library/Application Support/HamsterDisk/cleans.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, "[{").unwrap();
    let plan = home.plan("Library/Logs");
    assert!(matches!(clean(&plan.items, &home.path, &home.trash, &mut |_| {}), Err(CleanError::NoRecord(_))));
    assert!(blob.exists());
    assert_eq!(fs::read(&record).unwrap(), b"[{");
}

#[test]
fn each_item_says_what_stops_working() {
    let home = Home::new();
    home.file("code/.git/HEAD");
    home.file("code/package.json");
    home.file("code/node_modules/x/index.js");
    let plan = home.plan("code");
    assert_eq!(plan.items[0].about.effect, "A project won't run until you install its packages again.");
}

#[test]
fn an_installed_program_is_left_alone() {
    let home = Home::new();
    // The layout that Ghost-CLI makes.
    for version in ["4.48.9", "5.32.0"] {
        home.file(&format!("site/versions/{version}/package.json"));
        home.file(&format!("site/versions/{version}/yarn.lock"));
        home.file(&format!("site/versions/{version}/node_modules/express/index.js"));
    }
    symlink(home.path.join("site/versions/5.32.0"), home.path.join("site/current")).unwrap();
    assert!(home.plan("").items.is_empty());
    assert!(home.plan("site/current/node_modules").items.is_empty());
}

#[test]
fn projects_nobody_works_on_are_told_apart() {
    let home = Home::new();
    let year_ago = SystemTime::now() - Duration::from_secs(365 * 24 * 60 * 60);
    for project in ["old", "new", "pulled"] {
        for file in ["package.json", "src/main.js", ".git/logs/HEAD"] {
            let path = home.file(&format!("{project}/{file}"));
            File::options().write(true).open(path).unwrap().set_modified(year_ago).unwrap();
        }
        // Fresh dates in here say nothing about the project.
        home.file(&format!("{project}/node_modules/x/index.js"));
        home.file(&format!("{project}/.next/x"));
    }
    home.file("new/src/more.js");
    home.file("pulled/.git/logs/HEAD");
    let plan = home.plan("");
    assert_eq!(plan.items.len(), 6);
    for item in &plan.items {
        let project = item.project.as_ref().unwrap();
        assert_eq!(project.path, item.path.parent().unwrap());
        assert_eq!(project.active, !project.path.ends_with("old"), "{}", item.path.display());
        assert!(project.last_worked.is_some());
    }
    home.file("Library/Logs/x");
    assert_eq!(home.plan("Library").items[0].project, None);
}

#[test]
fn a_running_app_keeps_all_of_its_caches() {
    let home = Home::new();
    let app = "Library/Application Support/Editor";
    home.file(&format!("{app}/User/settings"));
    home.file(&format!("{app}/CachedData/x"));
    home.file(&format!("{app}/logs/x"));
    home.file("Library/Application Support/Other/User/settings");
    home.file("Library/Application Support/Other/logs/x");
    let before = home.plan("Library");
    assert_eq!(before.items.len(), 3);

    // Nothing in the caches themselves is open.
    let _open = File::open(home.path.join(app).join("User/settings")).unwrap();
    let plan = home.plan("Library");
    assert_eq!(home.paths(&plan), ["Library/Application Support/Other/logs"]);
    assert_eq!(plan.left_out.len(), 1);
    let left_out = &plan.left_out[0];
    assert_eq!((&left_out.path, left_out.items), (&home.path.join(app), 2));
    assert!(left_out.allocated >= 40_000);

    // The app was started after the preview.
    let report = home.clean(&before);
    assert_eq!((report.moved.len(), report.kept.len()), (1, 2));
    assert!(home.path.join(app).join("CachedData/x").exists());
}

#[test]
fn items_that_free_nothing_are_not_listed() {
    let home = Home::new();
    fs::write(home.file("Library/Logs/small.log"), "x").unwrap();
    fs::write(home.file("Library/Logs/small/x.log"), "x").unwrap();
    home.file("Library/Logs/big.log");
    assert_eq!(home.paths(&home.plan("Library")), ["Library/Logs/big.log"]);
}
