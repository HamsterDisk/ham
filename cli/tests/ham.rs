use std::fs;
use std::process::{Command, Output};

fn ham(home: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ham")).env("HOME", home).args(args).output().unwrap()
}

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Library/Caches/app")).unwrap();
    fs::write(home.path().join("Library/Caches/app/blob"), vec![1; 3_000_000]).unwrap();
    home
}

#[test]
fn scans_the_home_folder_by_default() {
    let home = home();
    let output = ham(home.path(), &["scan", "--depth", "3"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let line = text.lines().find(|line| line.contains("Caches/")).unwrap();
    assert!(line.contains("3.0 MB") && line.contains("Safe"), "{text}");
}

#[test]
fn prints_json() {
    let home = home();
    let path = home.path().join("Library");
    let output = ham(home.path(), &["scan", "--json", path.to_str().unwrap()]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["root"]["children"][0]["name"], "Caches");
    assert_eq!(json["root"]["children"][0]["label"], "safe");
}

#[test]
fn fails_clearly_on_a_missing_folder() {
    let home = home();
    let output = ham(home.path(), &["scan", "/no/such/folder"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8(output.stderr).unwrap().starts_with("ham: can't read /no/such/folder"));
}

#[test]
fn clean_only_previews_without_a_yes() {
    let home = home();
    let blob = home.path().join("Library/Caches/app/blob");
    let preview = ham(home.path(), &["clean", "--dry-run"]);
    assert!(preview.status.success());
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(text.contains("Library/Caches/app/") && text.contains("Frees 3.0 MB once"), "{text}");
    // Nobody can answer the question here.
    let unasked = Command::new(env!("CARGO_BIN_EXE_ham"))
        .env("HOME", home.path())
        .arg("clean")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(unasked.status.code(), Some(1));
    assert!(String::from_utf8(unasked.stderr).unwrap().contains("nothing was moved"));
    assert!(blob.exists());
}

#[test]
fn clean_refuses_protected_folders_and_an_empty_undo() {
    let home = home();
    fs::create_dir(home.path().join(".ssh")).unwrap();
    let ssh = home.path().join(".ssh");
    let output = ham(home.path(), &["clean", "--yes", ssh.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8(output.stderr).unwrap().contains("never touch list"));
    assert_eq!(ham(home.path(), &["clean", "--undo"]).status.code(), Some(1));
}

/// The home folder is on a disk image, so the real Trash is out of reach.
#[test]
#[cfg(target_os = "macos")]
fn cleans_and_undoes() {
    let temp = tempfile::tempdir().unwrap();
    let (image, mount) = (temp.path().join("test.dmg"), temp.path().join("mounted"));
    fs::create_dir(&mount).unwrap();
    let hdiutil = |args: &[&str]| {
        assert!(Command::new("hdiutil").args(args).status().unwrap().success(), "{args:?}");
    };
    let (image, at) = (image.to_str().unwrap(), mount.to_str().unwrap());
    hdiutil(&["create", "-quiet", "-size", "40m", "-fs", "APFS", "-volname", "HamTest", image]);
    hdiutil(&["attach", "-quiet", "-nobrowse", "-mountpoint", at, image]);
    let home = mount.join("home");
    let blob = home.join("Library/Caches/app/blob");
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, vec![1; 3_000_000]).unwrap();

    let cleaned = ham(&home, &["clean", "--yes"]);
    let gone = !blob.exists();
    let undone = ham(&home, &["clean", "--undo"]);
    let back = blob.exists();
    hdiutil(&["detach", "-quiet", "-force", at]);
    let text = String::from_utf8(cleaned.stdout).unwrap();
    assert!(cleaned.status.success() && gone, "{text}");
    assert!(text.contains("Moved 1 item (3.0 MB) to the Trash."), "{text}");
    assert!(undone.status.success() && back);
}
