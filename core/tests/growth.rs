//! Compares scans of a temporary home folder, with made-up times.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use hamsterdisk_core::growth::{History, Report};
use hamsterdisk_core::{CancelToken, Label, Scan, ScanOptions, scan};
use tempfile::TempDir;

const DAY: i64 = 24 * 60 * 60;
const START: i64 = 20_000 * DAY + 3600;
const MB: u64 = 1_000_000;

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

    /// A file that really uses this much space.
    fn file(&self, path: &str, megabytes: u64) -> PathBuf {
        let path = self.path.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![7; (megabytes * MB) as usize]).unwrap();
        fs::File::open(&path).unwrap().sync_all().unwrap();
        path
    }

    fn scan_with(&self, deep: bool) -> Scan {
        let options = ScanOptions { deep, background: true, ..ScanOptions::new(&self.path) };
        scan(&self.path, &options, &CancelToken::default(), &mut |_| {}).unwrap()
    }

    fn check(&self, day: i64) -> Option<Report> {
        self.check_with(day, false)
    }

    fn check_with(&self, day: i64, deep: bool) -> Option<Report> {
        History::open(&self.path).unwrap().check(&self.scan_with(deep), START + day * DAY).unwrap()
    }

    /// The names and growth in MB of everything in a report.
    fn grown(&self, report: &Report) -> Vec<(String, u64)> {
        let name = |path: &PathBuf| path.strip_prefix(&self.path).unwrap().to_string_lossy().into_owned();
        report.grown.iter().map(|item| (name(&item.path), (item.growth + MB / 2) / MB)).collect()
    }
}

fn list(items: &[(&str, u64)]) -> Vec<(String, u64)> {
    items.iter().map(|(name, size)| ((*name).to_owned(), *size)).collect()
}

#[test]
fn names_what_grew() {
    let home = Home::new();
    home.file("Movies/old.mov", 60);
    home.file("code/app/notes", 20);
    assert_eq!(home.check(0), None);
    home.file("Movies/new.mov", 80);
    home.file("Documents/a/b/c/film", 70);
    home.file("Library/Caches/Homebrew/downloads/x", 60);
    home.file("small", 12);
    home.file("game/one", 60);
    home.file("game/two", 65);
    let report = home.check(7).unwrap();
    assert_eq!(
        home.grown(&report),
        list(&[
            ("game", 125),
            ("Movies/new.mov", 80),
            ("Documents/a/b/c/film", 70),
            ("Library/Caches/Homebrew", 60)
        ])
    );
    assert_eq!((report.until - report.since, report.covers_a_week()), (7 * DAY, true));
    assert_eq!((report.after - report.before + MB / 2) / MB, 347);
    assert_eq!(report.scattered, 0);

    // Now that these folders are known, it can say more.
    home.file("Library/Caches/Homebrew/downloads/y", 90);
    home.file("Documents/a/b/other/film", 55);
    let report = home.check(14).unwrap();
    assert_eq!(
        home.grown(&report),
        list(&[("Library/Caches/Homebrew", 90), ("Documents/a/b/other/film", 55)])
    );
    assert_eq!(report.grown[0].label, Label::Safe);
}

#[test]
fn quick_and_deep_scans_agree() {
    let home = Home::new();
    home.file("a/data", 60);
    home.file("b/data", 60);
    home.check_with(0, false);
    let report = home.check_with(7, true).unwrap();
    assert_eq!((report.grown.len(), report.before), (0, report.after));
}

#[test]
fn growth_that_something_else_hides_is_still_named() {
    let home = Home::new();
    let old = home.file("Movies/old.mov", 90);
    home.check(0);
    fs::remove_file(old).unwrap();
    home.file("Movies/new.mov", 80);
    assert_eq!(home.grown(&home.check(7).unwrap()), list(&[("Movies/new.mov", 80)]));
}

#[test]
fn many_small_things_name_their_folder() {
    let home = Home::new();
    home.file("photos/first", 15);
    home.file("other/first", 15);
    home.check(0);
    for number in 0..30 {
        home.file(&format!("photos/{number}"), 3);
        home.file(&format!("folder {number}/file"), 3);
    }
    let report = home.check(7).unwrap();
    assert_eq!(home.grown(&report), list(&[("photos", 90)]));
    assert_eq!((report.scattered + MB / 2) / MB, 90);
}

#[test]
fn renamed_and_trashed_folders_did_not_grow() {
    let home = Home::new();
    home.file("code/app/data", 60);
    home.file("Movies/film/part", 70);
    home.file("one", 80);
    home.check(0);
    fs::rename(home.path.join("code/app"), home.path.join("Movies/app")).unwrap();
    fs::create_dir(home.path.join(".Trash")).unwrap();
    fs::rename(home.path.join("Movies/film"), home.path.join(".Trash/film")).unwrap();
    // A new item takes the name of one that was renamed.
    fs::rename(home.path.join("one"), home.path.join("two")).unwrap();
    home.file("one", 55);
    home.file("Movies/app/more", 65);
    let report = home.check(7).unwrap();
    assert_eq!(home.grown(&report), list(&[("Movies/app/more", 65), ("one", 55)]));
}

#[test]
fn a_move_to_a_drive_and_back_is_not_growth() {
    let home = Home::new();
    let project = home.file("code/film/data", 90).parent().unwrap().to_path_buf();
    home.check(0);
    // The way `ham wormhole` leaves it until the user confirms.
    let backup = home.path.join("code/film.backup-1234");
    fs::rename(&project, &backup).unwrap();
    symlink("/Volumes/No Such Drive/HamsterDisk/1234/data", &project).unwrap();
    assert_eq!(home.grown(&home.check(7).unwrap()), []);
    fs::remove_dir_all(&backup).unwrap();
    home.check(8);
    fs::remove_file(&project).unwrap();
    home.file("code/film/data", 90);
    home.file("code/new", 60);
    let report = home.check(15).unwrap();
    assert_eq!(home.grown(&report), list(&[("code/new", 60)]));
    assert_eq!(report.not_compared, 0);
}

#[test]
fn a_folder_that_can_be_read_now_did_not_grow() {
    let home = Home::new();
    home.file("Library/Secret/a", 90);
    home.file("Library/Secret/inside/b", 60);
    home.file("Library/c", 20);
    let secret = home.path.join("Library/Secret");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    home.check(0);
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).unwrap();
    home.file("Library/d", 55);
    let report = home.check(7).unwrap();
    assert_eq!(home.grown(&report), list(&[("Library/d", 55)]));
    assert_eq!((report.not_compared, (report.after - report.before) / MB), (1, 55));

    // And the other way round.
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    let report = home.check(14);
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).unwrap();
    let report = report.unwrap();
    assert_eq!((report.grown.len(), report.not_compared, report.before), (0, 1, report.after));
}

#[test]
fn hard_links_do_not_look_like_growth() {
    let home = Home::new();
    // Which of the names is counted differs from scan to scan.
    for number in 0..40 {
        let file = home.file(&format!("a/{number}/data"), 3);
        for folder in ["b", "c"] {
            let other = home.path.join(format!("{folder}/{number}/data"));
            fs::create_dir_all(other.parent().unwrap()).unwrap();
            fs::hard_link(&file, other).unwrap();
        }
    }
    home.check(0);
    for day in 7..15 {
        let report = home.check(day).unwrap();
        assert_eq!((report.grown.len(), report.scattered, report.before), (0, 0, report.after));
    }
}

#[test]
fn compares_with_a_week_ago_and_forgets_the_rest() {
    let home = Home::new();
    home.file("data", 20);
    let since = |day: i64| home.check(day).map(|report| (report.since - START) / DAY);
    assert_eq!(since(0), None);
    // The oldest one, until there is one from a week ago.
    assert_eq!((since(1), since(3), since(6)), (Some(0), Some(0), Some(0)));
    assert_eq!((since(7), since(8), since(9)), (Some(0), Some(1), Some(1)));
    assert_eq!((since(10), since(40), since(41)), (Some(3), Some(10), Some(10)));
    let database = home.path.join("Library/Application Support/HamsterDisk/scans.db");
    let count = || -> i64 {
        let database = rusqlite::Connection::open(&database).unwrap();
        database.query_row("SELECT count(*) FROM scans", [], |row| row.get(0)).unwrap()
    };
    assert_eq!(count(), 3);
    let last = History::open(&home.path).unwrap().last(&home.path).unwrap();
    assert_eq!(last, Some(START + 41 * DAY));
    // Several scans on one day keep the first.
    assert_eq!(since(41), Some(10));
    assert_eq!(count(), 3);
    // A damaged record is not an error.
    rusqlite::Connection::open(&database).unwrap().execute("UPDATE scans SET data = 'x'", []).unwrap();
    assert_eq!((since(50), since(57)), (None, Some(50)));
}

#[test]
fn a_stopped_scan_is_not_saved() {
    let home = Home::new();
    let cancel = CancelToken::default();
    cancel.cancel();
    let stopped = scan(&home.path, &ScanOptions::new(&home.path), &cancel, &mut |_| {}).unwrap();
    let mut history = History::open(&home.path).unwrap();
    assert!(history.check(&stopped, START).is_err());
    assert_eq!(history.last(&home.path).unwrap(), None);
}
