//! The free, open part of HamsterDisk: the disk scanner and the safety rules.
//!
//! Milestone 1 is read-only. Nothing in this crate creates, changes, moves or
//! deletes anything on the scanned disk.

mod platform;
pub mod rules;
pub mod scan;
pub mod size;
mod tree;
pub mod volume;

pub use rules::{Category, Label, Rules};
pub use scan::{CancelToken, Progress, ScanError, ScanOptions, scan};
pub use tree::{Crumb, NodeKind, Scan, SkipReason, Skipped, ViewNode, ViewOptions};
