//! Uninstalling made-up apps in a made-up home folder on a disk image. Never real ones.
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{World, bundle, is_link};
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::clean::{history, put_back};
use hamsterdisk_core::moves::{Drive, State};
use hamsterdisk_core::uninstall::{FoundBy, Item, Plan, Report, UninstallError};

const ID: &str = "org.example.Notes";
const SUPPORT: &str = "Library/Application Support";

fn plan(world: &World, app: &Path) -> Plan {
    world.uninstaller().plan(app, &CancelToken::default()).unwrap()
}

fn found<'a>(plan: &'a Plan, path: &Path) -> Option<&'a Item> {
    plan.items.iter().find(|item| item.path == path)
}

fn stays(plan: &Plan, path: &Path) -> bool {
    plan.stays.iter().any(|item| item.path == path) && found(plan, path).is_none()
}

/// Uninstalls what is ticked from the start.
fn uninstall(world: &World, plan: &Plan) -> Report {
    uninstall_with(world, plan, |item| item.ticked)
}

fn uninstall_with(world: &World, plan: &Plan, choose: impl Fn(&Item) -> bool) -> Report {
    let chosen: Vec<usize> = (0..plan.items.len()).filter(|&index| choose(&plan.items[index])).collect();
    world.uninstaller().uninstall(plan, &chosen, &mut |_| {}).unwrap()
}

/// A folder of the app that lives on the drive now.
fn moved_data(world: &World) -> PathBuf {
    world.write("Notes/library.db", common::noise(200_000, 3));
    let folder = world.home.join("Notes");
    world.settle(&folder);
    // The list of kinds that can move has no app data yet, so put the moved one where such
    // data would be.
    let place = world.home.join(SUPPORT).join(ID).join("Library");
    world.replace_place(&folder, &place);
    place
}

#[test]
fn a_plan_lists_every_leftover_by_id_and_changes_nothing() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let files = [
        format!("{SUPPORT}/{ID}/data.db"),
        format!("Library/Caches/{ID}/x"),
        format!("Library/Caches/{ID}.ShipIt/x"),
        format!("Library/Logs/{ID}/x"),
        format!("Library/Preferences/{ID}.plist"),
        format!("Library/Preferences/ByHost/{ID}.0300C33C-2C91-4AFB-A2C1-736B8C33C8B9.plist"),
        format!("Library/HTTPStorages/{ID}/x"),
        format!("Library/HTTPStorages/{ID}.binarycookies"),
        format!("Library/WebKit/{ID}/x"),
        format!("Library/Saved Application State/{ID}.savedState/x"),
    ];
    for file in &files {
        world.write(file, "x");
    }
    world.write("Library/Preferences/org.example.Other.plist", "x");
    let before = common::contents(&world.system.mount.join("home"));
    let plan = plan(&world, &app);
    assert_eq!(plan.items[0].path, app);
    assert_eq!(plan.items.len(), files.len() + 1, "{:?}", plan.items);
    for item in &plan.items {
        assert!(item.ticked, "{}", item.path.display());
        assert!(!item.about.title.is_empty() && !item.about.effect.is_empty());
    }
    assert!(plan.items.iter().skip(1).all(|item| item.found_by == FoundBy::Id));
    assert_eq!(before, common::contents(&world.system.mount.join("home")));
    assert!(app.exists());
}

#[test]
fn matches_by_name_or_a_longer_id_start_without_a_tick() {
    let world = World::new();
    let app = world.app("Big Notes", ID);
    let by_name = ["Big Notes", "Example/Big Notes 2026.2", "Big/Notes"];
    for name in by_name {
        world.write(&format!("{SUPPORT}/{name}/data"), "x");
    }
    world.write(".bignotes/config", "x");
    world.write(&format!("Library/Preferences/{ID}.beta.plist"), "x");
    world.write(&format!("{SUPPORT}/Big Notes Reader/data"), "x");
    world.write(&format!("Library/Preferences/{ID}book.plist"), "x");
    let plan = plan(&world, &app);
    for name in by_name {
        let item = found(&plan, &world.home.join(SUPPORT).join(name)).expect(name);
        assert_eq!((item.found_by, item.ticked), (FoundBy::Name, false), "{name}");
    }
    assert!(!found(&plan, &world.home.join(".bignotes")).unwrap().ticked);
    let longer = found(&plan, &world.home.join(format!("Library/Preferences/{ID}.beta.plist"))).unwrap();
    assert_eq!((longer.found_by, longer.ticked), (FoundBy::StartOfId, false));
    assert_eq!(plan.items.len(), 6, "{:?}", plan.items);
}

#[test]
fn a_name_that_every_mac_has_is_no_match() {
    let world = World::new();
    let app = world.app("Local", ID);
    world.write(".local/share/x", "x");
    world.write(".config/git/x", "x");
    assert_eq!(plan(&world, &app).items.len(), 1);
    let ssh = world.app("SSH", "org.example.ssh");
    world.write(".ssh/id", "x");
    assert_eq!(plan(&world, &ssh).items.len(), 1);
}

#[test]
fn the_parts_of_an_app_have_ids_too() {
    let world = World::new();
    let app = world.app("Notes", ID);
    bundle(&app.join("Contents/Library/LoginItems/Helper.app"), "Helper", "org.example.Notes.Helper");
    // A part that many apps have says nothing about whose it is.
    bundle(&app.join("Contents/XPCServices/Updater.xpc"), "Updater", "org.updates.Everywhere");
    let mine = world.write("Library/Preferences/org.example.Notes.Helper.plist", "x");
    let shared = world.write("Library/Preferences/org.updates.Everywhere.plist", "x");
    let plan = plan(&world, &app);
    assert_eq!(found(&plan, &mine).unwrap().found_by, FoundBy::Id);
    assert!(found(&plan, &shared).is_none());
}

#[test]
fn what_another_installed_app_uses_is_skipped() {
    let world = World::new();
    let app = world.app("Notes", ID);
    world.app("Notes Pro", "org.example.Notes.Pro");
    bundle(&world.system.mount.join("Applications/Suite/Paint.app"), "Paint", "org.example.Paint");
    // The longer ID belongs to the other app.
    let pro = world.write("Library/Preferences/org.example.Notes.Pro.plist", "x");
    // A folder of the maker, with data of both.
    world.write(&format!("{SUPPORT}/Notes/org.example.Paint/x"), "x");
    let plan = plan(&world, &app);
    assert!(found(&plan, &pro).is_none());
    let shared = world.home.join(SUPPORT).join("Notes");
    assert!(stays(&plan, &shared), "{:?}", plan.items);
    assert!(plan.stays.iter().any(|item| item.reason.contains("Paint")));
}

#[test]
fn a_helper_in_the_data_of_the_app_is_not_another_app() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let data = world.home.join(SUPPORT).join("Notes");
    world.app_at(&data, "Notes Helper", &format!("{ID}.helper"));
    let settings = world.write(&format!("Library/Preferences/{ID}.helper.plist"), "x");
    let plan = plan(&world, &app);
    assert!(plan.stays.is_empty(), "{:?}", plan.stays);
    assert!(!found(&plan, &settings).unwrap().ticked);
    assert_eq!(found(&plan, &data).unwrap().note, None);
}

#[test]
fn a_second_copy_keeps_the_leftovers() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let copy = world.app_at(&world.home.join("Applications"), "Notes", ID);
    let settings = world.write(&format!("Library/Preferences/{ID}.plist"), "x");
    let first = plan(&world, &app);
    assert!(stays(&first, &settings));
    let report = uninstall(&world, &first);
    assert_eq!(report.clean.moved.len(), 1);
    assert!(settings.exists() && copy.exists() && !app.exists());
    // Now it is the last one.
    assert!(found(&plan(&world, &copy), &settings).unwrap().ticked);
}

#[test]
fn never_touch_folders_and_links_stay() {
    let world = World::new();
    let app = world.app("Notes", ID);
    world.write(&format!("Library/Group Containers/group.{ID}/x"), "x");
    world.write(&format!("Library/Group Containers/ABCDE12345.{ID}/x"), "x");
    // Photos in the app's data.
    world.write(&format!("{SUPPORT}/{ID}/My.photoslibrary/x"), "x");
    let letters = world.write("Documents/letter", "x");
    fs::create_dir_all(world.home.join("Library/Caches")).unwrap();
    symlink(world.home.join("Documents"), world.home.join("Library/Caches").join(ID)).unwrap();
    let plan = plan(&world, &app);
    assert_eq!(plan.items.len(), 1, "{:?}", plan.items);
    assert_eq!(plan.stays.len(), 4, "{:?}", plan.stays);
    uninstall_with(&world, &plan, |_| true);
    assert!(letters.exists());
    assert!(is_link(&world.home.join("Library/Caches").join(ID)));
}

#[test]
fn private_data_goes_only_if_it_is_picked_and_can_come_back() {
    let world = World::new();
    let app = world.app("Notes", ID);
    world.app("Paint", "org.example.Notes.paint");
    let file = world.write(&format!("Library/Containers/{ID}/Data/x"), common::noise(50_000, 1));
    let widget = world.write(&format!("Library/Containers/{ID}.widget/Data/x"), "x");
    let photos = world.write(&format!("Library/Containers/{ID}.photos/Data/My.photoslibrary/x"), "x");
    let other = world.write("Library/Containers/org.example.Notes.paint/Data/x", "x");
    let container = |id: &str| world.home.join("Library/Containers").join(id);
    let first = plan(&world, &app);
    for id in [ID, "org.example.Notes.widget", "org.example.Notes.photos"] {
        let item = found(&first, &container(id)).unwrap();
        assert!(item.is_private && !item.ticked && item.allocated == 0, "{item:?}");
    }
    assert!(found(&first, &container("org.example.Notes.paint")).is_none());

    // Not without a tick.
    let report = uninstall(&world, &first);
    assert!(report.clean.moved.len() == 1 && file.exists() && widget.exists());
    put_back(&world.home, Some(report.clean.id)).unwrap();

    let second = plan(&world, &app);
    let report = uninstall_with(&world, &second, |_| true);
    assert!(!file.exists() && !container(ID).exists() && !widget.exists());
    assert!(photos.exists() && other.exists());
    assert_eq!((report.clean.moved.len(), report.clean.kept.len()), (3, 1), "{:?}", report.clean);
    let moved = report.clean.moved.iter().find(|moved| moved.path == container(ID)).unwrap();
    assert!(moved.allocated >= 50_000);

    let undone = put_back(&world.home, Some(report.clean.id)).unwrap();
    assert_eq!(undone.kept.len(), 0, "{:?}", undone.kept);
    assert!(app.exists() && widget.exists());
    assert_eq!(fs::read(&file).unwrap(), common::noise(50_000, 1));
}

#[test]
fn uninstalling_moves_only_what_is_chosen_and_can_be_undone() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let settings = world.write(&format!("Library/Preferences/{ID}.plist"), "mine");
    let data = world.write(&format!("{SUPPORT}/{ID}/data"), "mine");
    let by_name = world.write(&format!("{SUPPORT}/Notes/data"), "maybe");
    let before = common::contents(&world.system.mount.join("Applications"));
    let report = uninstall(&world, &plan(&world, &app));
    assert_eq!((report.clean.moved.len(), report.clean.kept.len()), (3, 0), "{:?}", report.clean.kept);
    assert!(!app.exists() && !settings.exists() && !data.exists() && by_name.exists());

    let past = history(&world.home).unwrap();
    assert_eq!(past.last().unwrap().app.as_deref(), Some("Notes"));
    let undone = put_back(&world.home, Some(report.clean.id)).unwrap();
    assert_eq!(undone.kept.len(), 0);
    assert_eq!(fs::read(&settings).unwrap(), b"mine");
    assert_eq!(fs::read(&data).unwrap(), b"mine");
    assert_eq!(before, common::contents(&world.system.mount.join("Applications")));
}

#[test]
fn undoing_a_clean_without_its_number_leaves_uninstalls_alone() {
    let world = World::new();
    let app = world.app("Notes", ID);
    uninstall(&world, &plan(&world, &app));
    assert!(put_back(&world.home, None).is_err());
    assert!(!app.exists());
    let undone = world.uninstaller().undo_last().unwrap();
    assert!(app.exists() && undone.moved.len() == 1);
}

#[test]
fn what_changed_since_the_preview_is_kept() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let settings = world.write(&format!("Library/Preferences/{ID}.plist"), "x");
    let data = world.write(&format!("{SUPPORT}/{ID}/data"), "x");
    let plan = plan(&world, &app);
    // Replaced by another file, and taken over by an app installed meanwhile.
    fs::rename(&settings, world.home.join("old")).unwrap();
    fs::write(&settings, "new").unwrap();
    world.app("Other", "org.example.Other");
    world.write(&format!("{SUPPORT}/{ID}/org.example.Other/x"), "x");
    let report = uninstall(&world, &plan);
    assert_eq!((report.clean.moved.len(), report.clean.kept.len()), (1, 2));
    assert!(settings.exists() && data.exists());
}

#[test]
fn if_the_app_stays_so_does_its_data() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let settings = world.write(&format!("Library/Preferences/{ID}.plist"), "x");
    let plan = plan(&world, &app);
    // Replaced by a new version.
    fs::rename(&app, world.home.join("old.app")).unwrap();
    world.app("Notes", ID);
    let report = uninstall(&world, &plan);
    assert_eq!((report.clean.moved.len(), report.clean.kept.len()), (0, 2));
    assert!(app.exists() && settings.exists());
    // The preview has to include the app itself.
    let plan = self::plan(&world, &app);
    let settings_only = world.uninstaller().uninstall(&plan, &[1], &mut |_| {});
    assert!(matches!(settings_only, Err(UninstallError::Refused(_))));
}

#[test]
#[ignore = "run by the next test"]
fn runs_for_a_while() {
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[test]
fn a_running_app_is_not_uninstalled() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let program = app.join("Contents/MacOS/Notes");
    // Not a tool of macOS, which would refuse to run from here.
    fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    // Through a shell that ends at once: programs started by this one don't count.
    let start =
        format!("'{}' --ignored --exact runs_for_a_while >/dev/null 2>&1 & echo $!", program.display());
    let output = Command::new("/bin/sh").args(["-c", &start]).output().unwrap();
    let id = String::from_utf8(output.stdout).unwrap();
    let plan = plan(&world, &app);
    let refused = world.uninstaller().uninstall(&plan, &[0], &mut |_| {});
    assert!(Command::new("/bin/kill").arg(id.trim()).status().unwrap().success());
    assert!(plan.is_running);
    assert!(matches!(refused, Err(UninstallError::Running(_))));
    assert!(app.exists());
}

#[test]
fn finds_apps_by_name_id_or_path_and_leftovers_of_one_in_the_trash() {
    let world = World::new();
    let app = world.app("Big Notes", ID);
    let find = |wish: &str| world.uninstaller().find(wish).map(|app| app.path);
    for wish in ["Big Notes", "bignotes", "Big Notes.app", ID, app.to_str().unwrap()] {
        assert_eq!(find(wish).unwrap(), app, "{wish}");
    }
    let Err(UninstallError::Refused(text)) = find("Notes") else { panic!() };
    assert!(text.contains("Big Notes"), "{text}");
    assert!(find("/System/Applications/Calculator.app").is_err());
    assert!(find(world.home.to_str().unwrap()).is_err());

    let settings = world.write(&format!("Library/Preferences/{ID}.plist"), "x");
    fs::create_dir(world.home.join(".Trash")).unwrap();
    let trashed = world.home.join(".Trash/Big Notes.app");
    fs::rename(&app, &trashed).unwrap();
    assert_eq!(find("Big Notes").unwrap(), trashed);
    let plan = plan(&world, &trashed);
    assert_eq!(plan.items.len(), 1);
    assert_eq!(uninstall(&world, &plan).clean.moved.len(), 1);
    assert!(!settings.exists() && trashed.exists());
}

#[test]
fn a_login_item_that_starts_the_app_belongs_to_it() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let starts = |program: &Path| {
        format!(
            "<plist version=\"1.0\"><dict><key>Label</key><string>x</string><key>ProgramArguments</key>\
             <array><string>{}</string></array></dict></plist>",
            program.display()
        )
    };
    let mine = world.write("Library/LaunchAgents/start.plist", starts(&app.join("Contents/MacOS/Notes")));
    let other = world.write("Library/LaunchAgents/other.plist", starts(Path::new("/usr/bin/true")));
    let plan = plan(&world, &app);
    assert!(found(&plan, &mine).unwrap().ticked);
    assert!(found(&plan, &other).is_none());
}

#[test]
fn data_on_a_connected_drive_goes_too_and_comes_back() {
    let world = World::new();
    let app = world.app("Notes", ID);
    let place = moved_data(&world);
    let parent = place.parent().unwrap().to_path_buf();
    let plan = plan(&world, &app);
    let item = found(&plan, &place).unwrap();
    assert!(item.ticked && item.drive.as_ref().unwrap().connected && item.allocated >= 200_000);

    // The folder around it can't go without it.
    let report = uninstall_with(&world, &plan, |item| item.path != place);
    assert!(place.join("library.db").exists());
    assert!(report.clean.kept.iter().any(|item| item.path == parent), "{:?}", report.clean.kept);
    put_back(&world.home, Some(report.clean.id)).unwrap();

    let report = uninstall(&world, &self::plan(&world, &app));
    assert!(report.clean.kept.is_empty() && report.waiting.is_empty(), "{:?}", report.clean.kept);
    assert!(!parent.exists() && world.moves().records().unwrap().is_empty());
    let left = fs::read_dir(world.ssd.mount.join("HamsterDisk")).unwrap().count();
    assert_eq!(left, 0);

    // Also from another mount point.
    let undone = {
        let mut world = world;
        world.ssd.unplug();
        let away = put_back(&world.home, Some(report.clean.id)).unwrap();
        assert!(away.kept.iter().any(|item| item.reason.contains("SSD")), "{:?}", away.kept);
        let mount = world.base.join("Elsewhere");
        world.ssd.plug_in(&mount);
        put_back(&world.home, Some(report.clean.id)).unwrap();
        world
    };
    assert_eq!(fs::read(place.join("library.db")).unwrap().len(), 200_000);
    assert_eq!(undone.moves().repair().unwrap()[0].record.state, State::Healthy);
}

#[test]
fn data_on_an_absent_drive_waits_and_is_asked_about_when_it_returns() {
    let mut world = World::new();
    let app = world.app("Notes", ID);
    let place = moved_data(&world);
    world.ssd.unplug();
    let plan = plan(&world, &app);
    assert!(!found(&plan, &place).unwrap().drive.as_ref().unwrap().connected);
    let report = uninstall(&world, &plan);
    assert_eq!(report.waiting.len(), 1);
    assert!(!app.exists() && !is_link(&place));
    let waiting = world.moves().waiting().unwrap();
    assert_eq!((waiting[0].app.as_str(), &waiting[0].found_at), ("Notes", &None));

    let mount = world.base.join("Elsewhere");
    world.ssd.plug_in(&mount);
    // Repairing links must not bring it back, and nothing goes without a yes.
    assert!(world.moves().repair().unwrap().is_empty());
    assert!(!is_link(&place));
    let waiting = world.moves().waiting().unwrap();
    let data = waiting[0].found_at.clone().unwrap();
    assert!(data.join("library.db").exists());

    let finished = world.uninstaller().finish(&waiting[0].record.move_id).unwrap();
    assert_eq!(finished.moved.len(), 1);
    assert!(!data.exists() && world.moves().waiting().unwrap().is_empty());
}

#[test]
fn waiting_data_can_stay_on_the_drive() {
    let mut world = World::new();
    let app = world.app("Notes", ID);
    moved_data(&world);
    world.ssd.unplug();
    uninstall(&world, &plan(&world, &app));
    let mount = world.ssd.mount.clone();
    world.ssd.plug_in(&mount);
    let waiting = world.moves().waiting().unwrap();
    world.moves().leave_on_drive(&waiting[0].record.move_id).unwrap();
    assert!(waiting[0].found_at.as_ref().unwrap().join("library.db").exists());
    assert!(world.moves().waiting().unwrap().is_empty());
}

#[test]
fn undoing_an_uninstall_also_takes_back_what_waits() {
    let mut world = World::new();
    let app = world.app("Notes", ID);
    let place = moved_data(&world);
    world.ssd.unplug();
    let report = uninstall(&world, &plan(&world, &app));
    put_back(&world.home, Some(report.clean.id)).unwrap();
    assert!(app.exists() && is_link(&place));
    assert!(world.moves().waiting().unwrap().is_empty());
    let mount = world.ssd.mount.clone();
    world.ssd.plug_in(&mount);
    assert_eq!(world.moves().repair().unwrap()[0].record.state, State::Healthy);
    let _: Vec<Drive> = world.moves().drives().unwrap();
}

#[test]
fn a_move_that_is_not_confirmed_yet_stays() {
    let world = World::new();
    let app = world.app("Notes", ID);
    world.write(&format!("{SUPPORT}/x"), "x");
    world.write("Notes/file", common::noise(100_000, 4));
    let folder = world.home.join("Notes");
    world.stash(&folder);
    let place = world.home.join(SUPPORT).join(ID).join("Library");
    world.replace_place(&folder, &place);
    let plan = plan(&world, &app);
    assert!(stays(&plan, &place));
    let report = uninstall_with(&world, &plan, |_| true);
    assert!(report.clean.kept.iter().any(|item| item.path == place.parent().unwrap()));
    assert!(place.join("file").exists());
}
