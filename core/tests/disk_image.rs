//! Scans across a real volume boundary, and uses the real Trash of a disk that is
//! not the startup disk, both with a temporary APFS disk image.
#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hamsterdisk_core::clean::{SystemTrash, clean, plan, put_back};
use hamsterdisk_core::{CancelToken, ScanOptions, SkipReason, ViewOptions, scan, volume::volume};

struct Image {
    mount: PathBuf,
}

impl Image {
    fn mount(folder: &Path, mount: PathBuf) -> Self {
        let image = folder.join("test.dmg");
        fs::create_dir_all(&mount).unwrap();
        run(Command::new("hdiutil")
            .args(["create", "-quiet", "-size", "40m", "-fs", "APFS", "-volname", "HamsterTest"])
            .arg(&image));
        run(Command::new("hdiutil")
            .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
            .arg(&mount)
            .arg(&image));
        Image { mount }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.mount).status();
    }
}

fn run(command: &mut Command) {
    assert!(command.status().unwrap().success(), "{command:?}");
}

#[test]
fn stays_on_the_starting_volume() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let home = base.join("home");
    let image = Image::mount(&base, home.join("mounted"));
    fs::write(image.mount.join("on-image"), vec![1; 5_000_000]).unwrap();
    fs::write(home.join("local"), vec![1; 2_000_000]).unwrap();

    let options = ScanOptions::new(&home);
    let view = ViewOptions::default();
    let outer = scan(&home, &options, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(outer.view(0, &view).unwrap().logical, 2_000_000);
    let skipped = outer.skipped();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, SkipReason::OtherVolume);

    // The image can be scanned when it is the starting point.
    let inner = scan(&image.mount, &options, &CancelToken::default(), &mut |_| {}).unwrap();
    assert!(inner.view(0, &view).unwrap().logical >= 5_000_000);
    let info = volume(&image.mount).unwrap();
    assert_eq!(Path::new(&info.mount_point), image.mount);
    assert!(info.total <= 42_000_000 && info.free < info.total);
}

#[test]
fn uses_the_trash_of_the_same_disk() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let image = Image::mount(&base, base.join("mounted"));
    // The whole home folder is on the image, so nothing can reach the real one.
    let home = image.mount.join("home");
    let caches = home.join("Library/Caches");
    for name in ["one", "two"] {
        fs::create_dir_all(caches.join(name)).unwrap();
        fs::write(caches.join(name).join("blob"), vec![1; 8_000_000]).unwrap();
    }
    run(&mut Command::new("sync"));
    let plan = plan(std::slice::from_ref(&caches), &home, &CancelToken::default()).unwrap();
    assert_eq!(plan.items.len(), 2);
    let report = clean(&plan.items, &home, &SystemTrash, &mut |_| {}).unwrap();
    assert_eq!(report.moved.len(), 2, "{:?}", report.kept);
    assert!(report.moved.iter().all(|moved| moved.trashed_to.starts_with(&image.mount)));
    assert!(!caches.join("one").exists() && !caches.join("two").exists());
    // In the Trash they still take up space.
    assert!(report.free_after < report.free_before + 8_000_000);

    let undone = put_back(&home, None).unwrap();
    assert_eq!(undone.moved.len(), 2, "{:?}", undone.kept);
    assert_eq!(fs::read(caches.join("one/blob")).unwrap().len(), 8_000_000);
}
