use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hamsterdisk_core::size::human;
use hamsterdisk_core::{
    CancelToken, Label, NodeKind, Scan, ScanOptions, SkipReason, ViewNode, ViewOptions, scan,
};

/// Small SSD? Stash it.
#[derive(Parser)]
#[command(name = "ham", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what fills a folder. Changes nothing on disk.
    Scan {
        /// Folder to scan [default: your home folder]
        path: Option<PathBuf>,
        /// Levels of folders to show
        #[arg(short, long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=20))]
        depth: u8,
        /// Items to show in each folder
        #[arg(short = 'n', long, default_value_t = 15, value_parser = clap::value_parser!(u32).range(1..))]
        top: u32,
        /// Can take longer: also find how much space deleting would really free, and marked caches
        #[arg(long)]
        deep: bool,
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let Cli { command: Command::Scan { path, depth, top, deep, json } } = Cli::parse();
    match run(path, depth, top, deep, json) {
        Ok(()) => ExitCode::SUCCESS,
        // For example `ham scan | head`.
        Err(error) if is_broken_pipe(&*error) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ham: {error}");
            ExitCode::FAILURE
        }
    }
}

fn is_broken_pipe(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
}

fn run(
    path: Option<PathBuf>,
    depth: u8,
    top: u32,
    deep: bool,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let path = path.unwrap_or_else(|| home.clone());
    let show_progress = io::stderr().is_terminal();
    let scan_options = ScanOptions { deep, ..ScanOptions::new(home) };
    let result = scan(&path, &scan_options, &CancelToken::default(), &mut |progress| {
        if show_progress {
            eprint!("\r\x1b[KScanning: {} in {} files", human(progress.allocated), progress.files);
        }
    })?;
    if show_progress {
        eprint!("\r\x1b[K");
    }

    let options =
        ViewOptions { depth: depth.into(), list: top as usize, deeper: top as usize, min_share: 0.005 };
    let root = result.view(0, &options).expect("a scan always has a root");
    let mut out = io::stdout().lock();
    if json {
        let report = serde_json::json!({ "root": root, "skipped": result.skipped() });
        writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    } else {
        writeln!(out, "{:>8}  {:<11}  {}", human(root.allocated), label(root.label), root.name)?;
        print_children(&mut out, &root, 1)?;
        writeln!(out, "\n{} is in folders labeled Safe.", human(root.safe))?;
        if let Some(size) = root.frees_at_least {
            writeln!(out, "{} is not shared with clones, snapshots or hard links.", human(size))?;
        }
        print_notes(&mut out, &result)?;
    }
    Ok(())
}

fn print_children(out: &mut impl Write, node: &ViewNode, level: usize) -> io::Result<()> {
    for child in &node.children {
        let (size, label) = match child.kind {
            NodeKind::OnSsd => ("0 B".to_owned(), "On SSD"),
            _ => (human(child.allocated), label(child.label)),
        };
        let slash = if child.kind == NodeKind::Folder { "/" } else { "" };
        writeln!(out, "{size:>8}  {label:<11}  {}{}{slash}", "  ".repeat(level), child.name)?;
        print_children(out, child, level + 1)?;
    }
    Ok(())
}

fn print_notes(out: &mut impl Write, scan: &Scan) -> io::Result<()> {
    let skipped = scan.skipped();
    let count = |reason| skipped.iter().filter(|item| item.reason == reason).count();
    let notes = [
        (SkipReason::NoPermission, "could not be read. Give your terminal Full Disk Access to include them"),
        (SkipReason::ReadError, "could not be read because of a disk error"),
        (SkipReason::CloudOnly, "are only in the cloud and use no space here"),
        (SkipReason::OtherVolume, "are on another volume"),
    ];
    for (reason, text) in notes {
        if count(reason) > 0 {
            writeln!(out, "\nSkipped folders: {} {text}.", count(reason))?;
        }
    }
    writeln!(
        out,
        "\nSizes are space used on disk. Removing something can free less, because of APFS clones and snapshots."
    )
}

fn label(label: Label) -> &'static str {
    match label {
        Label::Safe => "Safe",
        Label::CheckFirst => "Check first",
        Label::DontTouch => "Don't touch",
    }
}
