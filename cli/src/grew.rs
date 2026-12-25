//! `ham grew`: what grew since last week.

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Args;
use hamsterdisk_core::ScanOptions;
use hamsterdisk_core::growth::{History, MIN_GROWTH, Report};
use hamsterdisk_core::size::human;

#[derive(Args)]
pub struct Grew {
    /// Folder to look at [default: your home folder]
    path: Option<PathBuf>,
    /// Items to show
    #[arg(short = 'n', long, default_value_t = 15, value_parser = clap::value_parser!(u32).range(1..))]
    top: u32,
    /// Print JSON instead of text
    #[arg(long)]
    json: bool,
}

pub fn grew(options: Grew) -> Result<bool, Box<dyn Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let path = options.path.unwrap_or_else(|| home.clone());
    // Before the scan, so that a problem with the records shows at once.
    let mut history = History::open(&home)?;
    let scan = super::scan_with_progress(&path, &ScanOptions::new(home))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let report = history.check(&scan, now as i64)?;

    let mut out = io::stdout().lock();
    if options.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&serde_json::json!({ "report": report }))?)?;
        return Ok(true);
    }
    match report {
        Some(report) => print(&mut out, &report, options.top as usize)?,
        None => {
            writeln!(out, "Saved the first scan of {}.", scan.root().display())?;
            writeln!(out, "Run this again in a few days to see what grew.")?;
        }
    }
    Ok(true)
}

fn print(out: &mut impl Write, report: &Report, top: usize) -> io::Result<()> {
    let ago = ago(report.until - report.since);
    writeln!(out, "What grew in {} since {} ({ago})\n", report.root.display(), report.since_text())?;
    for item in report.grown.iter().take(top) {
        let path = item.path.strip_prefix(&report.root).unwrap_or(&item.path);
        let slash = if item.is_file { "" } else { "/" };
        let (growth, size) = (format!("+{}", human(item.growth)), human(item.size));
        writeln!(
            out,
            "{growth:>9}  now {size:<7}  {:<11}  {}{slash}",
            super::label(item.label),
            path.display()
        )?;
    }
    let more = report.grown.len().saturating_sub(top);
    if more > 0 {
        writeln!(out, "And {more} more. To see them, add --top {}.", report.grown.len())?;
    }
    if report.scattered > 0 {
        writeln!(out, "{:>9}  spread over many small items", format!("+{}", human(report.scattered)))?;
    }
    if report.grown.is_empty() && report.scattered == 0 {
        writeln!(out, "Nothing grew by {} or more.", human(MIN_GROWTH))?;
    }
    writeln!(out, "\nAll together: {} then, {} now.", human(report.before), human(report.after))?;
    writeln!(out, "Free space: {} then, {} now.", human(report.free_before), human(report.free_after))?;
    if !report.covers_a_week() {
        writeln!(out, "There is no scan from a week ago yet, so this compares with the oldest one.")?;
    }
    if report.not_compared > 0 {
        let folders = if report.not_compared == 1 {
            "1 folder".into()
        } else {
            format!("{} folders", report.not_compared)
        };
        writeln!(
            out,
            "Not compared: {folders} that could not be read this time or last time. Full Disk Access for your terminal includes them."
        )?;
    }
    Ok(())
}

fn ago(seconds: i64) -> String {
    let count =
        |number: i64, unit: &str| format!("{number} {unit}{} ago", if number == 1 { "" } else { "s" });
    match seconds {
        ..60 => "just now".into(),
        60..3600 => count(seconds / 60, "minute"),
        3600..86_400 => count(seconds / 3600, "hour"),
        // Six and a half days are a week here.
        _ => count((seconds + 43_200) / 86_400, "day"),
    }
}
