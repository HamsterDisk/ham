//! `ham uninstall`, and the question about data of uninstalled apps when its drive
//! is back.

use std::env;
use std::error::Error;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::clean::put_back;
use hamsterdisk_core::moves::{Moves, Waiting};
use hamsterdisk_core::size::human;
use hamsterdisk_core::uninstall::{FoundBy, Item, Plan, Report, Uninstaller};

use crate::moving::{Outcome, agreed};
use crate::{items, print_kept};

#[derive(Args)]
pub struct Uninstall {
    /// The app: its name, its bundle ID, or the path to it. An app in the Trash works too
    #[arg(required_unless_present_any = ["undo", "waiting"])]
    app: Option<String>,
    /// Also move what the app left behind, such as its data, settings and caches
    #[arg(short, long)]
    leftovers: bool,
    /// Show what would be moved, and stop there
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Move without asking
    #[arg(short, long)]
    yes: bool,
    /// Also move an item that is not ticked, by its path. Can be repeated
    #[arg(long, value_name = "PATH")]
    also: Vec<PathBuf>,
    /// Leave an item where it is, by its path. Can be repeated
    #[arg(long, value_name = "PATH")]
    keep: Vec<PathBuf>,
    /// Put an app and its data back: the last one, or one from `ham clean --history`
    #[arg(long, value_name = "NUMBER", num_args = 0..=1, conflicts_with_all = ["app", "leftovers", "dry_run", "yes", "also", "keep"])]
    undo: Option<Option<u64>>,
    /// Decide about data of uninstalled apps that waits for its drive
    #[arg(long, conflicts_with_all = ["app", "leftovers", "dry_run", "also", "keep", "undo"])]
    waiting: bool,
}

fn home() -> Result<PathBuf, &'static str> {
    env::home_dir().ok_or("can't find your home folder")
}

/// Returns false if something could not be moved.
pub fn uninstall(options: Uninstall) -> Outcome {
    let home = home()?;
    if options.waiting {
        return decide(&home, options.yes);
    }
    let uninstaller = Uninstaller::new(&home)?;
    if let Some(id) = options.undo {
        let report = match id {
            Some(_) => put_back(&home, id)?,
            None => uninstaller.undo_last()?,
        };
        let mut out = io::stdout().lock();
        writeln!(out, "Put {} ({}) back.", items(report.moved.len()), human(report.allocated()))?;
        print_kept(&mut out, &report)?;
        return Ok(report.kept.is_empty());
    }

    let show_progress = io::stderr().is_terminal();
    if show_progress {
        eprint!("Looking for the app and its data…");
    }
    let wish = options.app.expect("clap asks for it");
    let plan = uninstaller.find(&wish).and_then(|app| uninstaller.plan(&app.path, &CancelToken::default()));
    if show_progress {
        eprint!("\r\x1b[K");
    }
    let plan = plan?;
    // Of an app in the Trash, nothing else is left to move.
    let with_leftovers = options.leftovers || plan.app.in_trash;
    let ticks = ticks(&plan, with_leftovers, &options.also, &options.keep)?;
    let chosen: Vec<usize> = (0..ticks.len()).filter(|&number| ticks[number]).collect();
    print_plan(&mut io::stdout().lock(), &plan, with_leftovers, &ticks)?;
    if options.dry_run {
        return Ok(true);
    }
    if chosen.is_empty() {
        println!("Nothing is ticked, so there is nothing to move.");
        return Ok(true);
    }
    // Before the question, because the answer would be for nothing.
    if plan.is_running {
        return Err(
            format!("{} is running, so nothing was changed. Quit it and try again", plan.app.name).into()
        );
    }
    println!();
    if !agreed(options.yes, &format!("Move {} to the Trash?", items(chosen.len())))? {
        return Ok(true);
    }
    let report = uninstaller.uninstall(&plan, &chosen, &mut |done| {
        if show_progress {
            eprint!("\r\x1b[KMoving: {done} of {}", chosen.len());
        }
    });
    if show_progress {
        eprint!("\r\x1b[K");
    }
    print_report(&report?)
}

/// Which items go: only the app, or all ticked ones, changed by the options.
fn ticks(
    plan: &Plan,
    with_leftovers: bool,
    also: &[PathBuf],
    keep: &[PathBuf],
) -> Result<Vec<bool>, Box<dyn Error>> {
    let goes = |item: &Item| item.ticked && (with_leftovers || item.path == plan.app.path);
    let mut ticks: Vec<bool> = plan.items.iter().map(goes).collect();
    for (paths, tick) in [(also, true), (keep, false)] {
        for path in paths {
            let full = env::current_dir()?.join(path);
            // Through links in the way, but not through the item itself.
            let real = full.parent().and_then(|parent| parent.canonicalize().ok());
            let real = real.zip(full.file_name()).map(|(parent, name)| parent.join(name));
            let is_it = |item: &Item| item.path == full || Some(&item.path) == real.as_ref();
            let Some(number) = plan.items.iter().position(is_it) else {
                return Err(format!(
                    "{} is not in the list of this app, so nothing was changed",
                    path.display()
                )
                .into());
            };
            ticks[number] = tick;
        }
    }
    Ok(ticks)
}

fn print_plan(out: &mut impl Write, plan: &Plan, with_leftovers: bool, ticks: &[bool]) -> io::Result<()> {
    let app = &plan.app;
    let version = app.version.as_ref().map(|version| format!(" {version}")).unwrap_or_default();
    let id = app.id.as_deref().unwrap_or("no bundle ID");
    writeln!(out, "{}{version} ({id})", app.name)?;
    if app.in_trash {
        writeln!(out, "The app is in the Trash already. This is what it left behind.")?;
    }
    let mut last = None;
    for (item, ticked) in plan.items.iter().zip(ticks) {
        if !with_leftovers && !ticked {
            continue;
        }
        if last != Some(item.about) {
            writeln!(out, "\n{}", item.about.title)?;
            for text in [item.about.effect, item.about.advice].into_iter().filter(|text| !text.is_empty()) {
                writeln!(out, "  {text}")?;
            }
            last = Some(item.about);
        }
        let tick = if *ticked { "[x]" } else { "[ ]" };
        let slash = if item.is_folder { "/" } else { "" };
        let size = if item.is_private { "?".to_owned() } else { human(item.allocated) };
        write!(out, "{tick} {size:>8}  {}{slash}", item.path.display())?;
        match &item.drive {
            Some(drive) if drive.connected => write!(out, ", on {}", drive.name)?,
            Some(drive) => write!(out, ", on {}, which is not connected", drive.name)?,
            None => {}
        }
        match item.found_by {
            FoundBy::Name => write!(out, ", only the name fits")?,
            FoundBy::StartOfId => write!(out, ", only the start of the ID fits")?,
            FoundBy::Id | FoundBy::App => {}
        }
        writeln!(out)?;
        if let Some(note) = &item.note {
            writeln!(out, "              {note}")?;
        }
    }
    if with_leftovers && !plan.stays.is_empty() {
        writeln!(out, "\nThese stay")?;
        for stays in &plan.stays {
            writeln!(out, "  {}\n      {}", stays.path.display(), stays.reason)?;
        }
    }
    let chosen: Vec<&Item> =
        plan.items.iter().zip(ticks).filter(|(_, tick)| **tick).map(|(item, _)| item).collect();
    let here = |item: &&&Item| item.drive.is_none();
    let most: u64 = chosen.iter().filter(here).map(|item| item.allocated).sum();
    let least: u64 = chosen.iter().filter(here).map(|item| item.frees_at_least).sum();
    let (least, most) = (human(least), human(most));
    writeln!(out, "\n{} ticked.", items(chosen.len()))?;
    if least == most {
        writeln!(out, "Frees {most} on this Mac once the Trash is emptied.")?;
    } else {
        writeln!(
            out,
            "Frees up to {most} on this Mac once the Trash is emptied. Copies of these files or macOS snapshots can keep the space in use for longer."
        )?;
    }
    let left: Vec<&Item> =
        plan.items.iter().zip(ticks).filter(|(_, tick)| !**tick).map(|(item, _)| item).collect();
    if !with_leftovers && !(left.is_empty() && plan.stays.is_empty()) {
        let (count, size) = (items(left.len()), human(left.iter().map(|item| item.allocated).sum()));
        writeln!(
            out,
            "What it left behind stays: {count}, {size}. To see and remove that too, add --leftovers."
        )?;
    } else if ticks.contains(&false) {
        writeln!(out, "To move an item without a tick too, add --also and its path.")?;
    }
    if chosen.iter().any(|item| item.drive.as_ref().is_some_and(|drive| !drive.connected)) {
        writeln!(
            out,
            "Data on a drive that is not connected waits. You are asked again when the drive is back."
        )?;
    }
    Ok(())
}

fn print_report(report: &Report) -> Outcome {
    let mut out = io::stdout().lock();
    let clean = &report.clean;
    writeln!(out, "\nMoved {} ({}) to the Trash.", items(clean.moved.len()), human(clean.allocated()))?;
    print_kept(&mut out, clean)?;
    for waiting in &report.waiting {
        let record = &waiting.record;
        writeln!(
            out,
            "Waits: {} ({}) is on {}. When the drive is back, ham asks you about it.",
            record.original_path.display(),
            human(record.size_bytes),
            record.volume_name
        )?;
    }
    if !clean.moved.is_empty() || !report.waiting.is_empty() {
        writeln!(out, "Items in the Trash still use space. Empty the Trash in Finder to free it.")?;
        writeln!(out, "To put them back before that, run: ham uninstall --undo {}", clean.id)?;
    }
    Ok(clean.kept.is_empty())
}

/// What the user wants to happen to data that waited for its drive.
enum Answer {
    Trash,
    Later,
    Keep,
}

fn ask_about(waiting: &Waiting) -> io::Result<Answer> {
    let record = &waiting.record;
    println!("You uninstalled {}. Data of it is still on {}:", waiting.app, record.volume_name);
    let place = waiting.found_at.as_ref().unwrap_or(&record.link_target);
    println!("  {} ({})", place.display(), human(record.size_bytes));
    print!("Move it to the Trash? [y]es, [n]ot now, [k]eep it on the drive for good: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Answer::Trash,
        "k" | "keep" => Answer::Keep,
        _ => Answer::Later,
    })
}

fn apply(home: &Path, waiting: &Waiting, answer: &Answer) -> Result<(), Box<dyn Error>> {
    let id = &waiting.record.move_id;
    match answer {
        Answer::Later => println!("It stays for now. To decide later, run: ham uninstall --waiting"),
        Answer::Keep => {
            Moves::new(home)?.leave_on_drive(id)?;
            println!("It stays on the drive, and ham does not ask again.");
        }
        Answer::Trash => {
            let report = Uninstaller::new(home)?.finish(id)?;
            println!("Moved it to the Trash. To put it back, run: ham uninstall --undo {}", report.id);
        }
    }
    Ok(())
}

fn decide(home: &Path, yes: bool) -> Outcome {
    let waiting = Moves::new(home)?.waiting()?;
    if waiting.is_empty() {
        println!("No data of an uninstalled app is waiting.");
    }
    if !yes && waiting.iter().any(|waiting| waiting.found_at.is_some()) && !io::stdin().is_terminal() {
        return Err("nothing was changed. Add --yes to move the data to the Trash without being asked".into());
    }
    let mut all_well = true;
    for waiting in &waiting {
        if waiting.found_at.is_none() {
            let record = &waiting.record;
            println!(
                "Data of {} ({}) waits for {}, which is not connected.",
                waiting.app,
                human(record.size_bytes),
                record.volume_name
            );
            continue;
        }
        let answer = if yes { Answer::Trash } else { ask_about(waiting)? };
        if let Err(error) = apply(home, waiting, &answer) {
            all_well = false;
            println!("Not moved: {error}.");
        }
    }
    Ok(all_well)
}

/// Asks about waiting data whose drive is back, before another command runs. No
/// problem here may stop that command.
pub fn remind(may_ask: bool) {
    let Ok(home) = home() else { return };
    let Ok(waiting) = Moves::new(&home).and_then(|moves| moves.waiting()) else { return };
    for waiting in waiting.iter().filter(|waiting| waiting.found_at.is_some()) {
        if !may_ask {
            let drive = &waiting.record.volume_name;
            eprintln!(
                "ham: {drive} is back with data of {}, which you uninstalled. To decide about it, run: ham uninstall --waiting",
                waiting.app
            );
            continue;
        }
        let result = ask_about(waiting).map_err(Into::into).and_then(|answer| apply(&home, waiting, &answer));
        if let Err(error) = result {
            println!("It was not moved: {error}.");
        }
        println!();
    }
}
