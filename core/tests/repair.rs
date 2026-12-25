//! Drives that come, go and change: the acceptance tests of link repair.
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;

use common::*;
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::moves::{MoveError, Side, State, Status};

fn status(world: &World, id: &str) -> Status {
    world.moves().status().unwrap().into_iter().find(|status| status.record.move_id == id).unwrap()
}

fn repaired(world: &World, id: &str) -> Status {
    world.moves().repair().unwrap().into_iter().find(|status| status.record.move_id == id).unwrap()
}

fn copy(from: &Path, to: &Path) {
    run(Command::new("ditto").arg(from).arg(to));
}

#[test]
fn the_ssd_goes_to_work_and_comes_back() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let mount = world.ssd.mount.clone();
    world.ssd.unplug();
    assert_eq!(repaired(&world, &id).record.state, State::DriveMissing);
    assert!(is_link(&folder));

    let elsewhere = world.base.join("Work");
    world.ssd.plug_in(&elsewhere);
    let data = elsewhere.join("HamsterDisk").join(&id).join("data");
    for number in 0..30 {
        fs::write(data.join(format!("src/{}/{number}.ts", number % 20)), "edited at work").unwrap();
    }
    world.ssd.unplug();
    world.ssd.plug_in(&mount);
    let status = repaired(&world, &id);
    assert_eq!(status.record.state, State::Healthy);
    assert!(status.candidates.is_empty());
    assert_eq!(fs::read(folder.join("src/1/1.ts")).unwrap(), b"edited at work");
}

#[test]
fn a_heavily_changed_folder_still_reconnects() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let mount = world.ssd.mount.clone();
    let data = folder.canonicalize().unwrap();
    fs::remove_dir_all(data.join("src")).unwrap();
    fs::remove_dir_all(data.join("assets")).unwrap();
    fs::create_dir(data.join("lib")).unwrap();
    fs::write(data.join("lib/new"), noise(100_000, 9)).unwrap();
    world.ssd.unplug();
    world.ssd.plug_in(&mount);
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    assert!(folder.join("lib/new").exists());
}

#[test]
fn edited_in_both_places() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let mount = world.ssd.mount.clone();
    world.ssd.unplug();
    fs::remove_file(&folder).unwrap();
    world.write("code/app/local", "made while the drive was away");
    world.ssd.plug_in(&mount);
    let status = repaired(&world, &id);
    assert_eq!(status.record.state, State::Conflict);
    assert_eq!(contents(&folder).len(), 1);
    let data = mount.join("HamsterDisk").join(&id).join("data");
    assert!(data.join("package.json").exists());
    // Asking again changes nothing either.
    assert_eq!(repaired(&world, &id).record.state, State::Conflict);
    assert_eq!(world.trashed.load(Ordering::Relaxed), 0);

    // The user picks the one on the SSD: the local one goes to the Trash.
    world.moves().keep(&id, Side::Ssd).unwrap();
    assert!(is_link(&folder) && folder.join("package.json").exists());
    assert_eq!(world.trashed.load(Ordering::Relaxed), 1);
    assert_eq!(status_state(&world, &id), State::Healthy);
}

fn status_state(world: &World, id: &str) -> State {
    status(world, id).record.state
}

#[test]
fn keeping_the_local_folder_leaves_the_ssd_alone() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let data = folder.canonicalize().unwrap();
    fs::remove_file(&folder).unwrap();
    let local = world.write("code/app/local", "x");
    assert_eq!(repaired(&world, &id).record.state, State::Conflict);
    world.moves().keep(&id, Side::Local).unwrap();
    assert!(local.exists() && data.join("package.json").exists());
    assert!(world.moves().records().unwrap().is_empty());
}

#[test]
fn another_mount_path_updates_the_link() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    world.ssd.unplug();
    let mount = world.base.join("SSD 1");
    world.ssd.plug_in(&mount);
    // Looking changes nothing.
    assert_eq!(status_state(&world, &id), State::NeedsRelink);
    assert!(folder.canonicalize().is_err());
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    assert!(folder.canonicalize().unwrap().starts_with(&mount));
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn a_foreign_link_is_not_replaced() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let other = world.write("other/x", "x").parent().unwrap().to_path_buf();
    fs::remove_file(&folder).unwrap();
    symlink(&other, &folder).unwrap();
    assert_eq!(repaired(&world, &id).record.state, State::Conflict);
    assert_eq!(fs::read_link(&folder).unwrap(), other);
}

#[test]
fn a_missing_link_is_made_again() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    fs::remove_file(&folder).unwrap();
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    assert!(folder.join("package.json").exists());
}

#[test]
fn a_copy_on_a_new_drive_is_found_by_its_id_file() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let new = Image::new(&world.base, "New", 200);
    copy(&world.ssd.mount.join("HamsterDisk"), &new.mount.join("HamsterDisk"));
    world.ssd.unplug();
    let status = repaired(&world, &id);
    assert_eq!(status.record.state, State::Healthy);
    assert_eq!(status.record.volume_name, "New");
    assert!(folder.canonicalize().unwrap().starts_with(&new.mount));
    world.others.push(new);
}

#[test]
fn two_copies_of_a_project_are_a_question() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    for name in ["One", "Two"] {
        let new = Image::new(&world.base, name, 200);
        copy(&world.ssd.mount.join("HamsterDisk"), &new.mount.join("HamsterDisk"));
        world.others.push(new);
    }
    world.ssd.unplug();
    let status = repaired(&world, &id);
    assert_eq!(status.record.state, State::NeedsRelink);
    assert_eq!(status.candidates.len(), 2);
    assert!(folder.canonicalize().is_err());
    world.moves().locate(&id, &status.candidates[1].path, false).unwrap();
    assert!(folder.canonicalize().unwrap().starts_with(&status.candidates[1].path));
}

#[test]
fn a_copy_without_an_id_file_is_found_by_what_is_in_it() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let new = Image::new(&world.base, "New", 200);
    let place = new.mount.join("From old drive/app");
    copy(&folder.canonicalize().unwrap(), &place);
    fs::write(place.join("src/1/1.ts"), "edited").unwrap();
    world.ssd.unplug();
    // Outside of the HamsterDisk folder, so the user has to pick it.
    assert_eq!(repaired(&world, &id).record.state, State::DriveMissing);
    let status = world.moves().locate(&id, &place, false).unwrap();
    assert_eq!(status.record.state, State::Healthy);
    assert_eq!(folder.canonicalize().unwrap(), place);
    // From now on that is its place.
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    world.others.push(new);
}

#[test]
fn the_wrong_folder_is_refused() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let wrong = world.ssd.mount.join("Holiday");
    fs::create_dir(&wrong).unwrap();
    fs::write(wrong.join("beach.jpg"), noise(50_000, 5)).unwrap();
    let link = fs::read_link(&folder).unwrap();
    let result = world.moves().locate(&id, &wrong, false);
    assert!(matches!(result, Err(MoveError::Doubtful { percent: 0..40 })), "{result:?}");
    assert_eq!(fs::read_link(&folder).unwrap(), link);
    // Not on a drive at all.
    let local = world.project("code/copy");
    assert!(matches!(world.moves().locate(&id, &local, true), Err(MoveError::Refused(_))));
}

#[test]
fn a_cache_works_without_its_drive() {
    let mut world = World::new();
    world.write(".gradle/caches/modules/x", noise(50_000, 1));
    let folder = world.home.join(".gradle/caches");
    let id = world.settle(&folder).move_id;
    let mount = world.ssd.mount.clone();
    world.ssd.unplug();
    assert_eq!(repaired(&world, &id).record.state, State::DriveMissing);
    world.moves().start_local(&id, false).unwrap();
    assert!(!is_link(&folder) && folder.is_dir());
    assert_eq!(status_state(&world, &id), State::TemporaryLocal);

    // Still empty, so it simply goes.
    world.ssd.plug_in(&mount);
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    assert_eq!(world.trashed.load(Ordering::Relaxed), 0);

    // Used meanwhile, so it goes to the Trash.
    world.ssd.unplug();
    world.moves().start_local(&id, false).unwrap();
    world.write(".gradle/caches/new", "x");
    world.ssd.plug_in(&mount);
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
    assert!(folder.join("modules/x").exists() && !folder.join("new").exists());
    assert_eq!(world.trashed.load(Ordering::Relaxed), 1);
}

#[test]
fn data_starts_empty_only_when_the_user_insists() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    let mount = world.ssd.mount.clone();
    assert!(matches!(world.moves().start_local(&id, true), Err(MoveError::Refused(_))));
    world.ssd.unplug();
    assert!(matches!(world.moves().start_local(&id, false), Err(MoveError::Refused(_))));
    assert!(is_link(&folder));
    world.moves().start_local(&id, true).unwrap();
    assert!(folder.is_dir() && !is_link(&folder));
    // The record is kept, so the old folder is not forgotten.
    assert_eq!(status_state(&world, &id), State::Lost);
    world.write("code/app/fresh", "x");
    world.ssd.plug_in(&mount);
    assert_eq!(repaired(&world, &id).record.state, State::Conflict);
    assert!(folder.join("fresh").exists());
}

#[test]
fn a_folder_deleted_from_its_drive_is_lost() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    fs::remove_dir_all(world.ssd.mount.join("HamsterDisk").join(&id)).unwrap();
    assert_eq!(repaired(&world, &id).record.state, State::Lost);
    assert!(is_link(&folder));
}

#[test]
fn a_link_is_not_changed_while_the_folder_is_in_use() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    world.ssd.unplug();
    let mount = world.base.join("SSD 1");
    world.ssd.plug_in(&mount);
    let open = fs::File::open(mount.join("HamsterDisk").join(&id).join("data/package.json")).unwrap();
    let status = repaired(&world, &id);
    assert_eq!(status.record.state, State::NeedsRelink);
    assert!(status.used_by.is_some());
    drop(open);
    assert_eq!(repaired(&world, &id).record.state, State::Healthy);
}

#[test]
fn a_moved_folder_can_not_come_back_without_its_drive() {
    let world = World::new();
    let folder = world.project("code/app");
    let id = world.settle(&folder).move_id;
    world.ssd.unplug();
    let result = world.moves().fetch(&id, &CancelToken::default(), &mut |_| {});
    assert!(matches!(result, Err(MoveError::DriveGone(_))), "{result:?}");
    assert!(is_link(&folder));
}
