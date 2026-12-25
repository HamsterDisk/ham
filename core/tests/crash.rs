//! The program is killed at every stage of a move. Afterwards nothing may be
//! lost, and the move can be finished or undone.
#![cfg(target_os = "macos")]

mod common;

use std::env;
use std::path::PathBuf;
use std::process::Command;

use common::*;
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::moves::{Stage, Step};

const STAGES: [Stage; 8] = [
    Stage::Preparing,
    Stage::Copying,
    Stage::Verifying,
    Stage::Rechecking,
    Stage::Recorded,
    Stage::Switching,
    Stage::Switched,
    Stage::Finished,
];

/// Not a test of its own: the ones below run it as a separate program, which
/// dies without any cleaning up.
#[test]
#[ignore = "run by the other tests"]
fn dies_at_a_stage() {
    let get = |name: &str| env::var(name).unwrap();
    let moves =
        moves_in(&PathBuf::from(get("BASE")), &PathBuf::from(get("HOME_ON_IMAGE")), Default::default());
    let stage = STAGES[get("STAGE").parse::<usize>().unwrap()];
    let mut die = |progress: hamsterdisk_core::moves::Progress| {
        // In the middle of the copy, not at its start.
        if progress.stage == stage && (stage != Stage::Copying || progress.done > 0) {
            std::process::abort();
        }
    };
    let cancel = CancelToken::default();
    if let Ok(id) = env::var("FETCH") {
        moves.fetch(&id, &cancel, &mut die).unwrap();
    } else {
        let plan = moves.plan(&PathBuf::from(get("FOLDER")), &PathBuf::from(get("DRIVE")), &cancel).unwrap();
        moves.stash(&plan, &cancel, &mut die).unwrap();
    }
}

fn die_at(world: &World, number: usize, configure: impl FnOnce(&mut Command)) {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", "dies_at_a_stage", "--ignored"])
        .env("BASE", &world.base)
        .env("HOME_ON_IMAGE", &world.home)
        .env("STAGE", number.to_string());
    configure(&mut command);
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success() && !text.contains("panicked"), "stage {number}: {text}");
}

#[test]
fn killed_at_every_stage_of_a_move() {
    let world = World::new();
    for (number, stage) in STAGES.iter().enumerate() {
        let folder = world.project(&format!("code/app{number}"));
        let before = contents(&folder);
        die_at(&world, number, |command| {
            command.env("FOLDER", &folder).env("DRIVE", &world.ssd.mount);
        });
        // Even before anything is repaired, the folder works and is complete.
        assert_eq!(contents(&folder), before, "{stage:?}");

        let moves = world.moves();
        moves.repair().unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
        let records = moves.records().unwrap();
        let Some(record) = records.iter().find(|record| record.original_path == folder) else {
            assert_eq!(*stage, Stage::Preparing);
            continue;
        };
        let id = &record.move_id;
        if record.step == Step::Copying {
            assert!(!is_link(&folder), "{stage:?}");
            if number % 2 == 0 {
                moves.discard(id).unwrap();
                assert!(!world.ssd.mount.join("HamsterDisk").join(id).exists());
                assert_eq!(contents(&folder), before, "{stage:?}");
                continue;
            }
            moves.resume(id, &CancelToken::default(), &mut |_| {}).unwrap();
        }
        assert!(is_link(&folder), "{stage:?}");
        assert_eq!(contents(&folder), before, "{stage:?}");
        moves.confirm(id).unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
        moves.fetch(id, &CancelToken::default(), &mut |_| {}).unwrap();
        moves.confirm(id).unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
    }
    // No leftovers next to the folders.
    let names = std::fs::read_dir(world.home.join("code")).unwrap();
    assert_eq!(names.count(), STAGES.len());
}

#[test]
fn killed_at_every_stage_of_the_way_back() {
    let world = World::new();
    for (number, stage) in STAGES.iter().enumerate() {
        let folder = world.project(&format!("code/app{number}"));
        let before = contents(&folder);
        let id = world.settle(&folder).move_id;
        die_at(&world, number, |command| {
            command.env("FETCH", &id);
        });
        assert_eq!(contents(&folder), before, "{stage:?}");
        let moves = world.moves();
        moves.repair().unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
        if world.record(&id).step != Step::MovedBack {
            assert!(is_link(&folder), "{stage:?}");
            if number % 2 == 0 && world.record(&id).step == Step::CopyingBack {
                moves.discard(&id).unwrap();
                assert_eq!(world.record(&id).step, Step::Settled);
            }
            moves.fetch(&id, &CancelToken::default(), &mut |_| {}).unwrap();
        }
        assert!(!is_link(&folder), "{stage:?}");
        moves.confirm(&id).unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
    }
    let names = std::fs::read_dir(world.home.join("code")).unwrap();
    assert_eq!(names.count(), STAGES.len());
}

#[test]
fn killed_while_the_backup_comes_back() {
    let world = World::new();
    for (number, stage) in STAGES.iter().enumerate().skip(5) {
        let folder = world.project(&format!("code/app{number}"));
        let before = contents(&folder);
        let id = world.stash(&folder).move_id;
        die_at(&world, number, |command| {
            command.env("FETCH", &id);
        });
        assert_eq!(contents(&folder), before, "{stage:?}");
        let moves = world.moves();
        moves.repair().unwrap();
        if world.record(&id).step == Step::Moved {
            assert!(is_link(&folder), "{stage:?}");
            moves.fetch(&id, &CancelToken::default(), &mut |_| {}).unwrap();
        }
        assert!(!is_link(&folder), "{stage:?}");
        moves.confirm(&id).unwrap();
        assert_eq!(contents(&folder), before, "{stage:?}");
    }
    assert_eq!(std::fs::read_dir(world.home.join("code")).unwrap().count(), 3);
}
