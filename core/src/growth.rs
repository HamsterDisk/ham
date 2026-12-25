//! What grew since an earlier scan. Each check saves the sizes of the big folders,
//! and compares them with those of about a week before.
//!
//! The records stay in the user's Library. They hold names and sizes, never contents.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::moves::store::FOLDER;
use crate::platform;
use crate::rules::{Category, Label};
use crate::tree::{Entry, Outline, Scan};
use crate::volume::mounted_at;

const DAY: i64 = 24 * 60 * 60;
/// What a scan is compared with. A little less than a week, so that somebody who
/// looks every Friday compares two Fridays.
const WEEK: i64 = 7 * DAY - DAY / 2;
/// Scans of folders that nobody looks at any more are forgotten after this time.
const FORGET: i64 = 180 * DAY;
/// Smaller items are not saved, and count as nothing in the comparison. This keeps a
/// record well below 1 MB.
const KEEP: u64 = 5_000_000;
/// Less than this is not worth a line in the report.
pub const MIN_GROWTH: u64 = 50_000_000;

#[derive(Debug)]
pub struct GrowthError(String);

impl fmt::Display for GrowthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "can't use the saved scans: {}", self.0)
    }
}

impl std::error::Error for GrowthError {}

impl From<rusqlite::Error> for GrowthError {
    fn from(error: rusqlite::Error) -> Self {
        GrowthError(error.to_string())
    }
}

type Result<T> = std::result::Result<T, GrowthError>;

/// A folder or file that uses more space than before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grown {
    pub path: PathBuf,
    pub is_file: bool,
    pub growth: u64,
    /// Its size now.
    pub size: u64,
    pub label: Label,
    pub category: Category,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub root: PathBuf,
    /// When the earlier scan was made, and this one, in seconds since 1970.
    pub since: i64,
    pub until: i64,
    /// Sizes of what both scans could read.
    pub before: u64,
    pub after: u64,
    /// Free space on the disk at both times.
    pub free_before: u64,
    pub free_after: u64,
    /// The biggest growth first. No item is inside another one.
    pub grown: Vec<Grown>,
    /// Growth spread over so many places that none of them is in the list.
    pub scattered: u64,
    /// Folders that at least one of the scans could not read.
    pub not_compared: usize,
}

impl Report {
    pub fn growth(&self) -> u64 {
        self.grown.iter().map(|item| item.growth).sum()
    }
    /// The time of the earlier scan, in local time.
    pub fn since_text(&self) -> String {
        platform::local_time(u64::try_from(self.since).unwrap_or(0) * 1000)
    }
    /// False while there is no scan from a week ago to compare with.
    pub fn covers_a_week(&self) -> bool {
        self.until - self.since >= WEEK
    }
}

/// What is saved of a scan. An entry is its depth, size, inode, name, and whether
/// it is a file.
#[derive(Serialize, Deserialize)]
struct Saved {
    entries: Vec<(u16, u64, u64, String, bool)>,
    unread: Vec<PathBuf>,
    elsewhere: Vec<PathBuf>,
}

impl Saved {
    fn new(outline: &Outline) -> Self {
        let entries = outline.entries.iter();
        let entries =
            entries.map(|entry| (entry.depth, entry.size, entry.inode, entry.name.clone(), entry.is_file));
        Saved {
            entries: entries.collect(),
            unread: outline.unread.clone(),
            elsewhere: outline.elsewhere.clone(),
        }
    }
}

/// The saved scans of this user.
pub struct History(Connection);

struct Row {
    id: i64,
    taken_at: i64,
    unread: i64,
}

impl History {
    pub fn open(home: &Path) -> Result<Self> {
        let folder = home.join(FOLDER);
        fs::create_dir_all(&folder).map_err(|error| GrowthError(error.to_string()))?;
        let database = Connection::open(folder.join("scans.db"))?;
        database.busy_timeout(Duration::from_secs(5))?;
        database.execute(
            "CREATE TABLE IF NOT EXISTS scans (
                id INTEGER PRIMARY KEY,
                root TEXT NOT NULL,
                volume TEXT NOT NULL,
                taken_at INTEGER NOT NULL,
                free INTEGER NOT NULL,
                unread INTEGER NOT NULL,
                data TEXT NOT NULL
            ) STRICT",
            [],
        )?;
        Ok(History(database))
    }

    /// When the last scan of this folder was saved, in seconds since 1970.
    pub fn last(&self, root: &Path) -> Result<Option<i64>> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let query = "SELECT max(taken_at) FROM scans WHERE root = ?1";
        Ok(self.0.query_row(query, [root.to_string_lossy()], |row| row.get(0))?)
    }

    /// Compares a scan with the one of a week ago, or else with the oldest one, and
    /// saves it for later. `None` if it is the first one of this folder.
    ///
    /// `now` is in seconds since 1970.
    pub fn check(&mut self, scan: &Scan, now: i64) -> Result<Option<Report>> {
        if !scan.complete {
            return Err(GrowthError("this scan was stopped before its end".into()));
        }
        let volume = mounted_at(scan.root()).map_err(|error| GrowthError(error.to_string()))?;
        let name = volume.uuid.unwrap_or_default();
        let root = scan.root().to_string_lossy();
        let outline = scan.outline(KEEP);
        let unread = outline.unread.len() as i64;

        // One at a time, in case the app and `ham` do this at the same moment.
        let change = self.0.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The clock may have been wrong once.
        change.execute("DELETE FROM scans WHERE taken_at > ?1 OR taken_at < ?2", [now, now - FORGET])?;
        let rows: Vec<Row> = change
            .prepare(
                "SELECT id, taken_at, unread FROM scans WHERE root = ?1 AND volume = ?2 ORDER BY taken_at",
            )?
            .query_map(params![root, name], |row| {
                Ok(Row { id: row.get(0)?, taken_at: row.get(1)?, unread: row.get(2)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let week_ago = rows.iter().rposition(|row| now - row.taken_at >= WEEK);

        let report = match rows.get(week_ago.unwrap_or(0)) {
            None => None,
            Some(row) => {
                let query = "SELECT free, data FROM scans WHERE id = ?1";
                let found: Option<(i64, String)> =
                    change.query_row(query, [row.id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                // A damaged record is as good as none, and is replaced over time.
                found.and_then(|(free, data)| Some((free, serde_json::from_str::<Saved>(&data).ok()?))).map(
                    |(free, saved)| Report {
                        since: row.taken_at,
                        until: now,
                        free_before: free.max(0) as u64,
                        free_after: volume.free,
                        ..compare(&saved, scan, &outline)
                    },
                )
            }
        };

        // The first scan of each day is enough, unless a later one could read more.
        let today = rows.iter().filter(|row| row.taken_at / DAY == now / DAY);
        let (better, worse): (Vec<&Row>, Vec<&Row>) = today.partition(|row| row.unread <= unread);
        for row in worse.iter().copied().chain(&rows[..week_ago.unwrap_or(0)]) {
            change.execute("DELETE FROM scans WHERE id = ?1", [row.id])?;
        }
        if better.is_empty() {
            let data = serde_json::to_string(&Saved::new(&outline))
                .map_err(|error| GrowthError(error.to_string()))?;
            change.execute(
                "INSERT INTO scans (root, volume, taken_at, free, unread, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![root, name, now, volume.free as i64, unread, data],
            )?;
        }
        change.commit()?;
        Ok(report)
    }
}

/// One of the two scans, as a tree of its big items. Number 0 is the scanned folder,
/// and an item always has a higher number than the folder it is in.
#[derive(Default)]
struct Tree {
    items: Vec<TreeItem>,
}

struct TreeItem {
    parent: usize,
    children: HashMap<String, usize>,
    name: String,
    size: i64,
    inode: u64,
    is_file: bool,
    /// Left out of the comparison.
    gone: bool,
}

impl Tree {
    fn new<'a>(entries: impl Iterator<Item = (u16, u64, u64, &'a str, bool)>) -> Self {
        let mut items: Vec<TreeItem> = Vec::new();
        let mut above: Vec<usize> = Vec::new();
        for (depth, size, inode, name, is_file) in entries {
            above.truncate(depth.into());
            let id = items.len();
            let parent = above.last().copied().unwrap_or(0);
            if id > 0 {
                items[parent].children.insert(name.to_owned(), id);
            }
            above.push(id);
            let (name, size) = (name.to_owned(), size as i64);
            items.push(TreeItem {
                parent,
                children: HashMap::new(),
                name,
                size,
                inode,
                is_file,
                gone: false,
            });
        }
        Tree { items }
    }

    fn find(&self, path: &Path) -> Option<usize> {
        path.iter().try_fold(0, |id, name| self.items[id].children.get(&*name.to_string_lossy()).copied())
    }

    /// Adds to an item and to every folder it is in.
    fn add(&mut self, mut id: usize, size: i64) {
        loop {
            self.items[id].size += size;
            if id == 0 {
                return;
            }
            id = self.items[id].parent;
        }
    }

    /// Takes a folder out. `size` is what it uses, in case it is too small to be here.
    fn leave_out(&mut self, path: &Path, size: i64) {
        let found = self.find(path);
        let mut above = path;
        let inner = loop {
            let Some(parent) = above.parent() else { return };
            above = parent;
            if let Some(id) = self.find(above) {
                break id;
            }
        };
        self.add(inner, -found.map_or(size, |id| self.items[id].size));
        let Some(found) = found else { return };
        self.items[found].gone = true;
        for id in found + 1..self.items.len() {
            self.items[id].gone |= self.items[self.items[id].parent].gone;
        }
    }

    fn by_inode(&self) -> HashMap<(u64, bool), Option<usize>> {
        let mut found = HashMap::new();
        for (id, item) in self.items.iter().enumerate().filter(|(_, item)| !item.gone && item.inode != 0) {
            // The two volumes of the startup disk can use the same number twice.
            found.entry((item.inode, item.is_file)).and_modify(|id| *id = None).or_insert(Some(id));
        }
        found
    }
}

fn compare(saved: &Saved, scan: &Scan, outline: &Outline) -> Report {
    let entries = saved.entries.iter();
    let mut old =
        Tree::new(entries.map(|(depth, size, inode, name, file)| (*depth, *size, *inode, &**name, *file)));
    let entries = outline.entries.iter();
    let mut new = Tree::new(entries.map(|entry| {
        let Entry { depth, size, inode, name, is_file, .. } = entry;
        (*depth, *size, *inode, &**name, *is_file)
    }));
    let mut report = Report {
        root: scan.root().to_path_buf(),
        since: 0,
        until: 0,
        before: 0,
        after: 0,
        free_before: 0,
        free_after: 0,
        grown: Vec::new(),
        scattered: 0,
        not_compared: 0,
    };
    if old.items.is_empty() {
        return report;
    }

    // A folder that only one scan could read did not grow, and neither did one that
    // came back from a drive.
    let mut left_out: Vec<(&Path, bool)> = Vec::new();
    left_out.extend(saved.unread.iter().chain(&outline.unread).map(|path| (&**path, true)));
    left_out.extend(saved.elsewhere.iter().map(|path| (&**path, false)));
    // Those inside another one come right after it.
    left_out.sort();
    let mut last: Option<&Path> = None;
    for (path, is_unread) in left_out {
        if last.is_some_and(|last| path.starts_with(last)) || path.as_os_str().is_empty() {
            continue;
        }
        last = Some(path);
        report.not_compared += usize::from(is_unread);
        old.leave_out(path, 0);
        new.leave_out(path, outline.size_in(scan, path));
    }

    let before = sizes_before(&old, &new);
    let growth = |id: usize| new.items[id].size - before[id];
    let mut inside: Vec<Vec<usize>> = vec![Vec::new(); new.items.len()];
    for id in (0..new.items.len()).rev().filter(|&id| !new.items[id].gone) {
        let named: i64 = inside[id].iter().map(|&id| growth(id)).sum();
        // Name a folder instead of what is inside if that is clearer, if most of its
        // growth is in small things, or if it is new and more than a wrapper.
        let is_wrapper = inside[id].len() == 1 && named * 10 >= growth(id) * 9;
        let is_whole =
            outline.entries[id].is_unit || named * 2 < growth(id) || (before[id] == 0 && !is_wrapper);
        if id == 0 {
            report.scattered = (growth(0) - named).max(0) as u64;
            if report.scattered < MIN_GROWTH {
                report.scattered = 0;
            }
            break;
        }
        let found = if !is_whole {
            std::mem::take(&mut inside[id])
        } else if growth(id) >= MIN_GROWTH as i64 {
            vec![id]
        } else {
            Vec::new()
        };
        inside[new.items[id].parent].extend(found);
    }

    let path = |mut id: usize| {
        let mut names = Vec::new();
        while id != 0 {
            names.push(&*new.items[id].name);
            id = new.items[id].parent;
        }
        scan.root().join(names.iter().rev().collect::<PathBuf>())
    };
    report.grown = inside[0]
        .iter()
        .map(|&id| Grown {
            path: path(id),
            is_file: new.items[id].is_file,
            growth: growth(id) as u64,
            size: outline.entries[id].size,
            label: outline.entries[id].label,
            category: outline.entries[id].category,
        })
        .collect();
    report.grown.sort_by_key(|item| Reverse(item.growth));
    report.before = before[0].max(0) as u64;
    report.after = new.items[0].size.max(0) as u64;
    report
}

/// What each item of the new scan used at the time of the old one, wherever it was
/// then. So a folder that was renamed, or moved to the Trash, did not grow.
fn sizes_before(old: &Tree, new: &Tree) -> Vec<i64> {
    let mut old_of: Vec<Option<usize>> = vec![None; new.items.len()];
    let mut new_of: Vec<Option<usize>> = vec![None; old.items.len()];
    let (old_inodes, new_inodes) = (old.by_inode(), new.by_inode());
    let mut pair = |id: usize, before: usize| {
        if new_of[before].is_none() {
            old_of[id] = Some(before);
            new_of[before] = Some(id);
        }
    };
    pair(0, 0);
    for (key, id) in &new_inodes {
        if let (Some(id), Some(Some(before))) = (id, old_inodes.get(key))
            && *id != 0
            && *before != 0
        {
            pair(*id, *before);
        }
    }
    // Programs often replace a file or folder by a new one of the same name.
    let mut same_place: Vec<Option<usize>> = vec![None; new.items.len()];
    same_place[0] = Some(0);
    for id in 1..new.items.len() {
        let item = &new.items[id];
        let place =
            same_place[item.parent].and_then(|parent| old.items[parent].children.get(&item.name).copied());
        same_place[id] = place.filter(|&place| !old.items[place].gone && !item.gone);
        if let Some(place) = same_place[id]
            && old_of[id].is_none()
            && new_of[place].is_none()
        {
            old_of[id] = Some(place);
            new_of[place] = Some(id);
        }
    }

    let mut before: Vec<i64> = old_of.iter().map(|id| id.map_or(0, |id| old.items[id].size)).collect();
    let mut add = |mut id: usize, size: i64| {
        loop {
            before[id] += size;
            if id == 0 {
                return;
            }
            id = new.items[id].parent;
        }
    };
    for (id, was) in old_of.iter().enumerate().skip(1) {
        let Some(was) = *was else { continue };
        let was_in = old.items[was].parent;
        if new_of[was_in] == Some(new.items[id].parent) {
            continue;
        }
        // It counts where it is now, not where it was.
        add(new.items[id].parent, old.items[was].size);
        let mut counted_in = was_in;
        let from = loop {
            match new_of[counted_in] {
                Some(id) => break id,
                None => counted_in = old.items[counted_in].parent,
            }
        };
        add(from, -old.items[was].size);
    }
    before
}
