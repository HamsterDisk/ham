use std::fs;
use std::process::{Command, Output};

fn ham(home: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ham")).env("HOME", home).args(args).output().unwrap()
}

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Library/Caches/Homebrew")).unwrap();
    fs::write(home.path().join("Library/Caches/Homebrew/blob"), vec![1; 3_000_000]).unwrap();
    home
}

#[test]
fn scans_the_home_folder_by_default() {
    let home = home();
    let output = ham(home.path(), &["scan", "--depth", "3"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let line = text.lines().find(|line| line.contains("Homebrew/")).unwrap();
    assert!(line.contains("3.0 MB") && line.contains("Safe"), "{text}");
}

#[test]
fn prints_json() {
    let home = home();
    let path = home.path().join("Library/Caches");
    let output = ham(home.path(), &["scan", "--json", path.to_str().unwrap()]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["root"]["children"][0]["name"], "Homebrew");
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
    let blob = home.path().join("Library/Caches/Homebrew/blob");
    let preview = ham(home.path(), &["clean", "--dry-run"]);
    assert!(preview.status.success());
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(text.contains("Library/Caches/Homebrew/") && text.contains("Frees 3.0 MB once"), "{text}");
    assert!(text.contains("The next install or build needs the internet"), "{text}");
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
    let blob = home.join("Library/Caches/Homebrew/blob");
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, vec![1; 3_000_000]).unwrap();

    let cleaned = ham(&home, &["clean", "--yes"]);
    let gone = !blob.exists();
    let list = String::from_utf8(ham(&home, &["clean", "--history"]).stdout).unwrap();
    let id = list.lines().next().unwrap().rsplit(' ').next().unwrap().to_owned();
    let undone = ham(&home, &["clean", "--undo", &id]);
    let back = blob.exists();
    hdiutil(&["detach", "-quiet", "-force", at]);
    let text = String::from_utf8(cleaned.stdout).unwrap();
    assert!(cleaned.status.success() && gone, "{text}");
    assert!(text.contains("Moved 1 item (3.0 MB) to the Trash."), "{text}");
    assert!(list.contains("1 item, 3.0 MB") && list.contains("Library/Caches/Homebrew"), "{list}");
    assert!(undone.status.success() && back);
}

#[cfg(target_os = "macos")]
struct Mounted(std::path::PathBuf);

#[cfg(target_os = "macos")]
impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.0).status();
    }
}

/// A new disk image, mounted in `base`.
#[cfg(target_os = "macos")]
fn mount(base: &std::path::Path, name: &str) -> Mounted {
    let (image, at) = (base.join(format!("{name}.sparseimage")), base.join(name));
    fs::create_dir(&at).unwrap();
    let create = ["create", "-quiet", "-type", "SPARSE", "-size", "100m", "-fs", "APFS", "-volname", name];
    assert!(Command::new("hdiutil").args(create).arg(&image).status().unwrap().success());
    let attach = ["attach", "-quiet", "-nobrowse", "-mountpoint"];
    assert!(Command::new("hdiutil").args(attach).arg(&at).arg(&image).status().unwrap().success());
    Mounted(at)
}

/// A home folder and a drive, each on its own disk image.
#[test]
#[cfg(target_os = "macos")]
fn moves_through_a_wormhole_and_back() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let mount = |name: &str| mount(&base, name);
    let (system, ssd) = (mount("System"), mount("My SSD"));
    let home = system.0.join("home");
    let folder = home.join("My film");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("film"), vec![7; 3_000_000]).unwrap();
    let (place, drive) = (folder.to_str().unwrap(), ssd.0.to_str().unwrap());
    let run = |args: &[&str]| {
        let output = ham(&home, args);
        let text = [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap()).concat();
        (output.status.success(), text)
    };

    let (done, text) = run(&["wormhole", place, "--to", drive, "--dry-run"]);
    assert!(done && text.contains("3.0 MB in 1 files"), "{text}");
    assert!(!folder.is_symlink());
    let (done, text) = run(&["wormhole", place, "--to", drive, "--yes"]);
    assert!(done && text.contains("every file was checked"), "{text}");
    assert!(folder.is_symlink() && folder.join("film").exists());
    let (done, text) = run(&["status"]);
    assert!(done && text.contains("Connected.") && text.contains("ham wormhole --confirm '"), "{text}");
    let (done, text) = run(&["wormhole", place, "--confirm", "--yes"]);
    assert!(done && text.contains("for good"), "{text}");
    assert_eq!(fs::read_dir(&home).unwrap().count(), 2);

    assert!(
        Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&ssd.0).status().unwrap().success()
    );
    let (well, text) = run(&["repair"]);
    assert!(!well && text.contains("The drive is not connected."), "{text}");
    let again = ["attach", "-quiet", "-nobrowse", "-mountpoint"];
    let image = base.join("My SSD.sparseimage");
    assert!(Command::new("hdiutil").args(again).arg(&ssd.0).arg(&image).status().unwrap().success());
    let (well, text) = run(&["repair"]);
    assert!(well && text.contains("Connected."), "{text}");

    let (done, text) = run(&["fetch", place, "--yes"]);
    assert!(done, "{text}");
    assert!(!folder.is_symlink() && folder.join("film").exists());
    let (done, text) = run(&["fetch", place, "--confirm", "--yes"]);
    assert!(done, "{text}");
    let (_, text) = run(&["status"]);
    assert!(text.contains("No folders are moved"), "{text}");
}

#[test]
fn clean_leaves_active_projects_out_unless_asked() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    for file in ["code/.git/HEAD", "code/package.json", "code/node_modules/x/index.js"] {
        fs::create_dir_all(home.join(file).parent().unwrap()).unwrap();
        fs::write(home.join(file), vec![1; 20_000]).unwrap();
    }
    let clean = |options: &[&str]| {
        let output = ham(&home, &[&["clean", "--dry-run"], options].concat());
        String::from_utf8(output.stdout).unwrap()
    };
    let text = clean(&[]);
    assert!(text.contains("Found nothing") && text.contains("add --active"), "{text}");
    assert!(text.contains("project last worked on 20"), "{text}");
    let text = clean(&["--active"]);
    assert!(text.contains("Packages of projects") && text.contains("1 item, all labeled Safe"), "{text}");
}

#[test]
fn shows_what_grew() {
    let home = home();
    let first = ham(home.path(), &["grew"]);
    let text = String::from_utf8(first.stdout).unwrap();
    assert!(first.status.success() && text.contains("Saved the first scan"), "{text}");
    let text = String::from_utf8(ham(home.path(), &["grew"]).stdout).unwrap();
    assert!(text.contains("Nothing grew by 50 MB") && text.contains("no scan from a week ago yet"), "{text}");
    // What was there before was too small to be saved.
    fs::write(home.path().join("Library/Caches/Homebrew/more"), vec![1; 60_000_000]).unwrap();
    let text = String::from_utf8(ham(home.path(), &["grew"]).stdout).unwrap();
    let line = text.lines().find(|line| line.contains("+63 MB")).unwrap();
    assert!(line.contains("Safe") && line.ends_with("Library/Caches/Homebrew/"), "{text}");
    let json = ham(home.path(), &["grew", "--json"]).stdout;
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(json["report"]["grown"][0]["label"], "safe");
}

/// The home folder is on a disk image, so the real Trash is out of reach.
#[test]
#[cfg(target_os = "macos")]
fn uninstalls_an_app_and_puts_it_back() {
    let temp = tempfile::tempdir().unwrap();
    let system = mount(&temp.path().canonicalize().unwrap(), "System");
    let home = system.0.join("home");
    let write = |path: &str, text: &str| {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    };
    let id = "org.example.hamtest.Paper";
    let info = format!(
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>"
    );
    write("Applications/Hamtest Paper.app/Contents/Info.plist", &info);
    let app = home.join("Applications/Hamtest Paper.app");
    let settings = write(&format!("Library/Preferences/{id}.plist"), "x");
    let cache = write(&format!("Library/Caches/{id}/x"), "x").parent().unwrap().to_owned();
    let by_name = write("Library/Logs/Hamtest Paper/x", "x").parent().unwrap().to_owned();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_ham"))
            .env("HOME", &home)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap()).concat();
        (output.status.success(), text)
    };

    let (done, text) = run(&["uninstall", "hamtest paper", "--dry-run"]);
    assert!(done && text.contains("1 item ticked."), "{text}");
    assert!(text.contains("stays: 3 items") && !text.contains("Library/"), "{text}");
    let (done, text) = run(&["uninstall", "hamtest paper", "--dry-run", "--leftovers"]);
    assert!(done && text.contains("3 items ticked."), "{text}");
    let line = text.lines().find(|line| line.contains("Library/Logs")).unwrap();
    assert!(line.starts_with("[ ]") && line.ends_with("only the name fits"), "{text}");
    assert!(text.contains("starts with its standard settings"), "{text}");
    let (done, text) = run(&["uninstall", id]);
    assert!(!done && text.contains("nothing was changed"), "{text}");
    let (done, text) = run(&["uninstall", id, "--yes", "--also", "/tmp/other"]);
    assert!(!done && text.contains("not in the list"), "{text}");
    assert!(app.exists() && settings.exists() && cache.exists() && by_name.exists());

    let options =
        ["--yes", "--leftovers", "--also", by_name.to_str().unwrap(), "--keep", settings.to_str().unwrap()];
    let (done, text) = run(&[&["uninstall", app.to_str().unwrap()], &options[..]].concat());
    assert!(done && text.contains("Moved 3 items"), "{text}");
    assert!(!app.exists() && !cache.exists() && !by_name.exists() && settings.exists());
    let (_, text) = run(&["clean", "--history"]);
    assert!(text.contains("Uninstalled Hamtest Paper, 3 items"), "{text}");
    assert!(text.contains("ham uninstall --undo "), "{text}");
    // Only for cleans.
    assert!(!run(&["clean", "--undo"]).0);
    let (done, text) = run(&["uninstall", "--undo"]);
    assert!(done && text.contains("Put 3 items"), "{text}");
    assert!(app.exists() && cache.exists() && by_name.exists());
    let (done, text) = run(&["uninstall", id, "--yes"]);
    assert!(done && text.contains("Moved 1 item"), "{text}");
    assert!(!app.exists() && settings.exists() && cache.exists() && by_name.exists());
    let (done, text) = run(&["uninstall", "--waiting"]);
    assert!(done && text.contains("No data"), "{text}");
}
