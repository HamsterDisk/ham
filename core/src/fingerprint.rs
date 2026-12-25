//! Recognizes a folder after its contents have changed. It does not prove that
//! every file in it is intact.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const SAMPLE: usize = 50;
const END: u64 = 4096;
/// These come and go, so they say little about the folder.
const LEFT_OUT: &[&str] =
    &["node_modules", "vendor", "dist", "build", "target", ".next", ".DS_Store", ".git", "logs", "log"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// Names of the folders directly inside.
    pub folders: Vec<String>,
    pub files: Vec<Sample>,
    pub git: Option<Git>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    /// Of the first and the last 4 KB.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Git {
    pub root_commit: String,
    /// Without any name or password in it.
    pub remote: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Score {
    pub percent: u8,
    /// Both come from the same repository. Clones share this.
    pub same_repository: bool,
}

/// What the choice of files needs to know about one.
pub(crate) struct Candidate<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub modified: i64,
}

pub(crate) fn is_left_out(path: &Path) -> bool {
    path.iter().any(|part| LEFT_OUT.iter().any(|name| part == *name))
        || path.extension().is_some_and(|extension| extension == "log")
}

pub(crate) fn take<'a>(
    root: &Path,
    files: impl Iterator<Item = Candidate<'a>>,
    now: i64,
) -> io::Result<Fingerprint> {
    let mut files: Vec<(f64, Candidate)> = files
        .filter(|file| file.size > 0 && !is_left_out(file.path))
        .map(|file| {
            // Large files that did not change for a long time say the most.
            let days = (now - file.modified).max(0) as f64 / 86_400.0;
            ((file.size as f64).ln() + (days + 1.0).ln(), file)
        })
        .collect();
    files.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(b.1.path)));
    files.truncate(SAMPLE);
    let mut samples = Vec::new();
    for (_, Candidate { path, size, modified }) in files {
        // One that just went away is no problem.
        if let Ok(hash) = hash_ends(&root.join(path), size) {
            samples.push(Sample { path: path.to_path_buf(), size, modified, hash });
        }
    }
    let mut folders = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = PathBuf::from(entry.file_name());
        if entry.file_type()?.is_dir() && !is_left_out(&name) {
            folders.push(name.to_string_lossy().into_owned());
        }
    }
    folders.sort();
    Ok(Fingerprint { folders, files: samples, git: git(root) })
}

/// How much of what was stored is still in `folder`.
pub(crate) fn score(stored: &Fingerprint, folder: &Path) -> Score {
    let share = |found: usize, all: usize| found as f64 / all as f64;
    let is_dir = |name: &&String| folder.join(name).symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let folders = stored.folders.iter().filter(is_dir).count();
    let same = |sample: &&Sample| {
        let path = folder.join(&sample.path);
        path.symlink_metadata().is_ok_and(|meta| meta.is_file() && meta.len() == sample.size)
            && hash_ends(&path, sample.size).is_ok_and(|hash| hash == sample.hash)
    };
    let files = stored.files.iter().filter(same).count();
    let part = match (stored.folders.len(), stored.files.len()) {
        (0, 0) => 0.0,
        (all, 0) => share(folders, all),
        (0, all) => share(files, all),
        (all_folders, all_files) => 0.2 * share(folders, all_folders) + 0.8 * share(files, all_files),
    };
    let same_repository = stored
        .git
        .as_ref()
        .is_some_and(|stored| git(folder).is_some_and(|found| found.root_commit == stored.root_commit));
    Score { percent: (part * 100.0).floor() as u8, same_repository }
}

fn hash_ends(path: &Path, size: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut part = Vec::new();
    file.by_ref().take(END).read_to_end(&mut part)?;
    if size > END {
        file.seek(SeekFrom::Start(size - END))?;
        file.take(END).read_to_end(&mut part)?;
    }
    hasher.update(&part);
    Ok(hasher.finalize().to_hex().to_string())
}

fn git(folder: &Path) -> Option<Git> {
    // Without the developer tools, running git would open Apple's installer.
    let has_git = folder.join(".git").symlink_metadata().is_ok()
        && Command::new("/usr/bin/xcode-select")
            .arg("-p")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    if !has_git {
        return None;
    }
    let commits = run_git(folder, &["rev-list", "--max-parents=0", "HEAD"])?;
    // There can be several first commits. The order is not fixed.
    let root_commit = commits.lines().min()?.to_owned();
    let remote = run_git(folder, &["config", "--get", "remote.origin.url"]);
    Some(Git { root_commit, remote: remote.map(|url| without_credentials(url.trim())) })
}

/// Reads from a repository. Turns off everything that could run a program that
/// the repository names, or write to it.
fn run_git(folder: &Path, arguments: &[&str]) -> Option<String> {
    let mut child = Command::new("/usr/bin/git")
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-C"])
        .arg(folder)
        .args(arguments)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // The answer is one line, so it fits in the pipe while we wait.
    let start = Instant::now();
    let status = loop {
        match child.try_wait().ok()? {
            Some(status) => break status,
            None if start.elapsed() > Duration::from_secs(10) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let mut text = String::new();
    child.stdout.take()?.read_to_string(&mut text).ok()?;
    (status.success() && !text.trim().is_empty()).then_some(text)
}

fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let rest = rest[..host_end].rfind('@').map_or(rest, |at| &rest[at + 1..]);
    // A token can also be in the query.
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    format!("{scheme}://{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(root: &Path) -> Fingerprint {
        let names: Vec<_> = (0..20).map(|number| PathBuf::from(format!("src/{number}"))).collect();
        let files = names.iter().map(|path| Candidate { path, size: 6000, modified: 0 });
        take(root, files, 1_000_000).unwrap()
    }

    fn folder() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        for number in 0..20u8 {
            fs::write(temp.path().join(format!("src/{number}")), vec![number; 6000]).unwrap();
        }
        temp
    }

    #[test]
    fn the_score_falls_with_each_change() {
        let temp = folder();
        let stored = fingerprint(temp.path());
        assert_eq!(score(&stored, temp.path()).percent, 100);
        fs::write(temp.path().join("src/3"), "edited").unwrap();
        assert_eq!(score(&stored, temp.path()).percent, 96);
        for number in 0..12 {
            fs::remove_file(temp.path().join(format!("src/{number}"))).unwrap();
        }
        assert_eq!(score(&stored, temp.path()).percent, 52);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(score(&stored, empty.path()).percent, 0);
    }

    #[test]
    fn a_repository_is_recognized() {
        let temp = folder();
        let git = |arguments: &[&str]| {
            let status = Command::new("/usr/bin/git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-C"])
                .arg(temp.path())
                .args(arguments)
                .stdout(Stdio::null())
                .status();
            assert!(status.unwrap().success());
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "first"]);
        git(&["remote", "add", "origin", "https://me:secret@example.com/a/b.git"]);
        let stored = fingerprint(temp.path());
        let found = stored.git.clone().unwrap();
        assert_eq!(found.root_commit.len(), 40);
        assert_eq!(found.remote.unwrap(), "https://example.com/a/b.git");
        assert!(score(&stored, temp.path()).same_repository);
        assert!(!score(&stored, folder().path()).same_repository);
    }

    #[test]
    fn credentials_are_removed() {
        for (url, clean) in [
            ("https://token@github.com/a/b", "https://github.com/a/b"),
            ("https://me:p@ss@host.com/a@b?key=1", "https://host.com/a@b"),
            ("git@github.com:a/b.git", "git@github.com:a/b.git"),
        ] {
            assert_eq!(without_credentials(url), clean);
        }
    }
}
