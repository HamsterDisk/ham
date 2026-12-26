//! Emptying the Trash of a made-up home folder. Never the real one.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use hamsterdisk_core::trash::{empty, look};
use tempfile::TempDir;

fn home() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap().join("home");
    fs::create_dir_all(home.join(".Trash/old project/src")).unwrap();
    fs::write(home.join(".Trash/old project/src/main.rs"), vec![1; 50_000]).unwrap();
    fs::write(home.join(".Trash/movie.mov"), vec![1; 90_000]).unwrap();
    fs::write(home.join(".Trash/.DS_Store"), "finder").unwrap();
    (temp, home)
}

#[test]
fn it_measures_without_changing_anything() {
    let (_temp, home) = home();
    let found = look(&home).unwrap();
    assert_eq!((found.items, found.complete), (2, true));
    assert!(found.allocated >= 140_000, "{}", found.allocated);
    assert!(home.join(".Trash/movie.mov").exists());
}

#[test]
fn a_home_without_a_trash_has_nothing_in_it() {
    let temp = tempfile::tempdir().unwrap();
    let found = look(temp.path()).unwrap();
    assert_eq!((found.items, found.allocated), (0, 0));
}

#[test]
fn it_deletes_what_was_seen_and_nothing_that_came_later() {
    let (_temp, home) = home();
    let found = look(&home).unwrap();
    fs::write(home.join(".Trash/late.txt"), "late").unwrap();
    // Another file took the place of one that was seen. The old one stays around,
    // so that the new one can't get its number.
    fs::rename(home.join(".Trash/movie.mov"), home.join("movie.mov")).unwrap();
    fs::write(home.join(".Trash/movie.mov"), "new").unwrap();
    let report = empty(&home, &found, &mut |_| {}).unwrap();
    assert_eq!(report.items, 1);
    assert_eq!(report.kept.len(), 1);
    assert!(!home.join(".Trash/old project").exists());
    assert_eq!(fs::read_to_string(home.join(".Trash/movie.mov")).unwrap(), "new");
    assert!(home.join(".Trash/late.txt").exists());
}

#[test]
fn it_never_follows_a_link_out_of_the_trash() {
    let (_temp, home) = home();
    fs::create_dir(home.join("Photos")).unwrap();
    fs::write(home.join("Photos/cat.jpg"), "cat").unwrap();
    symlink(home.join("Photos"), home.join(".Trash/link")).unwrap();
    symlink(home.join("Photos"), home.join(".Trash/old project/link")).unwrap();
    let report = empty(&home, &look(&home).unwrap(), &mut |_| {}).unwrap();
    assert!(report.kept.is_empty(), "{:?}", report.kept);
    assert_eq!(fs::read_dir(home.join(".Trash")).unwrap().count(), 0);
    assert!(home.join("Photos/cat.jpg").exists());
}

#[test]
fn a_trash_that_is_a_link_is_left_alone() {
    let (_temp, home) = home();
    fs::create_dir(home.join("Photos")).unwrap();
    fs::write(home.join("Photos/cat.jpg"), "cat").unwrap();
    fs::remove_dir_all(home.join(".Trash")).unwrap();
    symlink(home.join("Photos"), home.join(".Trash")).unwrap();
    let report = empty(&home, &look(&home).unwrap(), &mut |_| {}).unwrap();
    assert_eq!((report.items, report.kept.len()), (0, 1));
    assert!(home.join("Photos/cat.jpg").exists());
}

#[test]
fn read_only_items_go_too() {
    let (_temp, home) = home();
    let folder = home.join(".Trash/old project/src");
    fs::set_permissions(folder.join("main.rs"), fs::Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let report = empty(&home, &look(&home).unwrap(), &mut |_| {}).unwrap();
    assert!(report.kept.is_empty(), "{:?}", report.kept);
    assert!(!home.join(".Trash/old project").exists());
}
