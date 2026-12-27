//! Links to folders on other drives that somebody made without HamsterDisk. They are
//! only shown: nothing here changes them, or what they lead to.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Moves, Result};
use crate::scan::{CancelToken, ScanError, ScanOptions, scan};
use crate::tree::Scan;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnLink {
    pub path: PathBuf,
    pub target: PathBuf,
    /// The name of the drive.
    pub drive: String,
    pub state: LinkState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Online,
    /// The drive is not connected.
    Away,
    /// The drive is here, but there is no such folder.
    Broken,
}

impl Moves {
    /// The links in a scan that lead to folders on other drives, without those that
    /// HamsterDisk made.
    pub fn own_links(&self, scan: &Scan) -> Result<Vec<OwnLink>> {
        let ours: HashSet<PathBuf> = self.records()?.into_iter().map(|record| record.original_path).collect();
        let connected: HashSet<PathBuf> =
            self.connected()?.into_iter().map(|volume| volume.mount_point).collect();
        let is_shown = |path: &Path| {
            self.rules.inside_home(path).is_some_and(|inside| {
                // Links in hidden folders and projects are the business of some tool.
                !inside.split('/').any(|part| part.starts_with('.') || self.rules.is_project_part(part))
            })
        };
        let links =
            scan.outside_links().into_iter().filter(|(path, _)| is_shown(path) && !ours.contains(path));
        let mut links: Vec<OwnLink> = links
            .filter_map(|(path, target)| {
                let root: PathBuf = target.iter().take(3).collect();
                let state = match (connected.contains(&root), target.metadata()) {
                    (false, _) => LinkState::Away,
                    (true, Ok(meta)) if meta.is_dir() => LinkState::Online,
                    (true, Ok(_)) => return None,
                    (true, Err(_)) => LinkState::Broken,
                };
                let drive = root.file_name()?.to_string_lossy().into_owned();
                Some(OwnLink { path, target, drive, state })
            })
            .collect();
        links.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(links)
    }

    /// Measures the folder that a link leads to.
    pub fn measure_link(&self, link: &OwnLink, cancel: &CancelToken) -> std::result::Result<u64, ScanError> {
        let options = ScanOptions { background: true, ..ScanOptions::new(&self.home) };
        scan(&link.target, &options, cancel, &mut |_| {}).map(|scan| scan.size_of(scan.root()))
    }
}
