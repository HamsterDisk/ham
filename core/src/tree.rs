//! The result of a scan, and the small pieces of it that the UI asks for.

use std::cmp::Reverse;
use std::path::PathBuf;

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
    NoPermission,
    OtherVolume,
    /// Stored in iCloud or another cloud drive. Reading it would download it.
    CloudOnly,
    ReadError,
}

#[derive(Debug)]
pub(crate) struct FileRecord {
    pub name: Box<str>,
    pub totals: Totals,
    pub class: Class,
    /// Set when this is a symlink to a folder on another drive.
    pub external: Option<Box<str>>,
}

#[derive(Debug)]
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
        }
    }

    fn children(&self) -> std::ops::Range<usize> {
        self.first_child as usize..(self.first_child + self.child_count) as usize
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

/// A finished or cancelled scan.
#[derive(Debug)]
pub struct Scan {
    dirs: Vec<Dir>,
    rolled: Vec<Rolled>,
    /// False if the scan was cancelled.
    pub complete: bool,
    pub deep: bool,
}

impl Scan {
    pub(crate) fn new(dirs: Vec<Dir>, complete: bool, deep: bool) -> Self {
        let rolled = roll_up(&dirs);
        Scan { dirs, rolled, complete, deep }
    }

    pub fn folder_count(&self) -> usize {
        self.dirs.len()
    }

    /// A folder and the biggest items in it. The root has number 0.
    pub fn view(&self, id: u32, options: &ViewOptions) -> Option<ViewNode> {
        ((id as usize) < self.dirs.len()).then(|| view(&self.dirs, &self.rolled, id, self.deep, options))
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

    fn children(&self, id: usize, path: &std::path::Path, level: usize) -> Vec<ViewNode> {
        let dir = &self.dirs[id];
        let mut items: Vec<Item> = dir.children().map(Item::Folder).collect();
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
