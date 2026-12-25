//! The free, open part of HamsterDisk: the disk scanner, the safety rules and
//! cleaning.
//!
//! Only the `clean` module changes anything on disk.

pub mod clean;
mod platform;
pub mod rules;
pub mod scan;
pub mod size;
mod tree;
pub mod volume;

pub use rules::{Category, Label, Rules};
pub use scan::{CancelToken, Progress, ScanError, ScanOptions, scan};
pub use tree::{Crumb, NodeKind, Scan, SkipReason, Skipped, ViewNode, ViewOptions};
