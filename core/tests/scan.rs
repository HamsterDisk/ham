//! Scans of temporary folders. Never the real home folder.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hamsterdisk_core::{
    CancelToken, Label, NodeKind, Scan, ScanError, ScanOptions, SkipReason, ViewNode, ViewOptions, scan,
};
use tempfile::TempDir;

const MB: usize = 1024 * 1024;

struct Home {
    _temp: TempDir,
    path: PathBuf,
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("home");
        fs::create_dir(&path).unwrap();
        Home { _temp: temp, path }
    }

    fn file(&self, path: &str, size: usize) -> PathBuf {
        let path = self.path.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        file.write_all(&vec![7; size]).unwrap();
        file.sync_all().unwrap();
        path
    }

    fn scan(&self) -> Scan {
        scan(&self.path, &ScanOptions::new(&self.path), &CancelToken::default(), &mut |_| {}).unwrap()
    }
}

fn root(scan: &Scan) -> ViewNode {
    scan.view(0, &ViewOptions::default()).unwrap()
}

fn child<'a>(node: &'a ViewNode, name: &str) -> &'a ViewNode {
    node.children.iter().find(|child| child.name == name).unwrap_or_else(|| {
        panic!("no {name} in {:?}", node.children.iter().map(|c| &c.name).collect::<Vec<_>>())
    })
}

/// Every folder must be exactly the sum of what is shown inside it.
fn assert_adds_up(node: &ViewNode) {
    if node.children.is_empty() {
        return;
    }
    let sum: u64 = node.children.iter().map(|child| child.allocated).sum();
    let files: u64 = node.children.iter().map(|child| child.files).sum();
    assert_eq!((sum, files), (node.allocated, node.files), "in {}", node.name);
    node.children.iter().for_each(assert_adds_up);
}

#[test]
fn adds_up_and_agrees_with_du() {
    let home = Home::new();
    for i in 0..40 {
        home.file(&format!("a/b{i}/c/small{i}"), 5000 + i);
        home.file(&format!("a/b{i}/big{i}"), MB + i * 9000);
    }
    let scan = home.scan();
    assert!(scan.complete);
    let root = root(&scan);
    assert_eq!(root.files, 80);
    assert_adds_up(&root);

    let du = std::process::Command::new("du").arg("-sk").arg(&home.path).output().unwrap();
    let du: u64 = String::from_utf8(du.stdout).unwrap().split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(root.allocated / 1024, du);
}

#[test]
fn reports_allocated_size_not_only_logical() {
    let home = Home::new();
    File::create(home.path.join("sparse")).unwrap().set_len(50 * MB as u64).unwrap();
    let root = root(&home.scan());
    assert_eq!(root.logical, 50 * MB as u64);
    assert!(root.allocated < MB as u64, "{}", root.allocated);
}

#[test]
fn counts_hard_links_once() {
    let home = Home::new();
    let original = home.file("one/data", 3 * MB);
    fs::create_dir(home.path.join("two")).unwrap();
    fs::hard_link(&original, home.path.join("two/data")).unwrap();
    let root = root(&home.scan());
    assert_eq!(root.logical, 3 * MB as u64);
    assert_adds_up(&root);
}

#[test]
fn never_follows_symlinks() {
    let home = Home::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("outside"), vec![1; 4 * MB]).unwrap();
    home.file("inside/data", 2 * MB);
    symlink(outside.path(), home.path.join("elsewhere")).unwrap();
    symlink(&home.path, home.path.join("inside/loop")).unwrap();
    symlink("/does/not/exist", home.path.join("broken")).unwrap();
    let root = root(&home.scan());
    assert_eq!(child(&root, "inside").logical / MB as u64, 2);
    assert!(root.logical < 3 * MB as u64);
}

#[test]
fn shows_moved_folders_as_on_ssd_with_no_local_size() {
    let home = Home::new();
    home.file("work/data", 2 * MB);
    let target = "/Volumes/No Such Drive 4711/HamsterDisk/id/data";
    symlink(target, home.path.join("work/project")).unwrap();
    let root = root(&home.scan());
    let moved = child(child(&root, "work"), "project");
    assert_eq!(moved.kind, NodeKind::OnSsd);
    assert_eq!(moved.allocated, 0);
    assert_eq!(moved.link_target.as_deref(), Some(target));
}

#[test]
fn reports_folders_it_cannot_read_and_goes_on() {
    let home = Home::new();
    home.file("open/data", 2 * MB);
    home.file("Library/Caches/Homebrew/locked/data", MB);
    let locked = home.path.join("Library/Caches/Homebrew/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let scan = home.scan();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();

    let skipped = scan.skipped();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, SkipReason::NoPermission);
    assert_eq!(skipped[0].path, locked.to_string_lossy());
    // The unread folder has no size, so don't merge small items.
    let root = scan.view(0, &ViewOptions { min_share: 0.0, ..ViewOptions::default() }).unwrap();
    assert!(root.incomplete);
    assert!(!child(&root, "open").incomplete);
    // Unread contents can't be called safe.
    assert_eq!(child(child(&root, "Library"), "Caches").label, Label::CheckFirst);
}

#[test]
fn labels_come_from_rules_and_rise_to_parents() {
    let home = Home::new();
    home.file("Library/Caches/Homebrew/blob", MB);
    home.file("Library/Keychains/login.keychain-db", 10);
    home.file("code/.git/HEAD", 10);
    home.file("code/web/package.json", 10);
    home.file("code/web/node_modules/x/index.js", 10);
    home.file("code/old/node_modules/x/index.js", 10);
    home.file("Pictures/Photos Library.photoslibrary/db", 10);
    // Everything is tiny, so don't merge anything.
    let options = ViewOptions { min_share: 0.0, ..ViewOptions::default() };
    let root = home.scan().view(0, &options).unwrap();
    let library = child(&root, "Library");
    assert_eq!(child(child(library, "Caches"), "Homebrew").label, Label::Safe);
    assert_eq!(child(library, "Keychains").label, Label::DontTouch);
    assert_eq!(library.label, Label::DontTouch);
    assert_eq!(child(&root, "Pictures").label, Label::DontTouch);
    let code = child(&root, "code");
    assert_eq!(code.label, Label::CheckFirst);
    assert_eq!(child(child(code, "web"), "node_modules").label, Label::Safe);
    assert_eq!(child(child(code, "old"), "node_modules").label, Label::CheckFirst);
}

fn deep(home: &Home) -> Scan {
    let options = ScanOptions { deep: true, ..ScanOptions::new(&home.path) };
    scan(&home.path, &options, &CancelToken::default(), &mut |_| {}).unwrap()
}

#[test]
fn adds_up_the_safe_part_of_a_folder() {
    let home = Home::new();
    home.file("Library/Application Support/Chat/Cache/blob", 3 * MB);
    home.file("Library/Application Support/Chat/Local Storage/data", 2 * MB);
    let root = root(&home.scan());
    let chat = child(child(child(&root, "Library"), "Application Support"), "Chat");
    assert_eq!(chat.label, Label::CheckFirst);
    assert_eq!(child(chat, "Cache").label, Label::Safe);
    assert_eq!(chat.safe, child(chat, "Cache").allocated);
    assert_eq!(root.safe, chat.safe);
    assert_eq!(root.frees_at_least, None);
}

#[test]
fn splits_a_folder_by_label() {
    let home = Home::new();
    home.file("Library/Caches/Homebrew/blob", 3 * MB);
    home.file("Library/Keychains/login", 2 * MB);
    home.file("Library/Other/data", 4 * MB);
    let root = root(&home.scan());
    let library = child(&root, "Library");
    assert_eq!(library.label, Label::DontTouch);
    assert_eq!(library.safe, child(library, "Caches").allocated);
    assert_eq!(library.dont_touch, child(library, "Keychains").allocated);
    assert!(library.safe + library.dont_touch < library.allocated);
    // Every view adds up to the same split, also when small items are merged.
    let merged = home.scan().view(0, &ViewOptions { list: 0, ..ViewOptions::default() }).unwrap();
    assert_eq!(merged.children.iter().map(|node| node.dont_touch).sum::<u64>(), root.dont_touch);
}

#[test]
#[cfg(target_os = "macos")]
fn a_deep_scan_knows_what_clones_and_hard_links_share() {
    let home = Home::new();
    let original = home.file("clones/a", 4 * MB);
    let mut clone = std::process::Command::new("cp");
    let copied = clone.arg("-c").arg(&original).arg(home.path.join("clones/b")).status().unwrap();
    home.file("own/data", 2 * MB);
    let linked = home.file("links/a", 3 * MB);
    fs::hard_link(&linked, home.path.join("links/b")).unwrap();
    assert!(copied.success());

    let root = root(&deep(&home));
    let own = child(&root, "own");
    assert_eq!(own.frees_at_least, Some(own.allocated));
    let clones = child(&root, "clones");
    assert_eq!(clones.allocated, 8 * MB as u64);
    assert_eq!(clones.frees_at_least, Some(0));
    assert_eq!(child(&root, "links").frees_at_least, Some(0));
}

#[test]
fn a_deep_scan_reads_cache_marks() {
    let home = Home::new();
    let mark = |folder: &str, text: &str| {
        home.file(&format!("{folder}/blob"), 2 * MB);
        fs::write(home.path.join(folder).join("CACHEDIR.TAG"), text).unwrap();
    };
    let signature = "Signature: 8a477f597d28d172789f06886806bc55\n";
    mark("work/out", signature);
    mark("work/fake", "not a signature, but long enough to be read as one");
    mark("work/venv", signature);
    home.file("work/venv/pyvenv.cfg", 1);

    let label = |scan: &Scan, name: &str| child(child(&root(scan), "work"), name).label;
    let (quick, deep) = (home.scan(), deep(&home));
    assert_eq!(label(&quick, "out"), Label::CheckFirst);
    assert_eq!(label(&deep, "out"), Label::Safe);
    assert_eq!(label(&deep, "fake"), Label::CheckFirst);
    assert_eq!(label(&deep, "venv"), Label::CheckFirst);
    // Both scans measure the same thing.
    assert_eq!(root(&quick).allocated, root(&deep).allocated);
}

#[test]
fn small_items_are_merged_but_still_counted() {
    let home = Home::new();
    for i in 0..50 {
        home.file(&format!("many/f{i:02}/data"), MB);
    }
    let options = ViewOptions { list: 10, deeper: 5, ..ViewOptions::default() };
    let scan = home.scan();
    let root = scan.view(0, &options).unwrap();
    let many = child(&root, "many");
    assert_eq!(many.children.len(), 6);
    assert_eq!(many.children[5].kind, NodeKind::Rest);
    assert_eq!(many.children[5].name, "45 smaller items");
    assert_adds_up(&root);
    // Looking inside the folder lists more of them.
    assert_eq!(scan.view(many.id.unwrap(), &options).unwrap().children.len(), 11);
}

#[test]
fn breadcrumbs_lead_from_the_root() {
    let home = Home::new();
    home.file("a/b/data", MB);
    let scan = home.scan();
    let root = root(&scan);
    let b = child(child(&root, "a"), "b");
    let names: Vec<_> = scan.breadcrumbs(b.id.unwrap()).into_iter().map(|crumb| crumb.name).collect();
    assert_eq!(names, [&*home.path.to_string_lossy(), "a", "b"]);
    assert_eq!(b.path.as_deref(), Some(&*home.path.join("a/b").to_string_lossy()));
    assert!(scan.breadcrumbs(9999).is_empty());
    assert!(scan.view(9999, &ViewOptions::default()).is_none());
}

#[test]
fn can_be_cancelled() {
    let home = Home::new();
    home.file("a/b/data", MB);
    let cancel = CancelToken::default();
    cancel.cancel();
    let scan = scan(&home.path, &ScanOptions::new(&home.path), &cancel, &mut |_| {}).unwrap();
    assert!(!scan.complete);
}

#[test]
fn streams_partial_results_and_stops_when_cancelled_midway() {
    let home = Home::new();
    for i in 0..3000 {
        fs::create_dir_all(home.path.join(format!("d{}/e{i}", i % 50))).unwrap();
    }
    let options = ScanOptions { threads: 1, progress_every: Duration::ZERO, ..ScanOptions::new(&home.path) };
    let cancel = CancelToken::default();
    let mut reports = 0;
    let scan = scan(&home.path, &options, &cancel, &mut |progress| {
        assert_eq!(progress.root.name, home.path.to_string_lossy());
        reports += 1;
        cancel.cancel();
    })
    .unwrap();
    assert!(reports >= 1);
    assert!(!scan.complete);
    assert!(scan.folder_count() < 3051);
}

#[test]
fn refuses_a_file_or_a_missing_folder() {
    let home = Home::new();
    let file = home.file("file", 1);
    let options = ScanOptions::new(&home.path);
    let try_scan = |path: &Path| scan(path, &options, &CancelToken::default(), &mut |_| {});
    assert!(matches!(try_scan(&file), Err(ScanError::NotAFolder(_))));
    assert!(matches!(try_scan(&home.path.join("nope")), Err(ScanError::Unreadable(..))));
}

#[test]
fn changes_nothing_on_disk() {
    type Snapshot = Vec<(PathBuf, u64, i64, i64, i64, i64, u32)>;
    fn snapshot(path: &Path, out: &mut Snapshot) {
        let meta = fs::symlink_metadata(path).unwrap();
        out.push((
            path.into(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.mode(),
        ));
        if meta.is_dir() {
            let mut entries: Vec<_> =
                fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()).collect();
            entries.sort();
            entries.iter().for_each(|entry| snapshot(entry, out));
        }
    }
    let home = Home::new();
    home.file("a/b/data", MB);
    home.file("Library/Caches/x", 100);
    symlink("a", home.path.join("link")).unwrap();
    let (mut before, mut after) = (Vec::new(), Vec::new());
    snapshot(&home.path, &mut before);
    home.scan();
    deep(&home);
    snapshot(&home.path, &mut after);
    assert_eq!(before, after);
}

#[test]
fn forgets_what_was_moved_away() {
    let home = Home::new();
    home.file("a/cache/deep/blob", 3 * MB);
    home.file("a/big", 2 * MB);
    home.file("a/small", 20_000);
    home.file("b/data", MB);
    let mut scan = home.scan();
    let a = child(&root(&scan), "a").id.unwrap();
    let cache = child(&scan.view(a, &ViewOptions::default()).unwrap(), "cache").id.unwrap();
    for (path, size) in [("a/cache", 0), ("a/big", 0), ("a/small", 20_480), ("nope/x", 9), ("../a", 9)] {
        scan.forget(&home.path.join(path), size);
    }
    for path in ["a/cache", "a/big", "a/small"] {
        let path = home.path.join(path);
        if path.is_dir() { fs::remove_dir_all(path).unwrap() } else { fs::remove_file(path).unwrap() }
    }
    // The same as a new scan would say, with the same numbers for what is left.
    assert_eq!(root(&scan).allocated, root(&home.scan()).allocated);
    assert_eq!(root(&scan).files, 1);
    assert_adds_up(&root(&scan));
    assert_eq!(child(&root(&scan), "a").id, Some(a));
    assert!(scan.view(cache, &ViewOptions::default()).is_none());
}

#[test]
fn shows_a_folder_that_was_moved_to_a_drive() {
    let home = Home::new();
    home.file("a/film/part", 3 * MB);
    home.file("a/other/part", MB);
    let mut whole = home.scan();
    let before = root(&whole).allocated;
    let film = home.path.join("a/film");
    whole.stashed(&film, "film.backup-1", std::path::Path::new("/Volumes/SSD/HamsterDisk/1/data"));
    let a = child(&root(&whole), "a").id.unwrap();
    let a = whole.view(a, &ViewOptions::default()).unwrap();
    let link = child(&a, "film");
    assert_eq!((link.kind, link.allocated), (NodeKind::OnSsd, 0));
    // The space is freed only when the backup goes.
    assert_eq!(root(&whole).allocated, before);
    whole.forget(&film.with_file_name("film.backup-1"), 0);
    assert!(root(&whole).allocated < before - 2 * MB as u64);
    assert_eq!(child(&a, "film").kind, NodeKind::OnSsd);

    // It comes back, with a new folder inside.
    home.file("a/film/new/part", 2 * MB);
    let options = ScanOptions::new(&home.path);
    let folder = scan(&film, &options, &CancelToken::default(), &mut |_| {}).unwrap();
    whole.came_back(folder);
    let a = whole.view(whole.find(&home.path.join("a")).unwrap(), &ViewOptions::default()).unwrap();
    let film_node = child(&a, "film");
    assert_eq!(film_node.kind, NodeKind::Folder);
    assert_eq!(film_node.path.as_deref(), film.to_str());
    assert!(film_node.allocated >= 5 * MB as u64);
    assert_eq!(a.children.iter().filter(|node| node.name == "film").count(), 1);
    assert_eq!(root(&whole).allocated, before + child(film_node, "new").allocated);
    let new = whole.find(&film.join("new")).unwrap();
    assert_eq!(
        whole.breadcrumbs(new).iter().map(|crumb| &*crumb.name).skip(1).collect::<Vec<_>>(),
        ["a", "film", "new"]
    );
    // And it can go once more.
    whole.stashed(&film, "film.backup-2", std::path::Path::new("/Volumes/SSD/HamsterDisk/2/data"));
    whole.forget(&film.with_file_name("film.backup-2"), 0);
    assert!(whole.find(&film).is_none() && whole.find(&film.join("new")).is_none());
}

#[test]
fn a_quiet_scan_leaves_out_what_macos_asks_about() {
    let home = Home::new();
    let guarded = ["Documents", "Library/Containers", "Pictures/Mine.photoslibrary"];
    for folder in guarded {
        home.file(&format!("{folder}/x"), 9000);
    }
    home.file("Library/Caches/Homebrew/x", 9000);
    let look = |path: &str, quiet| {
        let options = ScanOptions { quiet, ..ScanOptions::new(&home.path) };
        scan(&home.path.join(path), &options, &CancelToken::default(), &mut |_| {}).unwrap()
    };
    let quiet = look("", true);
    let mut skipped: Vec<_> = quiet.skipped().into_iter().map(|item| (item.path, item.reason)).collect();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        skipped,
        guarded.map(|folder| (home.path.join(folder).display().to_string(), SkipReason::NotAsked))
    );
    assert_eq!(root(&quiet).files, 1);
    assert!(look("", false).skipped().is_empty());
    // Whoever picks the folder itself wants to see it.
    assert_eq!(root(&look("Documents", true)).files, 1);
}
