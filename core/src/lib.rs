//! The free, open part of HamsterDisk: the disk scanner, the safety rules,
//! cleaning, uninstalling apps, and moving folders to another drive.
//!
//! All deletes, renames and links go through the `change` module.

pub mod change;
pub mod clean;
pub mod fingerprint;
pub mod growth;
pub mod moves;
mod platform;
pub mod rules;
pub mod scan;
pub mod size;
pub mod trash;
mod tree;
pub mod uninstall;
pub mod volume;

pub use rules::{Category, Label, Rules};
pub use scan::{CancelToken, Progress, ScanError, ScanOptions, scan, stay_quiet};
pub use tree::{Crumb, NodeKind, Scan, SkipReason, Skipped, ViewNode, ViewOptions};
