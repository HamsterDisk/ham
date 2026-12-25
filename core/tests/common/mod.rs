//! A home folder and drives, each on a temporary disk image. Nothing here can
//! reach the real home folder, the real Trash or a real drive.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use hamsterdisk_core::CancelToken;
use hamsterdisk_core::change::Trash;
use hamsterdisk_core::moves::{MoveError, Moves, Progress, Record};
use hamsterdisk_core::uninstall::{Places, Uninstaller};
use hamsterdisk_core::volume::{Mounted, mounted};
use tempfile::TempDir;

pub fn run(command: &mut Command) {
    assert!(command.status().unwrap().success(), "{command:?}");
}

pub struct Image {
    file: PathBuf,
    pub mount: PathBuf,
}

impl Image {
    pub fn new(folder: &Path, name: &str, megabytes: u32) -> Self {
        let file = folder.join(format!("{name}.sparseimage"));
        run(Command::new("hdiutil")
            .args(["create", "-quiet", "-type", "SPARSE", "-fs", "APFS", "-volname", name])
            .args(["-size", &format!("{megabytes}m")])
            .arg(&file));
        let mut image = Image { file, mount: folder.join(name) };
        image.plug_in(&folder.join(name));
        image
    }

    pub fn plug_in(&mut self, mount: &Path) {
        fs::create_dir_all(mount).unwrap();
        run(Command::new("hdiutil")
            .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
            .arg(mount)
            .arg(&self.file));
        self.mount = mount.to_path_buf();
    }

    /// Like pulling the cable.
    pub fn unplug(&self) {
        run(Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.mount));
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.mount).status();
    }
}

/// Stands in for the macOS Trash. Each disk has its own, like in macOS.
pub struct TestTrash {
    pub home: PathBuf,
    pub count: Arc<AtomicU32>,
}

impl Trash for TestTrash {
    fn trash(&self, path: &Path) -> io::Result<PathBuf> {
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        let mut disk = path.parent().unwrap();
        let device = disk.metadata()?.dev();
        while let Some(parent) = disk.parent() {
            if parent.metadata()?.dev() != device {
                break;
            }
            disk = parent;
        }
        let folder = disk.join("trash");
        fs::create_dir_all(&folder)?;
        let target = folder.join(format!("{number} {}", path.file_name().unwrap().to_string_lossy()));
        fs::rename(path, &target)?;
        Ok(target)
    }
}

pub struct World {
    // Images must be detached before the folder goes.
    pub ssd: Image,
    pub system: Image,
    pub others: Vec<Image>,
    pub home: PathBuf,
    pub base: PathBuf,
    pub trashed: Arc<AtomicU32>,
    _temp: TempDir,
}

impl World {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let system = Image::new(&base, "System", 400);
        let ssd = Image::new(&base, "SSD", 400);
        let home = system.mount.join("home");
        fs::create_dir(&home).unwrap();
        World { ssd, system, others: Vec::new(), home, base, trashed: Arc::default(), _temp: temp }
    }

    pub fn moves(&self) -> Moves {
        moves_in(&self.base, &self.home, self.trashed.clone())
    }

    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    /// A project with some large and many tiny files.
    pub fn project(&self, name: &str) -> PathBuf {
        self.write(&format!("{name}/package.json"), "{}");
        for number in 0..4u8 {
            self.write(&format!("{name}/assets/{number}.bin"), noise(3_000_000, number));
        }
        for number in 0..600 {
            self.write(
                &format!("{name}/src/{}/{number}.ts", number % 20),
                format!("export const n = {number};\n"),
            );
        }
        self.home.join(name)
    }

    /// A made-up app in this world's own Applications folder.
    pub fn app(&self, name: &str, id: &str) -> PathBuf {
        self.app_at(&self.system.mount.join("Applications"), name, id)
    }

    pub fn app_at(&self, folder: &Path, name: &str, id: &str) -> PathBuf {
        let app = folder.join(format!("{name}.app"));
        bundle(&app, name, id);
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::write(app.join("Contents/MacOS").join(name), noise(50_000, 1)).unwrap();
        app
    }

    /// Knows only this world's apps, so real ones stay out of the tests.
    pub fn uninstaller(&self) -> Uninstaller {
        let places = Places {
            apps: vec![
                self.system.mount.join("Applications"),
                self.home.join("Applications"),
                // Where Spotlight finds the helpers of apps.
                self.home.join("Library/Application Support"),
            ],
            library: self.system.mount.join("Library"),
            spotlight: false,
        };
        Uninstaller::with(self.moves(), places)
    }

    pub fn try_stash(&self, folder: &Path) -> Result<Record, MoveError> {
        let moves = self.moves();
        let plan = moves.plan(folder, &self.ssd.mount, &CancelToken::default())?;
        moves.stash(&plan, &CancelToken::default(), &mut |_| {})
    }

    pub fn stash(&self, folder: &Path) -> Record {
        self.try_stash(folder).unwrap()
    }

    /// Moved, and the backup is gone.
    pub fn settle(&self, folder: &Path) -> Record {
        let record = self.stash(folder);
        self.moves().confirm(&record.move_id).unwrap();
        self.record(&record.move_id)
    }

    /// Pretends that a moved folder was moved from another place, one that can't
    /// move yet.
    pub fn replace_place(&self, from: &Path, to: &Path) {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(from, to).unwrap();
        let mut record =
            self.moves().records().unwrap().into_iter().find(|record| record.original_path == from).unwrap();
        record.original_path = to.to_path_buf();
        let database = self.home.join("Library/Application Support/HamsterDisk/moves.db");
        rusqlite::Connection::open(database)
            .unwrap()
            .execute(
                "UPDATE moves SET original_path = ?1, record = ?2 WHERE move_id = ?3",
                [to.to_str().unwrap(), &serde_json::to_string(&record).unwrap(), &record.move_id],
            )
            .unwrap();
    }

    pub fn record(&self, id: &str) -> Record {
        self.moves().records().unwrap().into_iter().find(|record| record.move_id == id).unwrap()
    }
}

/// The least that makes a folder an app, or a part of one.
pub fn bundle(path: &Path, name: &str, id: &str) {
    fs::create_dir_all(path.join("Contents")).unwrap();
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleName</key><string>{name}</string>
<key>CFBundleShortVersionString</key><string>1.2</string>
</dict></plist>"#
    );
    fs::write(path.join("Contents/Info.plist"), info).unwrap();
}

/// Knows only the drives below `base`, so real ones stay out of the tests.
pub fn moves_in(base: &Path, home: &Path, count: Arc<AtomicU32>) -> Moves {
    let base = base.to_path_buf();
    let volumes = move || -> io::Result<Vec<Mounted>> {
        Ok(mounted()?.into_iter().filter(|volume| volume.mount_point.starts_with(&base)).collect())
    };
    let trash = TestTrash { home: home.to_path_buf(), count };
    Moves::with(home, Box::new(trash), Box::new(volumes)).unwrap()
}

/// Data that no disk can shrink.
pub fn noise(length: usize, seed: u8) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ (u64::from(seed) << 32 | 1);
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    };
    let mut data = Vec::with_capacity(length + 8);
    while data.len() < length {
        data.extend(next());
    }
    data.truncate(length);
    data
}

/// Every path in a folder, with the contents of files and links.
pub fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, folder: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            let name = path.strip_prefix(root).unwrap().to_path_buf();
            if meta.is_symlink() {
                found.insert(name, fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes());
            } else if meta.is_dir() {
                found.insert(name, b"folder".to_vec());
                walk(root, &path, found);
            } else {
                found.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

pub fn is_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_symlink())
}

/// Collects the stages that a move goes through.
pub fn recorder() -> (Arc<Mutex<Vec<Progress>>>, impl FnMut(Progress)) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let copy = seen.clone();
    (seen, move |progress| copy.lock().unwrap().push(progress))
}
