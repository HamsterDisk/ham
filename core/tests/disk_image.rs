//! Scans across a real volume boundary, using a temporary APFS disk image.
#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
