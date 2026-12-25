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
