//! Moving folders between temporary disk images, and back.
#![cfg(target_os = "macos")]

mod common;

use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::process::Command;
use std::sync::atomic::Ordering;

use common::*;
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::moves::{Kind, Method, MoveError, Stage, State, Step};

#[test]
fn a_folder_moves_and_keeps_working_from_its_old_place() {
    let world = World::new();
    let project = world.project("code/app");
    let before = contents(&project);
    let moves = world.moves();
    let plan = moves.plan(&project, &world.ssd.mount, &CancelToken::default()).unwrap();
    assert_eq!((plan.kind, plan.method), (Kind::Project, Method::Symlink));
    assert_eq!(plan.files, 605);
    assert!(plan.size_bytes >= 12_000_000);
    // A preview changes nothing.
    assert!(!is_link(&project) && !world.ssd.mount.join("HamsterDisk").exists());

    let (seen, mut record) = recorder();
    let moved = moves.stash(&plan, &CancelToken::default(), &mut record).unwrap();
    assert_eq!((moved.state, moved.step), (State::Healthy, Step::Moved));
    assert!(is_link(&project));
    let real = project.canonicalize().unwrap();
    assert_eq!(real, world.ssd.mount.join("HamsterDisk").join(&moved.move_id).join("data"));
    assert_eq!(contents(&project), before);

    // The original is still here, until the user confirms.
    let backup = project.with_file_name(format!("app.backup-{}", moved.move_id));
    assert_eq!(contents(&backup), before);
    let id_file = fs::read(real.with_file_name("move.json")).unwrap();
    let id_file: serde_json::Value = serde_json::from_slice(&id_file).unwrap();
    assert_eq!(id_file["move_id"], moved.move_id);
    assert!(id_file.get("bookmark").is_none());

    // Progress is real: it never runs backwards within a stage, and says "done"
    // only after everything was checked.
    let seen = seen.lock().unwrap();
    for pair in seen.windows(2) {
        assert!(pair[0].stage <= pair[1].stage, "{pair:?}");
        assert!(pair[0].stage != pair[1].stage || pair[0].done <= pair[1].done, "{pair:?}");
    }
    let last = |stage| seen.iter().rfind(|progress| progress.stage == stage).unwrap();
    assert_eq!(last(Stage::Copying).done, last(Stage::Copying).total);
    assert_eq!(last(Stage::Verifying).done, last(Stage::Verifying).total);
    assert_eq!(seen.last().unwrap().stage, Stage::Finished);
    let named = seen.iter().filter(|progress| !progress.file.is_empty());
    assert!(named.clone().count() > 0);
    for progress in named {
        let known = [".bin", ".ts", "package.json"].iter().any(|end| progress.file.ends_with(end));
        assert!(known, "{}", progress.file);
    }
    drop(seen);

    let freed = moves.confirm(&moved.move_id).unwrap();
    assert!(freed >= 12_000_000);
    assert!(!backup.exists());
    assert_eq!(contents(&project), before);
    assert_eq!(world.record(&moved.move_id).step, Step::Settled);
    assert!(moves.confirm(&moved.move_id).is_err());
}

#[test]
fn keeps_permissions_dates_attributes_and_links() {
    let world = World::new();
    let folder = world.home.join("Movies/cut");
    let film = world.write("Movies/cut/film", noise(300_000, 1));
    let tool = world.write("Movies/cut/tool.sh", "#!/bin/sh\n");
    let locked = world.write("Movies/cut/readonly/file", "x");
    fs::hard_link(&film, folder.join("same film")).unwrap();
    symlink("film", folder.join("link")).unwrap();
    symlink("/no/such/place", folder.join("dangling")).unwrap();
    // A sparse file: 20 MB long, with hardly anything in it.
    let sparse = File::create(folder.join("sparse")).unwrap();
    sparse.set_len(20_000_000).unwrap();
    drop(sparse);
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o751)).unwrap();
    run(Command::new("xattr").args(["-w", "user.note", "hello"]).arg(&film));
    run(Command::new("chmod").args(["+a", "everyone deny delete"]).arg(&film));
    run(Command::new("touch").args(["-t", "202001020304.05"]).arg(&film));
    run(Command::new("touch").args(["-h", "-t", "202001020304.05"]).arg(folder.join("link")));
    run(Command::new("chflags").arg("uchg").arg(&tool));
    fs::set_permissions(locked.parent().unwrap(), fs::Permissions::from_mode(0o555)).unwrap();
    run(Command::new("touch").args(["-t", "202102030405.06"]).arg(&folder));
    let look = |path: &std::path::Path| {
        let meta = path.symlink_metadata().unwrap();
        (meta.mode(), meta.mtime(), meta.mtime_nsec(), meta.size(), meta.created().unwrap())
    };
    let names = ["film", "tool.sh", "readonly", "readonly/file", "link", "sparse"];
    let before: Vec<_> = names.iter().map(|name| look(&folder.join(name))).collect();
    let folder_before = folder.metadata().unwrap().mtime();

    let moved = world.stash(&folder);
    let real = folder.canonicalize().unwrap();
    for (name, before) in names.iter().zip(&before) {
        assert_eq!(&look(&real.join(name)), before, "{name}");
    }
    assert_eq!(real.metadata().unwrap().mtime(), folder_before);
    let output = |program: &str, args: &[&str]| {
        let output = Command::new(program).args(args).arg(real.join("film")).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(output("xattr", &["-p", "user.note"]).trim(), "hello");
    assert!(output("ls", &["-le"]).contains("everyone deny delete"));
    let ino = |name: &str| real.join(name).metadata().unwrap().ino();
    assert_eq!(ino("film"), ino("same film"));
    assert!(real.join("sparse").metadata().unwrap().blocks() * 512 < 1_000_000);

    // The locked and read-only parts don't get in the way of removing the backup.
    world.moves().confirm(&moved.move_id).unwrap();
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn never_touch_folders_are_refused_through_links_too() {
    let world = World::new();
    world.write(".ssh/id", "key");
    world.write("code/x", "x");
    symlink(world.home.join(".ssh"), world.home.join("code/innocent")).unwrap();
    for target in [".ssh", "code/innocent", "code/../.ssh"] {
        let refused = world.try_stash(&world.home.join(target));
        assert!(matches!(refused, Err(MoveError::Refused(_))), "{target}: {refused:?}");
    }
    // Also when it is somewhere inside.
    world.write("Pictures/old/Photos.photoslibrary/database/x", "x");
    let refused = world.try_stash(&world.home.join("Pictures/old"));
    assert!(matches!(refused, Err(MoveError::Refused(_))), "{refused:?}");
    assert!(world.home.join(".ssh/id").exists() && !world.ssd.mount.join("HamsterDisk").exists());
}

#[test]
fn only_tested_kinds_of_folders_move() {
    let world = World::new();
    for path in [
        "Documents/x",
        "Library/Application Support/Some App/part/x",
        "Library/Application Support/com.apple.wallpaper/x",
        "Library/Application Support/MobileSync/Backup/x",
        "Library/Application Support/HamsterDisk/x",
        "Library/Application Support/Steam/steamapps/x",
        "Library/Application Support/Dropbox/x",
        "Library/Application Support/Google/DriveFS/x",
        "Library/Containers/org.example.app/x",
        "Library/Caches/x",
        ".config/x",
        "Applications/Tool.app/Contents/x",
        ".docker/x",
        ".ollama/models/blobs/x",
        "Library/Developer/Xcode/DerivedData/App/x",
        "web/package.json",
        "web/node_modules/a/x",
        "repo/.git/HEAD",
        "repo/docs/x",
        "Drop/.dropbox",
        "Drop/work/x",
    ] {
        world.write(path, "x");
    }
    for refused in [
        "",
        "Documents",
        "Library",
        "Library/Application Support",
        "Library/Application Support/Some App/part",
        "Library/Application Support/com.apple.wallpaper",
        "Library/Application Support/MobileSync",
        "Library/Application Support/MobileSync/Backup",
        "Library/Application Support/HamsterDisk",
        "Library/Application Support/Steam",
        "Library/Application Support/Steam/steamapps",
        "Library/Application Support/Dropbox",
        "Library/Application Support/Google",
        "Library/Containers/org.example.app",
        "Library/Caches",
        ".config",
        "Applications/Tool.app",
        ".docker",
        ".ollama",
        ".ollama/models",
        "Library/Developer/Xcode/DerivedData",
        "web/node_modules",
        "repo/docs",
        "Drop",
        "Drop/work",
        "web/package.json",
        "missing",
    ] {
        let result = world.moves().plan(&world.home.join(refused), &world.ssd.mount, &CancelToken::default());
        assert!(matches!(result, Err(MoveError::Refused(_))), "{refused}: {result:?}");
    }
    world.write("Documents/letters/x", "x");
    world.write(".gradle/caches/x", "x");
    world.write(".cache/huggingface/hub/x", "x");
    world.write("Library/Caches/Homebrew/x", "x");
    world.write("Library/Caches/org.example.app/x", "x");
    for (path, kind) in [
        ("Library/Application Support/Some App", Kind::Data),
        ("Library/Caches/Homebrew", Kind::Cache),
        ("Library/Caches/org.example.app", Kind::Data),
        ("Documents/letters", Kind::Data),
        ("web", Kind::Project),
        ("repo", Kind::Project),
        (".gradle/caches", Kind::Cache),
        (".cache/huggingface", Kind::Data),
    ] {
        let plan = world.moves().plan(&world.home.join(path), &world.ssd.mount, &CancelToken::default());
        assert_eq!(plan.unwrap().kind, kind, "{path}");
    }
}

#[test]
fn needs_a_suitable_drive_with_room() {
    let mut world = World::new();
    let folder = world.write("Movies/big/film", noise(30_000_000, 3)).parent().unwrap().to_path_buf();
    let moves = world.moves();
    let plan = |drive: &std::path::Path| moves.plan(&folder, drive, &CancelToken::default());
    // The disk it is already on.
    assert!(matches!(plan(&world.system.mount), Err(MoveError::Refused(_))));
    // Not a drive.
    assert!(matches!(plan(&world.base), Err(MoveError::Refused(_))));
    let small = Image::new(&world.base, "Small", 31);
    assert!(matches!(plan(&small.mount), Err(MoveError::NoSpace { .. })), "{:?}", plan(&small.mount));
    world.others.push(small);
    let drives = moves.drives().unwrap();
    let names: Vec<_> = drives.iter().map(|drive| drive.name.as_str()).collect();
    assert_eq!(names, ["SSD", "Small"]);
}

#[test]
fn a_folder_in_use_stays() {
    let world = World::new();
    let folder = world.project("code/app");
    let moves = world.moves();
    let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
    let open = File::open(folder.join("package.json")).unwrap();
    assert!(matches!(world.try_stash(&folder), Err(MoveError::InUse(_))));
    drop(open);

    // Opened while the copy was being made.
    let mut open = None;
    let result = moves.stash(&plan, &CancelToken::default(), &mut |progress| {
        if progress.stage == Stage::Verifying {
            open.get_or_insert_with(|| File::open(folder.join("package.json")).unwrap());
        }
    });
    assert!(matches!(result, Err(MoveError::InUse(_))), "{result:?}");
    assert!(!is_link(&folder));
    drop(open);
    // The finished copy is not thrown away.
    let id = &moves.records().unwrap()[0].move_id;
    let moved = moves.resume(id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(moved.step, Step::Moved);
}

#[test]
fn changes_during_the_copy_are_copied_too() {
    let world = World::new();
    let folder = world.project("code/app");
    let moves = world.moves();
    let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
    let mut changed = false;
    let stash = moves.stash(&plan, &CancelToken::default(), &mut |progress| {
        if progress.stage == Stage::Verifying && !changed {
            changed = true;
            fs::write(folder.join("new"), "new").unwrap();
            fs::write(folder.join("src/1/1.ts"), "edited").unwrap();
            fs::remove_file(folder.join("src/2/2.ts")).unwrap();
            // Same length and date, other contents.
            let sly = folder.join("src/3/3.ts");
            let time = sly.metadata().unwrap().modified().unwrap();
            let text = fs::read_to_string(&sly).unwrap().replace("const", "CONST");
            fs::write(&sly, text).unwrap();
            File::options().write(true).open(&sly).unwrap().set_modified(time).unwrap();
        }
    });
    let moved = stash.unwrap();
    let backup = folder.with_file_name(format!("app.backup-{}", moved.move_id));
    assert_eq!(contents(&folder), contents(&backup));
    assert_eq!(fs::read(folder.join("new")).unwrap(), b"new");
    assert!(!folder.join("src/2/2.ts").exists());
}

#[test]
fn a_folder_that_never_stops_changing_is_not_moved() {
    let world = World::new();
    let folder = world.project("code/app");
    let moves = world.moves();
    let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
    let mut count = 0;
    let result = moves.stash(&plan, &CancelToken::default(), &mut |_| {
        count += 1;
        fs::write(folder.join("log"), format!("{count}")).unwrap();
    });
    assert!(matches!(result, Err(MoveError::KeepsChanging)), "{result:?}");
    assert!(!is_link(&folder));
}

#[test]
fn cancelling_leaves_the_original_and_puts_the_copy_in_the_trash() {
    let world = World::new();
    let folder = world.project("code/app");
    let before = contents(&folder);
    let moves = world.moves();
    for stage in [Stage::Copying, Stage::Verifying] {
        let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
        let cancel = CancelToken::default();
        let result = moves.stash(&plan, &cancel, &mut |progress| {
            if progress.stage == stage {
                cancel.cancel();
            }
        });
        assert!(matches!(result, Err(MoveError::Cancelled)), "{result:?}");
        assert_eq!(contents(&folder), before);
        assert!(moves.records().unwrap().is_empty());
        assert_eq!(fs::read_dir(world.ssd.mount.join("HamsterDisk")).unwrap().count(), 0);
    }
    assert_eq!(world.trashed.load(Ordering::Relaxed), 2);
}

#[test]
fn unplugged_during_the_copy() {
    let mut world = World::new();
    let folder = world.project("code/app");
    let before = contents(&folder);
    let moves = world.moves();
    let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
    let mut out = false;
    let result = moves.stash(&plan, &CancelToken::default(), &mut |progress| {
        if progress.stage == Stage::Copying && progress.done > 0 && !out {
            out = true;
            world.ssd.unplug();
        }
    });
    assert!(out);
    assert!(matches!(result, Err(MoveError::DriveGone(_))), "{result:?}");
    assert_eq!(contents(&folder), before);
    let record = moves.records().unwrap().remove(0);
    assert_eq!((record.state, record.step), (State::Moving, Step::Copying));

    // Plugged in again, it can go on.
    let mount = world.ssd.mount.clone();
    world.ssd.plug_in(&mount);
    let moved = moves.resume(&record.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(moved.step, Step::Moved);
    assert_eq!(contents(&folder), before);
}

#[test]
fn moves_back_with_the_edits() {
    let world = World::new();
    let folder = world.project("code/app");
    let moved = world.settle(&folder);
    fs::write(folder.join("src/1/1.ts"), "edited on the SSD").unwrap();
    let edited = contents(&folder);
    let moves = world.moves();
    let back = moves.fetch(&moved.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(back.step, Step::MovedBack);
    assert!(!is_link(&folder));
    assert_eq!(contents(&folder), edited);
    // The copy on the SSD is now the backup.
    let copy = world.ssd.mount.join("HamsterDisk").join(&moved.move_id);
    assert_eq!(contents(&copy.join("data")), edited);
    moves.confirm(&moved.move_id).unwrap();
    assert!(!copy.exists());
    assert!(moves.records().unwrap().is_empty());
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn moving_back_before_confirming_uses_the_backup() {
    let world = World::new();
    let folder = world.project("code/app");
    let inode = folder.metadata().unwrap().ino();
    let moved = world.stash(&folder);
    let moves = world.moves();
    moves.fetch(&moved.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    // The very same folder as before.
    assert_eq!(folder.metadata().unwrap().ino(), inode);
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn moving_back_after_edits_ignores_the_old_backup() {
    let world = World::new();
    let folder = world.project("code/app");
    let moved = world.stash(&folder);
    fs::write(folder.join("src/1/1.ts"), "edited on the SSD").unwrap();
    let moves = world.moves();
    moves.fetch(&moved.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(folder.join("src/1/1.ts")).unwrap(), b"edited on the SSD");
    moves.confirm(&moved.move_id).unwrap();
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn the_backup_is_only_deleted_while_the_moved_folder_is_there() {
    let world = World::new();
    let folder = world.project("code/app");
    let moved = world.stash(&folder);
    let backup = folder.with_file_name(format!("app.backup-{}", moved.move_id));
    let moves = world.moves();
    // Something was changed in the backup by mistake.
    fs::write(backup.join("extra"), "x").unwrap();
    assert!(matches!(moves.confirm(&moved.move_id), Err(MoveError::Refused(_))));
    fs::remove_file(backup.join("extra")).unwrap();
    world.ssd.unplug();
    assert!(matches!(moves.confirm(&moved.move_id), Err(MoveError::DriveGone(_))));
    assert!(backup.join("package.json").exists());
}

#[test]
fn after_a_return_nothing_is_deleted_that_exists_only_once() {
    let world = World::new();
    let folder = world.project("code/app");
    let moved = world.stash(&folder);
    let backup = folder.with_file_name(format!("app.backup-{}", moved.move_id));
    let copy = world.ssd.mount.join("HamsterDisk").join(&moved.move_id).join("data");
    let moves = world.moves();
    // A program that still had the original open wrote into it.
    fs::write(backup.join("only-here"), "x").unwrap();
    moves.fetch(&moved.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert!(!folder.join("only-here").exists());
    assert!(matches!(moves.confirm(&moved.move_id), Err(MoveError::Refused(_))));
    assert!(backup.join("only-here").exists() && copy.exists());
    fs::remove_file(backup.join("only-here")).unwrap();

    // Another folder took the place of the one that came back.
    let aside = folder.with_file_name("aside");
    fs::rename(&folder, &aside).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(matches!(moves.confirm(&moved.move_id), Err(MoveError::Refused(_))));
    assert!(backup.exists() && copy.exists());

    fs::remove_dir(&folder).unwrap();
    fs::rename(&aside, &folder).unwrap();
    moves.confirm(&moved.move_id).unwrap();
    assert!(folder.join("package.json").exists() && !backup.exists() && !copy.exists());
}

#[test]
fn a_moved_folder_or_one_around_it_can_not_move_again() {
    let world = World::new();
    world.write("Movies/trip/other/x", "x");
    let film = world.write("Movies/trip/film/x", "x").parent().unwrap().to_path_buf();
    world.stash(&film);
    for path in ["Movies/trip/film", "Movies/trip"] {
        let result = world.try_stash(&world.home.join(path));
        assert!(matches!(result, Err(MoveError::Refused(_))), "{path}: {result:?}");
    }
}

#[test]
fn links_that_would_break_are_mentioned() {
    let world = World::new();
    world.write("code/shared/x", "x");
    world.write("code/app/package.json", "{}");
    world.write("code/app/a/x", "x");
    symlink("../../shared", world.home.join("code/app/a/shared")).unwrap();
    symlink("../a/x", world.home.join("code/app/a/fine")).unwrap();
    let plan = world.moves().plan(&world.home.join("code/app"), &world.ssd.mount, &CancelToken::default());
    assert_eq!(plan.unwrap().outside_links, [std::path::Path::new("a/shared")]);
}

#[test]
fn the_npm_cache_uses_npms_own_setting() {
    let mut world = World::new();
    world.write(".npm/_cacache/x", "x");
    let settings = world.write(".npmrc", "//registry.example.com/:_authToken=secret\nfund=false\n");
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    let before = fs::read(&settings).unwrap();
    let cache = world.home.join(".npm");
    let moved = world.stash(&cache);
    assert_eq!((moved.kind, moved.method), (Kind::Cache, Method::ToolSetting));
    // No link: npm itself knows the new place.
    assert!(cache.symlink_metadata().is_err());
    let text = fs::read_to_string(&settings).unwrap();
    let place = world.ssd.mount.join("HamsterDisk").join(&moved.move_id).join("data");
    assert!(text.starts_with("//registry.example.com/:_authToken=secret\nfund=false\n"));
    assert!(text.contains(&format!("cache={}", place.display())), "{text}");
    assert_eq!(settings.metadata().unwrap().mode() & 0o777, 0o600);

    // On another mount path the setting follows.
    world.ssd.unplug();
    let mount = world.base.join("Other place");
    world.ssd.plug_in(&mount);
    world.moves().repair().unwrap();
    assert!(fs::read_to_string(&settings).unwrap().contains("Other place/HamsterDisk"));

    world.moves().fetch(&moved.move_id, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(&settings).unwrap(), before);
    assert!(cache.join("_cacache/x").exists());
}

#[test]
fn only_one_move_runs_at_a_time() {
    let world = World::new();
    let folder = world.project("code/app");
    world.write("Movies/x/x", "x");
    let moves = world.moves();
    let plan = moves.plan(&folder, &world.ssd.mount, &CancelToken::default()).unwrap();
    let mut second = None;
    let result = moves.stash(&plan, &CancelToken::default(), &mut |progress| {
        if progress.stage == Stage::Copying && second.is_none() {
            second = Some(world.try_stash(&world.home.join("Movies/x")));
        }
    });
    result.unwrap();
    assert!(matches!(second, Some(Err(MoveError::Busy))), "{second:?}");
}

#[test]
fn folders_of_apps_are_found_apart_from_the_others() {
    let world = World::new();
    world.write("Movies/Footage/a.mov", noise(3_000_000, 1));
    world.write("Library/Application Support/Editor/data", noise(4_000_000, 2));
    world.write("Library/Application Support/Steam/steamapps/game", noise(5_000_000, 3));
    world.write("Library/Application Support/com.apple.wallpaper/film", noise(6_000_000, 4));
    world.write("Library/Containers/org.example.app/x", noise(6_000_000, 5));
    world.write("Library/Caches/Homebrew/x", noise(2_000_000, 6));
    world.write("Library/Caches/tiny/x", "small");
    let moves = world.moves();
    let options = hamsterdisk_core::ScanOptions::new(&world.home);
    let look = |root: &std::path::Path| {
        let scan = hamsterdisk_core::scan(root, &options, &CancelToken::default(), &mut |_| {}).unwrap();
        let view = hamsterdisk_core::ViewOptions::default();
        let name = |id| scan.view(id, &view).unwrap().name;
        let here: Vec<_> = moves.movable(&scan, 1_000_000, 10).unwrap().into_iter().map(name).collect();
        let library = moves.movable_in_library(&scan, 1_000_000, 10).unwrap();
        (here, library.into_iter().map(|found| (name(found.id), found.instead.is_some())).collect::<Vec<_>>())
    };
    let app = |name: &str, own| (name.to_owned(), own);
    let expected = vec![app("Steam", true), app("Editor", false), app("Homebrew", false)];
    assert_eq!(look(&world.home), (vec!["Footage".to_owned()], expected.clone()));
    // Also from above the home folder, and from inside the Library.
    assert_eq!(look(world.home.parent().unwrap()).1, expected);
    assert_eq!(look(&world.home.join("Library/Caches")), (vec![], vec![app("Homebrew", false)]));
}

#[test]
fn a_link_that_an_app_replaced_is_noticed() {
    let world = World::new();
    let data = world.write("Library/Application Support/Editor/data", "old").parent().unwrap().to_path_buf();
    let cache = world.write("Library/Caches/Homebrew/x", "old").parent().unwrap().to_path_buf();
    let moves = world.moves();
    for folder in [&data, &cache] {
        let moved = world.stash(folder);
        moves.confirm(&moved.move_id).unwrap();
        // What some apps do: throw the link away and make a folder.
        fs::remove_file(folder).unwrap();
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("new"), "new").unwrap();
    }
    let states: Vec<_> = moves.repair().unwrap();
    let of = |folder: &std::path::Path| {
        states.iter().find(|status| status.record.original_path == folder).unwrap().record.state
    };
    // Data is for the user to decide, and both folders stay as they are.
    assert_eq!(of(&data), State::Conflict);
    assert_eq!(fs::read_to_string(data.join("new")).unwrap(), "new");
    // A cache can be made again, so the one on the drive goes on.
    assert_eq!(of(&cache), State::Healthy);
    assert!(is_link(&cache) && cache.join("x").exists());
}

#[test]
fn the_biggest_folders_that_can_move_are_found_wherever_they_are() {
    let world = World::new();
    world.write("Movies/Footage/a.mov", noise(3_000_000, 1));
    world.write("Movies/Clips/b.mov", noise(2_000_000, 2));
    world.write("Library/Mail/mail", noise(5_000_000, 3));
    world.write("Documents/tiny/note", "small");
    let project = world.project("game");
    let moves = world.moves();
    let find = || {
        let scan = hamsterdisk_core::scan(
            &world.home,
            &hamsterdisk_core::ScanOptions::new(&world.home),
            &CancelToken::default(),
            &mut |_| {},
        )
        .unwrap();
        let options = hamsterdisk_core::ViewOptions::default();
        let ids = moves.movable(&scan, 1_000_000, 10).unwrap();
        ids.into_iter().map(|id| scan.view(id, &options).unwrap().name).collect::<Vec<_>>()
    };
    assert_eq!(find(), ["game", "Footage", "Clips"]);
    // What is moved already is not offered again, and neither is its original.
    world.stash(&project);
    assert_eq!(find(), ["Footage", "Clips"]);
}

#[test]
fn links_made_by_hand_are_listed_and_left_alone() {
    let world = World::new();
    let link = |path: &str| {
        let path = world.home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink("/Volumes/No Such Drive/data", &path).unwrap();
        path
    };
    let mine = link("Library/Application Support/Game/Cache");
    link("work/node_modules/tool");
    link(".tool/data");
    symlink("Library", world.home.join("Inside")).unwrap();
    let scan = || {
        let options = hamsterdisk_core::ScanOptions::new(&world.home);
        hamsterdisk_core::scan(&world.home, &options, &CancelToken::default(), &mut |_| {}).unwrap()
    };
    let links = world.moves().own_links(&scan()).unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!((&links[0].path, &*links[0].drive), (&mine, "No Such Drive"));
    assert_eq!(links[0].state, hamsterdisk_core::moves::LinkState::Away);
    assert!(is_link(&mine));
}

#[test]
fn a_known_big_part_of_an_app_moves_without_the_rest() {
    let world = World::new();
    let app = "Library/Application Support/EVE Online";
    let big =
        world.write(&format!("{app}/SharedCache/x"), noise(2_000_000, 1)).parent().unwrap().to_path_buf();
    let settings = world.write(&format!("{app}/Preferences"), "{}");
    let bottles = "Library/Application Support/CrossOver/Bottles";
    world.write(&format!("{bottles}/Game/x"), noise(1_500_000, 2));
    let options = hamsterdisk_core::ScanOptions::new(&world.home);
    let scan = hamsterdisk_core::scan(&world.home, &options, &CancelToken::default(), &mut |_| {}).unwrap();
    let found = world.moves().movable_in_library(&scan, 1_000_000, 10).unwrap();
    let view = hamsterdisk_core::ViewOptions::default();
    let names: Vec<_> =
        found.iter().map(|it| (scan.view(it.id, &view).unwrap().name, it.instead.is_some())).collect();
    assert_eq!(names, [("SharedCache".to_owned(), false), ("Bottles".to_owned(), true)]);
    world.stash(&big);
    assert!(is_link(&big) && !is_link(&settings));
    assert!(matches!(world.try_stash(&world.home.join(bottles)), Err(MoveError::Refused(_))));
}
