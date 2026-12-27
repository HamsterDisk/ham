mod grew;
mod moving;
mod uninstall;

use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hamsterdisk_core::clean::{
    Item, LeftOutReason, Plan, Report, SystemTrash, clean, history, plan, put_back,
};
use hamsterdisk_core::rules::About;
use hamsterdisk_core::size::human;
use hamsterdisk_core::{
    CancelToken, Label, NodeKind, Scan, ScanError, ScanOptions, SkipReason, ViewNode, ViewOptions, scan,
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
    /// Show what grew since last week. Saves folder sizes on this Mac to compare with later.
    Grew(grew::Grew),
    /// Move items labeled Safe to the Trash. Shows them and asks first.
    Clean {
        /// Files or folders to look in [default: your home folder]
        paths: Vec<PathBuf>,
        /// Show what would be moved, and stop there
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Move without asking
        #[arg(short, long)]
        yes: bool,
        /// Also move folders of projects that were worked on in the last 30 days
        #[arg(long, conflicts_with_all = ["undo", "history"])]
        active: bool,
        /// Put the items of a clean back: the last one, or one from --history
        #[arg(long, value_name = "NUMBER", num_args = 0..=1, conflicts_with_all = ["dry_run", "yes"])]
        undo: Option<Option<u64>>,
        /// List the cleans and uninstalls that can still be undone
        #[arg(long, conflicts_with_all = ["paths", "dry_run", "yes", "undo"])]
        history: bool,
    },
    /// Move an app and what it left on your disk to the Trash. Shows the list and asks first.
    Uninstall(uninstall::Uninstall),
    /// Move a folder to an external SSD. It keeps working from its old place. (Beta)
    Wormhole(moving::Wormhole),
    /// Move a folder back from the SSD. (Beta)
    Fetch(moving::Fetch),
    /// Show the moved folders, and whether they can be reached
    Status {
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Reconnect moved folders after their drive was away
    Repair(moving::Repair),
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    if !matches!(command, Command::Uninstall(_)) {
        // Neither a program nor somebody who wants JSON can answer.
        let is_watched = io::stdin().is_terminal() && io::stdout().is_terminal();
        uninstall::remind(is_watched && env::args().all(|option| option != "--json"));
    }
    let result = match command {
        Command::Scan { path, depth, top, deep, json } => {
            run_scan(path, depth, top, deep, json).map(|()| true)
        }
        Command::Grew(options) => grew::grew(options),
        Command::Clean { undo: Some(id), .. } => run_undo(id),
        Command::Clean { history: true, .. } => run_history(),
        Command::Clean { paths, dry_run, yes, active, .. } => run_clean(paths, dry_run, yes, active),
        Command::Uninstall(options) => uninstall::uninstall(options),
        Command::Wormhole(options) => moving::wormhole(options),
        Command::Fetch(options) => moving::fetch(options),
        Command::Status { json } => moving::status(json),
        Command::Repair(options) => moving::repair(options),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        // Something could not be moved, and the output says what.
        Ok(false) => ExitCode::FAILURE,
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

fn run_scan(
    path: Option<PathBuf>,
    depth: u8,
    top: u32,
    deep: bool,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let path = path.unwrap_or_else(|| home.clone());
    let result = scan_with_progress(&path, &ScanOptions { deep, ..ScanOptions::new(home) })?;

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

fn scan_with_progress(path: &Path, options: &ScanOptions) -> Result<Scan, ScanError> {
    let show_progress = io::stderr().is_terminal();
    let result = scan(path, options, &CancelToken::default(), &mut |progress| {
        if show_progress {
            eprint!("\r\x1b[KScanning: {} in {} files", human(progress.allocated), progress.files);
        }
    });
    if show_progress {
        eprint!("\r\x1b[K");
    }
    result
}

/// Returns false if an item could not be moved.
fn run_clean(
    paths: Vec<PathBuf>,
    dry_run: bool,
    yes: bool,
    with_active: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let targets = if paths.is_empty() { vec![home.clone()] } else { paths };
    let show_progress = io::stderr().is_terminal();
    if show_progress {
        eprint!("Looking for Safe items…");
    }
    let plan = plan(&targets, &home, &CancelToken::default());
    if show_progress {
        eprint!("\r\x1b[K");
    }
    let mut plan = plan?;
    let is_active = |item: &Item| item.project.as_ref().is_some_and(|project| project.active);
    let active: Vec<Item> = plan.items.extract_if(.., |item| !with_active && is_active(item)).collect();
    print_plan(&mut io::stdout().lock(), &plan, &active)?;
    if plan.items.is_empty() || dry_run {
        return Ok(true);
    }
    if !yes {
        if !io::stdin().is_terminal() {
            return Err("nothing was moved. Add --yes to move these without being asked".into());
        }
        println!();
        if !ask(&format!("Move {} to the Trash?", items(plan.items.len())))? {
            println!("Nothing was moved.");
            return Ok(true);
        }
    }
    let count = plan.items.len();
    let report = clean(&plan.items, &home, &SystemTrash, &mut |done| {
        if show_progress {
            eprint!("\r\x1b[KMoving: {done} of {count}");
        }
    });
    if show_progress {
        eprint!("\r\x1b[K");
    }
    let report = report?;
    let mut out = io::stdout().lock();
    writeln!(out, "\nMoved {} ({}) to the Trash.", items(report.moved.len()), human(report.allocated()))?;
    print_kept(&mut out, &report)?;
    if !report.moved.is_empty() {
        print_free_space(&mut out, &report)?;
        writeln!(out, "Items in the Trash still use space. Empty the Trash in Finder to free it.")?;
        writeln!(out, "To put them back before that, run: ham clean --undo {}", report.id)?;
    }
    Ok(report.kept.is_empty())
}

fn run_history() -> Result<bool, Box<dyn std::error::Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let history = history(&home)?;
    let mut out = io::stdout().lock();
    for past in &history {
        let (what, command) = match &past.app {
            Some(app) => (format!("Uninstalled {app}, "), "uninstall"),
            None => (String::new(), "clean"),
        };
        writeln!(
            out,
            "{}  {what}{}, {}. To undo: ham {command} --undo {}",
            past.when(),
            items(past.moved.len()),
            human(past.allocated()),
            past.id
        )?;
        for moved in &past.moved {
            writeln!(out, "  {}", moved.place().display())?;
        }
    }
    if history.is_empty() {
        writeln!(out, "There is nothing to undo.")?;
    }
    Ok(true)
}

fn run_undo(id: Option<u64>) -> Result<bool, Box<dyn std::error::Error>> {
    let home = env::home_dir().ok_or("can't find your home folder")?;
    let report = put_back(&home, id)?;
    let mut out = io::stdout().lock();
    writeln!(out, "Put {} ({}) back.", items(report.moved.len()), human(report.allocated()))?;
    print_kept(&mut out, &report)?;
    Ok(report.kept.is_empty())
}

/// The items of each kind together, so that what they have in common is said once.
/// Both the kinds and the items in them start with the biggest.
fn by_kind(items: &[Item]) -> Vec<(About, Vec<&Item>)> {
    let mut kinds: Vec<(About, Vec<&Item>)> = Vec::new();
    for item in items {
        match kinds.iter_mut().find(|(about, _)| *about == item.about) {
            Some((_, items)) => items.push(item),
            None => kinds.push((item.about, vec![item])),
        }
    }
    kinds.sort_by_key(|(_, items)| std::cmp::Reverse(items.iter().map(|item| item.allocated).sum::<u64>()));
    kinds
}

fn worked_on(item: &Item) -> String {
    let Some(project) = &item.project else { return String::new() };
    match project.day() {
        Some(day) => format!(", project last worked on {day}"),
        None => ", can't tell when its project was last worked on".into(),
    }
}

fn print_plan(out: &mut impl Write, plan: &Plan, active: &[Item]) -> io::Result<()> {
    if plan.items.is_empty() {
        writeln!(out, "Found nothing to clean that is labeled Safe.")?;
    }
    for (about, items) in by_kind(&plan.items) {
        writeln!(out, "{}\n  {}\n  {}", about.title, about.effect, about.advice)?;
        for item in items {
            let slash = if item.is_folder { "/" } else { "" };
            let (size, path) = (human(item.allocated), item.path.display());
            writeln!(out, "{size:>10}  {path}{slash}{}", worked_on(item))?;
        }
        writeln!(out)?;
    }
    if !plan.items.is_empty() {
        let (least, most) = (human(plan.frees_at_least()), human(plan.allocated()));
        writeln!(out, "{} in {}, all labeled Safe.", most, items(plan.items.len()))?;
        if least == most {
            writeln!(out, "Frees {most} once the Trash is emptied.")?;
        } else {
            writeln!(
                out,
                "Frees up to {most} once the Trash is emptied. Copies of these files or macOS snapshots can keep the space in use for longer."
            )?;
        }
    }
    for item in active {
        let (path, size) = (item.path.display(), human(item.allocated));
        writeln!(out, "Left out: {path} ({size}){}.", worked_on(item))?;
    }
    if !active.is_empty() {
        writeln!(out, "To clean folders of active projects too, add --active.")?;
    }
    for item in &plan.left_out {
        let why = match (item.reason, &item.used_by) {
            (LeftOutReason::NotYours, _) => "belongs to another user or to macOS".to_owned(),
            (_, Some(program)) if !item.apps.is_empty() => format!("quit {program} to clean this too"),
            (_, Some(program)) => format!("{program} is using it"),
            (_, None) => "in use".to_owned(),
        };
        let (path, size) = (item.path.display(), human(item.allocated));
        writeln!(out, "Left out: {path} ({}, {size}), {why}.", items(item.items))?;
    }
    Ok(())
}

fn print_kept(out: &mut impl Write, report: &Report) -> io::Result<()> {
    for item in &report.kept {
        writeln!(out, "Not moved: {}: {}.", item.path.display(), item.reason.trim_end_matches('.'))?;
    }
    Ok(())
}

fn print_free_space(out: &mut impl Write, report: &Report) -> io::Result<()> {
    writeln!(out, "Free space: {} before, {} now.", human(report.free_before), human(report.free_after))
}

fn ask(question: &str) -> io::Result<bool> {
    print!("{question} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn items(count: usize) -> String {
    if count == 1 { "1 item".to_owned() } else { format!("{count} items") }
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
