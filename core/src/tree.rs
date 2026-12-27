//! The result of a scan, and the small pieces of it that the UI asks for.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::rules::{Category, Class, Label};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub allocated: u64,
    /// The part of `allocated` that is not shared. Filled in by deep scans.
    pub private: u64,
    pub logical: u64,
    pub files: u64,
    /// Seconds since 1970, from the newest file inside.
    pub last_used: Option<i64>,
}

impl Totals {
    pub fn add(&mut self, other: &Totals) {
        self.allocated += other.allocated;
        self.private += other.private;
        self.logical += other.logical;
        self.files += other.files;
        self.last_used = self.last_used.max(other.last_used);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// macOS would ask the user about this folder, and the scan was told not to.
    NotAsked,
    NoPermission,
    OtherVolume,
    /// Stored in iCloud or another cloud drive. Reading it would download it.
    CloudOnly,
    ReadError,
}

#[derive(Debug, Clone)]
pub(crate) struct FileRecord {
    pub name: Box<str>,
    pub totals: Totals,
    pub class: Class,
    /// Set when this is a symlink to a folder on another drive.
    pub external: Option<Box<str>>,
    /// Stays the same when the file is renamed. 0 if it has several names.
    pub inode: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct Dir {
    pub name: Box<str>,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub class: Class,
    /// The folder itself plus the small files directly inside it.
    pub own: Totals,
    pub files: Vec<FileRecord>,
    pub skipped: Option<SkipReason>,
    /// Moved to the Trash since the scan.
    pub gone: bool,
    /// Stays the same when the folder is renamed.
    pub inode: u64,
    /// Add this to `own.allocated` for a size that two scans agree on, see
    /// `settle_hard_links`.
    pub shift: i64,
    /// Folders that came back since the scan, as numbers.
    returned: Vec<u32>,
}

impl Dir {
    pub fn new(name: Box<str>, parent: u32, class: Class) -> Self {
        Dir {
            name,
            parent,
            first_child: 0,
            child_count: 0,
            class,
            own: Totals::default(),
            files: Vec::new(),
            skipped: None,
            gone: false,
            inode: 0,
            shift: 0,
            returned: Vec::new(),
        }
    }

    fn children(&self) -> impl Iterator<Item = usize> {
        let scanned = self.first_child..self.first_child + self.child_count;
        scanned.chain(self.returned.iter().copied()).map(|id| id as usize)
    }
}

/// A folder's totals with everything below it included.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rolled {
    pub totals: Totals,
    /// The most careful label found in the folder.
    label: Label,
    skipped: bool,
    /// Space used by the folders inside that are Safe as a whole.
    safe: u64,
    /// Space used by everything inside that is labeled Don't touch itself.
    dont_touch: u64,
}

/// One pass from the end is enough: a subfolder always has a higher number than
/// the folder it is in.
pub(crate) fn roll_up(dirs: &[Dir]) -> Vec<Rolled> {
    let mut rolled: Vec<Rolled> = dirs
        .iter()
        .map(|dir| {
            let mut totals = dir.own;
            let mut label = dir.class.label;
            let mut dont_touch = if label == Label::DontTouch { dir.own.allocated } else { 0 };
            for file in &dir.files {
                totals.add(&file.totals);
                if file.class.label == Label::DontTouch {
                    dont_touch += file.totals.allocated;
                }
                label = label.max(file.class.label);
            }
            if dir.skipped.is_some() {
                label = label.max(Label::CheckFirst);
            }
            Rolled { totals, label, skipped: dir.skipped.is_some(), safe: 0, dont_touch }
        })
        .collect();
    for id in (0..dirs.len()).rev() {
        // Everything inside is included by now.
        if rolled[id].label == Label::Safe {
            rolled[id].safe = rolled[id].totals.allocated;
        }
        if id == 0 {
            break;
        }
        let child = rolled[id];
        let parent = &mut rolled[dirs[id].parent as usize];
        parent.totals.add(&child.totals);
        parent.label = parent.label.max(child.label);
        parent.skipped |= child.skipped;
        parent.safe += child.safe;
        parent.dont_touch += child.dont_touch;
    }
    rolled
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Folder,
    File,
    /// A folder that lives on another drive, with only a link left here.
    OnSsd,
    /// The files directly in a folder that are too small to list.
    SmallFiles,
    /// Items left out of this view because they are small.
    Rest,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewNode {
    pub kind: NodeKind,
    /// For folders: pass it to `Scan::view` to look inside.
    pub id: Option<u32>,
    pub name: String,
    pub path: Option<String>,
    /// Space used on disk. This is the size to show.
    pub allocated: u64,
    /// The part of `allocated` in folders that are Safe.
    pub safe: u64,
    /// The part of `allocated` that is labeled Don't touch. What is left after
    /// `safe` and this is Check first.
    pub dont_touch: u64,
    /// Deleting this frees at least this much. Only deep scans know.
    pub frees_at_least: Option<u64>,
    pub logical: u64,
    pub files: u64,
    pub last_used: Option<i64>,
    pub label: Label,
    pub category: Category,
    pub reason: &'static str,
    /// Why this folder itself was not read.
    pub skipped: Option<SkipReason>,
    /// True if something inside was not read, so the size may be too low.
    pub incomplete: bool,
    pub link_target: Option<String>,
    pub children: Vec<ViewNode>,
}

#[derive(Debug, Clone)]
pub struct ViewOptions {
    /// Levels below the folder.
    pub depth: usize,
    /// Most items listed directly in the folder.
    pub list: usize,
    /// Most items listed in each deeper folder.
    pub deeper: usize,
    /// Below the first level, items under this share of the whole are merged.
    pub min_share: f64,
}

impl Default for ViewOptions {
    fn default() -> Self {
        ViewOptions { depth: 4, list: 200, deeper: 30, min_share: 0.002 }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Crumb {
    pub id: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: SkipReason,
}

pub(crate) struct SafeFolder {
    pub path: PathBuf,
    pub totals: Totals,
    pub class: Class,
}

/// A folder or file in an `Outline`.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// 0 for the scanned folder. An entry is inside the last one before it with a
    /// smaller depth.
    pub depth: u16,
    pub name: String,
    pub is_file: bool,
    pub size: u64,
    pub inode: u64,
    pub label: Label,
    pub category: Category,
    /// Best named as a whole: looking inside would tell nobody more.
    pub is_unit: bool,
}

/// The big items of a scan, for comparing it with another one. Paths are relative
/// to the scanned folder.
#[derive(Debug, Default)]
pub(crate) struct Outline {
    pub entries: Vec<Entry>,
    /// Folders of unknown size.
    pub unread: Vec<PathBuf>,
    /// Folders on another drive: links to one, and places where one is connected.
    pub elsewhere: Vec<PathBuf>,
    /// By the number of the folder.
    sizes: Vec<i64>,
}

/// A finished or cancelled scan.
#[derive(Debug, Clone)]
pub struct Scan {
    dirs: Vec<Dir>,
    rolled: Vec<Rolled>,
    /// False if the scan was cancelled.
    pub complete: bool,
    pub deep: bool,
}

impl Outline {
    /// The size of any folder, also of a small one. 0 if it is not in the scan.
    pub fn size_in(&self, scan: &Scan, path: &Path) -> i64 {
        scan.find(&scan.root().join(path)).map_or(0, |id| self.sizes[id as usize])
    }
}

impl Scan {
    pub(crate) fn new(dirs: Vec<Dir>, complete: bool, deep: bool) -> Self {
        let rolled = roll_up(&dirs);
        Scan { dirs, rolled, complete, deep }
    }

    /// True if everything in the scanned folder was read and is Safe.
    pub(crate) fn is_safe(&self) -> bool {
        self.complete && self.rolled[0].label == Label::Safe
    }

    /// True if anything in the scanned folder is on the "never touch" list.
    pub(crate) fn holds_protected(&self) -> bool {
        self.rolled[0].label == Label::DontTouch
    }

    /// The outermost folders that are Safe as a whole. A folder for which `keeps`
    /// is true is opened instead, and listed second.
    pub(crate) fn safe_folders(&self, keeps: &dyn Fn(&Path) -> bool) -> (Vec<SafeFolder>, Vec<PathBuf>) {
        let (mut safe, mut kept) = (Vec::new(), Vec::new());
        let mut queue = vec![(0, PathBuf::from(&*self.dirs[0].name))];
        while let Some((id, path)) = queue.pop() {
            let (dir, rolled) = (&self.dirs[id], &self.rolled[id]);
            if keeps(&path) {
                kept.push(path.clone());
            } else if rolled.label == Label::Safe {
                safe.push(SafeFolder { path, totals: rolled.totals, class: dir.class });
                continue;
            }
            let folders = dir.children().filter(|&id| !self.dirs[id].gone);
            queue.extend(folders.map(|id| (id, path.join(&*self.dirs[id].name))));
        }
        (safe, kept)
    }

    /// Takes an item that was moved away out of the result, so that the map is
    /// right again without a new scan. The numbers of other folders stay the same.
    pub fn forget(&mut self, path: &Path, allocated: u64) {
        let Ok(inside) = path.strip_prefix(&*self.dirs[0].name) else { return };
        let mut id = 0;
        let mut names = inside.iter().map(|name| name.to_string_lossy()).peekable();
        while let Some(name) = names.next() {
            let child = {
                let mut folders = self.dirs[id].children();
                folders.find(|&id| !self.dirs[id].gone && *self.dirs[id].name == *name)
            };
            if let Some(child) = child {
                id = child;
                continue;
            }
            if names.peek().is_some() {
                return;
            }
            let dir = &mut self.dirs[id];
            if let Some(at) = dir.files.iter().position(|file| *file.name == *name) {
                dir.files.remove(at);
            } else {
                // One of the small files, which are only known as a sum.
                dir.own.allocated = dir.own.allocated.saturating_sub(allocated);
                dir.own.private = dir.own.private.min(dir.own.allocated);
                dir.own.logical = dir.own.logical.min(dir.own.allocated);
                dir.own.files = dir.own.files.saturating_sub(1);
            }
            self.rolled = roll_up(&self.dirs);
            return;
        }
        // Folders inside have higher numbers, so one pass reaches all of them.
        for inner in id..self.dirs.len() {
            if inner == id || (inner > 0 && self.dirs[self.dirs[inner].parent as usize].gone) {
                let dir = &mut self.dirs[inner];
                dir.gone = true;
                dir.own = Totals::default();
                dir.shift = 0;
                dir.files.clear();
                dir.skipped = None;
            }
        }
        self.rolled = roll_up(&self.dirs);
    }

    /// The number of a folder, unless it is not in the result.
    pub fn find(&self, path: &Path) -> Option<u32> {
        let mut id = 0;
        for name in path.strip_prefix(&*self.dirs[0].name).ok()? {
            let name = name.to_string_lossy();
            let mut folders = self.dirs[id].children();
            id = folders.find(|&id| !self.dirs[id].gone && *self.dirs[id].name == *name)?;
        }
        Some(id as u32)
    }

    /// Shows a folder that came back from a drive, in the place of its link.
    /// `folder` is a scan of only this folder.
    pub fn came_back(&mut self, folder: Scan) {
        let path = PathBuf::from(&*folder.dirs[0].name);
        let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else { return };
        let Some(parent) = self.find(parent) else { return };
        if self.find(&path).is_some() {
            return;
        }
        let name = name.to_string_lossy();
        let first = self.dirs.len() as u32;
        let above = &mut self.dirs[parent as usize];
        above.files.retain(|file| *file.name != *name);
        above.returned.push(first);
        for (number, mut dir) in folder.dirs.into_iter().enumerate() {
            if number == 0 {
                dir.name = (*name).into();
                dir.parent = parent;
            } else {
                dir.parent += first;
            }
            dir.first_child += first;
            dir.returned.iter_mut().for_each(|id| *id += first);
            self.dirs.push(dir);
        }
        self.rolled = roll_up(&self.dirs);
    }

    /// Shows a folder that was moved to a drive: a link in its place, and the
    /// original next to it under the name of its backup.
    pub fn stashed(&mut self, path: &Path, backup: &str, target: &Path) {
        let Some(id) = self.find(path).filter(|&id| id != 0) else { return };
        let id = id as usize;
        let name = std::mem::replace(&mut self.dirs[id].name, backup.into());
        let class = self.dirs[id].class;
        let parent = self.dirs[id].parent as usize;
        let external = Some(target.to_string_lossy().into());
        let link = FileRecord { name, totals: Totals::default(), class, external, inode: 0 };
        self.dirs[parent].files.push(link);
        self.rolled = roll_up(&self.dirs);
    }

    /// The links to other drives, each with the place it leads to. Those among things
    /// that a tool can make again are left out.
    pub(crate) fn outside_links(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut links = Vec::new();
        for (id, dir) in self.dirs.iter().enumerate().filter(|(_, dir)| !dir.gone) {
            for file in dir.files.iter().filter(|file| file.class.label != Label::Safe) {
                if let Some(target) = &file.external {
                    links.push((self.path_of(id as u32).join(&*file.name), PathBuf::from(&**target)));
                }
            }
        }
        links
    }

    /// The folders directly in a folder, with their sizes. Those that could not be
    /// read are left out.
    pub(crate) fn folders_in(&self, id: u32) -> impl Iterator<Item = (u64, u32)> {
        let folders = self.dirs[id as usize].children();
        folders
            .filter(|&id| !self.dirs[id].gone && self.dirs[id].skipped.is_none())
            .map(|id| (self.rolled[id].totals.allocated, id as u32))
    }

    /// The size of a folder, or 0 if the scan does not have it.
    pub(crate) fn size_of(&self, path: &Path) -> u64 {
        self.find(path).map_or(0, |id| self.rolled[id as usize].totals.allocated)
    }

    /// True if anything in this folder is on the "never touch" list.
    pub(crate) fn protects(&self, id: u32) -> bool {
        self.rolled[id as usize].label == Label::DontTouch
    }

    pub(crate) fn path_of(&self, id: u32) -> PathBuf {
        let (mut id, mut names) = (id as usize, Vec::new());
        while id != 0 {
            names.push(&*self.dirs[id].name);
            id = self.dirs[id].parent as usize;
        }
        names.iter().rev().fold(self.root().to_path_buf(), |path, name| path.join(name))
    }

    /// The scanned folder.
    pub fn root(&self) -> &Path {
        Path::new(&*self.dirs[0].name)
    }

    /// Everything of at least `min` bytes.
    pub(crate) fn outline(&self, min: u64) -> Outline {
        let mut sizes: Vec<i64> = self.dirs.iter().map(|dir| dir.shift).collect();
        for id in (1..self.dirs.len()).rev() {
            sizes[self.dirs[id].parent as usize] += sizes[id];
        }
        for (size, rolled) in sizes.iter_mut().zip(&self.rolled) {
            *size += rolled.totals.allocated as i64;
        }
        let mut outline = Outline { sizes, ..Outline::default() };
        // A stack puts everything inside a folder right behind it.
        let mut queue = vec![(0, 0, PathBuf::new())];
        while let Some((id, depth, path)) = queue.pop() {
            let (dir, rolled) = (&self.dirs[id], &self.rolled[id]);
            match dir.skipped {
                Some(SkipReason::NotAsked | SkipReason::NoPermission | SkipReason::ReadError) => {
                    outline.unread.push(path.clone())
                }
                Some(SkipReason::OtherVolume) => outline.elsewhere.push(path.clone()),
                // These really use no space here.
                Some(SkipReason::CloudOnly) | None => {}
            }
            let links = dir.files.iter().filter(|file| file.external.is_some());
            outline.elsewhere.extend(links.map(|file| path.join(&*file.name)));
            let size = outline.sizes[id].max(0) as u64;
            if size >= min || id == 0 {
                outline.entries.push(Entry {
                    depth,
                    name: dir.name.to_string(),
                    is_file: false,
                    size,
                    inode: dir.inode,
                    label: rolled.label,
                    category: dir.class.category,
                    is_unit: rolled.label == Label::Safe || dir.class.label == Label::DontTouch,
                });
                let files = dir.files.iter().filter(|file| file.inode != 0 && file.totals.allocated >= min);
                outline.entries.extend(files.map(|file| Entry {
                    depth: depth + 1,
                    name: file.name.to_string(),
                    is_file: true,
                    size: file.totals.allocated,
                    inode: file.inode,
                    label: file.class.label,
                    category: file.class.category,
                    is_unit: true,
                }));
            }
            let folders = dir.children().filter(|&id| !self.dirs[id].gone);
            queue.extend(folders.map(|id| (id, depth + 1, path.join(&*self.dirs[id].name))));
        }
        outline
    }

    pub fn folder_count(&self) -> usize {
        self.dirs.len()
    }

    /// A folder and the biggest items in it. The root has number 0.
    pub fn view(&self, id: u32, options: &ViewOptions) -> Option<ViewNode> {
        let dir = self.dirs.get(id as usize)?;
        (!dir.gone).then(|| view(&self.dirs, &self.rolled, id, self.deep, options))
    }

    /// The folders from the root down to `id`, both included.
    pub fn breadcrumbs(&self, id: u32) -> Vec<Crumb> {
        ancestors(&self.dirs, id)
            .into_iter()
            .map(|id| Crumb { id, name: self.dirs[id as usize].name.to_string() })
            .collect()
    }

    pub fn skipped(&self) -> Vec<Skipped> {
        (0u32..)
            .zip(&self.dirs)
            .filter_map(|(id, dir)| {
                let path = path_of(&self.dirs, id).to_string_lossy().into_owned();
                dir.skipped.map(|reason| Skipped { path, reason })
            })
            .collect()
    }
}

fn ancestors(dirs: &[Dir], id: u32) -> Vec<u32> {
    if id as usize >= dirs.len() {
        return Vec::new();
    }
    let mut chain = vec![id];
    let mut current = id;
    while current != 0 {
        current = dirs[current as usize].parent;
        chain.push(current);
    }
    chain.reverse();
    chain
}

fn path_of(dirs: &[Dir], id: u32) -> PathBuf {
    ancestors(dirs, id).into_iter().map(|id| &*dirs[id as usize].name).collect()
}

pub(crate) fn view(dirs: &[Dir], rolled: &[Rolled], id: u32, deep: bool, options: &ViewOptions) -> ViewNode {
    let min_size = (rolled[id as usize].totals.allocated as f64 * options.min_share) as u64;
    let builder = Builder { dirs, rolled, deep, options, min_size };
    builder.folder(id as usize, path_of(dirs, id), 0)
}

struct Builder<'a> {
    dirs: &'a [Dir],
    rolled: &'a [Rolled],
    deep: bool,
    options: &'a ViewOptions,
    min_size: u64,
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Folder(usize),
    File(&'a FileRecord),
    Small,
}

impl Builder<'_> {
    fn folder(&self, id: usize, path: PathBuf, level: usize) -> ViewNode {
        let dir = &self.dirs[id];
        let rolled = &self.rolled[id];
        let children = if level < self.options.depth { self.children(id, &path, level) } else { Vec::new() };
        ViewNode {
            id: Some(id as u32),
            path: Some(path.to_string_lossy().into_owned()),
            skipped: dir.skipped,
            incomplete: rolled.skipped,
            children,
            safe: rolled.safe,
            dont_touch: rolled.dont_touch,
            ..self.node(NodeKind::Folder, &dir.name, &rolled.totals, raised(dir.class, rolled))
        }
    }

    fn children(&self, id: usize, path: &Path, level: usize) -> Vec<ViewNode> {
        let dir = &self.dirs[id];
        let folders = dir.children().filter(|&id| !self.dirs[id].gone);
        let mut items: Vec<Item> = folders.map(Item::Folder).collect();
        items.extend(dir.files.iter().map(Item::File));
        if dir.own.files > 0 || dir.own.allocated > 0 {
            items.push(Item::Small);
        }
        let totals = |item: &Item| match item {
            Item::Folder(id) => self.rolled[*id].totals,
            Item::File(file) => file.totals,
            Item::Small => dir.own,
        };
        items.sort_by_key(|item| Reverse(totals(item).allocated));

        let (limit, min_size) =
            if level == 0 { (self.options.list, 0) } else { (self.options.deeper, self.min_size) };
        let mut nodes = Vec::new();
        let mut rest = Totals::default();
        let mut rest_count = 0;
        let mut rest_class = dir.class;
        let mut rest_incomplete = false;
        let mut rest_safe = 0;
        let mut rest_dont_touch = 0;
        for (position, item) in items.iter().enumerate() {
            let totals = totals(item);
            // Moved folders use no space here, but must stay visible.
            let on_ssd = matches!(item, Item::File(file) if file.external.is_some());
            if !on_ssd && (position >= limit || totals.allocated < min_size) {
                rest.add(&totals);
                rest_count += 1;
                if let Item::File(file) = item
                    && file.class.label == Label::DontTouch
                {
                    rest_dont_touch += totals.allocated;
                }
                if let Item::Folder(id) = item {
                    rest_dont_touch += self.rolled[*id].dont_touch;
                    rest_class = raised(rest_class, &self.rolled[*id]);
                    rest_incomplete |= self.rolled[*id].skipped;
                    rest_safe += self.rolled[*id].safe;
                }
                continue;
            }
            nodes.push(match *item {
                Item::Folder(id) => self.folder(id, path.join(&*self.dirs[id].name), level + 1),
                Item::File(file) => ViewNode {
                    path: Some(path.join(&*file.name).to_string_lossy().into_owned()),
                    link_target: file.external.as_deref().map(str::to_owned),
                    ..self.node(
                        if on_ssd { NodeKind::OnSsd } else { NodeKind::File },
                        &file.name,
                        &totals,
                        file.class,
                    )
                },
                Item::Small => self.node(NodeKind::SmallFiles, "Small files", &totals, dir.class),
            });
        }
        if rest_count > 0 {
            let name = if rest_count == 1 {
                "1 smaller item".to_owned()
            } else {
                format!("{rest_count} smaller items")
            };
            nodes.push(ViewNode {
                incomplete: rest_incomplete,
                safe: rest_safe,
                dont_touch: rest_dont_touch,
                ..self.node(NodeKind::Rest, &name, &rest, rest_class)
            });
        }
        nodes
    }

    fn node(&self, kind: NodeKind, name: &str, totals: &Totals, class: Class) -> ViewNode {
        ViewNode {
            kind,
            id: None,
            name: name.to_owned(),
            path: None,
            allocated: totals.allocated,
            safe: if class.label == Label::Safe { totals.allocated } else { 0 },
            dont_touch: if class.label == Label::DontTouch { totals.allocated } else { 0 },
            frees_at_least: self.deep.then_some(totals.private),
            logical: totals.logical,
            files: totals.files,
            last_used: totals.last_used,
            label: class.label,
            category: class.category,
            reason: class.reason,
            skipped: None,
            incomplete: false,
            link_target: None,
            children: Vec::new(),
        }
    }
}

/// A folder is only as safe as the most delicate thing inside it.
fn raised(mut class: Class, rolled: &Rolled) -> Class {
    if rolled.label <= class.label {
        return class;
    }
    class.label = rolled.label;
    class.reason = match rolled.label {
        Label::DontTouch => "Contains items that HamsterDisk never touches.",
        _ if rolled.skipped => "Part of this folder could not be read.",
        _ => "Contains items to check first.",
    };
    class
}
