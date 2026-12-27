//! Moving folders to a drive and back: `wormhole`, `fetch`, `status` and `repair`.

use std::env;
use std::error::Error;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use hamsterdisk_core::CancelToken;
use hamsterdisk_core::moves::{
    Kind, Method, MoveError, MovePlan, Moves, Progress, Record, Side, Stage, State, Status, Step,
};
use hamsterdisk_core::size::human;

use crate::ask;

pub type Outcome = Result<bool, Box<dyn Error>>;

#[derive(Args)]
pub struct Wormhole {
    /// The folder to move
    folder: PathBuf,
    /// The drive to move it to, such as /Volumes/MySSD [default: the only one connected]
    #[arg(long, value_name = "DRIVE")]
    to: Option<PathBuf>,
    /// Show what would happen, and stop there
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Don't ask
    #[arg(short, long)]
    yes: bool,
    /// The moved folder works: delete the original for good
    #[arg(long, conflicts_with_all = ["to", "dry_run"])]
    confirm: bool,
    /// Go on with a move that was interrupted
    #[arg(long = "continue", conflicts_with_all = ["to", "dry_run", "confirm"])]
    resume: bool,
    /// Give up a move that was interrupted, and keep the folder here
    #[arg(long, conflicts_with_all = ["to", "dry_run", "confirm", "resume"])]
    cancel: bool,
}

#[derive(Args)]
pub struct Fetch {
    /// The moved folder, by its old place
    folder: PathBuf,
    /// Don't ask
    #[arg(short, long)]
    yes: bool,
    /// The folder works here again: delete the copy on the drive for good
    #[arg(long)]
    confirm: bool,
    /// Give up a move back that was interrupted, and keep the folder on the drive
    #[arg(long, conflicts_with = "confirm")]
    cancel: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Keep {
    /// The one on the drive. The local one goes to the Trash.
    Ssd,
    /// The local one. The one on the drive stays there, and is no longer linked.
    Local,
}

#[derive(Args)]
pub struct Repair {
    /// A moved folder, by its old place, for the options below
    folder: Option<PathBuf>,
    /// Where the folder is now, if it was not found
    #[arg(long, value_name = "PATH", requires = "folder")]
    locate: Option<PathBuf>,
    /// Use the located folder, although it looks different
    #[arg(long, requires = "locate")]
    force: bool,
    /// Decide between a local folder and the one on the drive
    #[arg(long, requires = "folder", conflicts_with = "locate")]
    keep: Option<Keep>,
    /// Put an empty folder at the old place, while the drive is away
    #[arg(long, requires = "folder", conflicts_with_all = ["locate", "keep"])]
    start_empty: bool,
    /// Don't ask
    #[arg(short, long)]
    yes: bool,
}

fn moves() -> Result<Moves, Box<dyn Error>> {
    Ok(Moves::new(&env::home_dir().ok_or("can't find your home folder")?)?)
}

/// Finds a moved folder by its old place, without following the link there.
fn find(moves: &Moves, folder: &Path) -> Result<Record, Box<dyn Error>> {
    let full = env::current_dir()?.join(folder);
    let name = full.file_name().ok_or("name the folder itself")?;
    let place = full.parent().and_then(|parent| parent.canonicalize().ok()).map(|parent| parent.join(name));
    let real = full.canonicalize().ok();
    moves
        .records()?
        .into_iter()
        .find(|record| {
            Some(&record.original_path) == place.as_ref() || Some(&record.link_target) == real.as_ref()
        })
        .ok_or_else(|| format!("{} was not moved by HamsterDisk", folder.display()).into())
}

/// False if the user says no. Fails if nobody can answer.
pub fn agreed(yes: bool, question: &str) -> Result<bool, Box<dyn Error>> {
    if yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() {
        return Err("nothing was changed. Add --yes to go on without being asked".into());
    }
    let agreed = ask(question)?;
    if !agreed {
        println!("Nothing was changed.");
    }
    Ok(agreed)
}

/// Shows the progress on one line, if somebody is watching.
fn show() -> impl FnMut(Progress) {
    let is_watched = io::stderr().is_terminal();
    move |progress| {
        if !is_watched {
            return;
        }
        let of = |what: &str| {
            let percent = (progress.done * 100).checked_div(progress.total).unwrap_or(0);
            format!("{what}: {} of {} ({percent}%)", human(progress.done), human(progress.total))
        };
        let text = match progress.stage {
            Stage::Preparing => "Looking at the folder…".into(),
            Stage::Copying => of("Copying"),
            Stage::Verifying => of("Checking every file"),
            Stage::Finished => String::new(),
            _ => "Switching over…".into(),
        };
        eprint!("\r\x1b[K{text}");
    }
}

fn end_line() {
    if io::stderr().is_terminal() {
        eprint!("\r\x1b[K");
    }
}

pub fn wormhole(options: Wormhole) -> Outcome {
    let moves = moves()?;
    if options.confirm {
        return confirm(&moves, &find(&moves, &options.folder)?, options.yes);
    }
    if options.cancel {
        let record = find(&moves, &options.folder)?;
        if record.step != Step::Copying {
            return Err("this folder has no interrupted move. To move it back, use ham fetch".into());
        }
        moves.discard(&record.move_id)?;
        println!("Cancelled. The folder is where it was. An unfinished copy is in the Trash of its drive.");
        return Ok(true);
    }
    let moved = if options.resume {
        let record = find(&moves, &options.folder)?;
        moves.resume(&record.move_id, &CancelToken::default(), &mut show())
    } else {
        let drive = choose_drive(&moves, options.to)?;
        eprintln!("Looking at the folder and the drive…");
        let plan = moves.plan(&options.folder, &drive, &CancelToken::default())?;
        print_plan(&plan);
        if options.dry_run || !agreed(options.yes, "\nMove this folder?")? {
            return Ok(true);
        }
        moves.stash(&plan, &CancelToken::default(), &mut show())
    };
    end_line();
    let record = moved.map_err(|error| explain(&moves, &options.folder, error))?;
    println!("Moved to {}, and every file was checked.", record.volume_name);
    print_note(&record);
    println!("Now open the program that uses it, and see if all is well. The original is still here:");
    println!("  {}", record.beside_original());
    let folder = quoted(&record.original_path);
    println!("If it works, free the space:   ham wormhole --confirm {folder}");
    println!("If not, undo the move:         ham fetch {folder}");
    Ok(true)
}

trait BesideOriginal {
    fn beside_original(&self) -> String;
}

impl BesideOriginal for Record {
    fn beside_original(&self) -> String {
        self.backup.as_ref().map(|backup| backup.path.display().to_string()).unwrap_or_default()
    }
}

/// A path that can be pasted into a shell.
fn quoted(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = text.chars().all(|letter| letter.is_alphanumeric() || "/._-+".contains(letter));
    if plain { text } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

fn explain(moves: &Moves, folder: &Path, error: MoveError) -> Box<dyn Error> {
    let unfinished = find(moves, folder).is_ok_and(|record| record.step.is_unfinished());
    if unfinished {
        let folder = quoted(folder);
        format!(
            "{error}\nYour folder is still in use from where it was, and nothing in it was changed.\n\
             To go on later:  ham wormhole --continue {folder}\nTo give up:      ham wormhole --cancel {folder}"
        )
        .into()
    } else {
        error.into()
    }
}

fn choose_drive(moves: &Moves, wish: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(drive) = wish {
        return Ok(drive);
    }
    let mut drives = moves.drives()?;
    match drives.len() {
        0 => Err("no suitable drive is connected. It must be an external drive with APFS".into()),
        1 => Ok(drives.remove(0).mount_point),
        _ => {
            let list: Vec<_> = drives
                .iter()
                .map(|drive| format!("  --to {}  ({} free)", quoted(&drive.mount_point), human(drive.free)))
                .collect();
            Err(format!("several drives are connected. Add one of these:\n{}", list.join("\n")).into())
        }
    }
}

fn print_plan(plan: &MovePlan) {
    println!("From   {}", plan.folder.display());
    println!("To     {} ({} free)", plan.drive.display(), human(plan.drive_free));
    println!("Size   {} in {} files", human(plan.size_bytes), plan.files);
    match plan.method {
        Method::Symlink => {
            println!("A link at the old place leads to the drive, so programs still find the folder.")
        }
        Method::ToolSetting => println!("npm's own setting for its cache will point to the drive."),
    }
    println!("The space is freed only after you confirm that the moved folder works.");
    println!(
        "Without the drive, this folder can't be used. Moving is in beta, so keep a backup of anything important."
    );
    println!("Time Machine may not back up what is on {}.", plan.drive_name);
    if plan.is_slow {
        let speed = plan.speed.map(human).unwrap_or_default();
        println!(
            "Note: this drive is slow ({speed} per second). Programs that use the folder will be slower."
        );
    }
    if plan.kind == Kind::Project {
        println!(
            "Note: a project that uses folders next to it, such as ../shared, will not find them from the drive."
        );
    }
    if !plan.outside_links.is_empty() {
        println!("Note: these links lead out of the folder and will no longer work:");
        for link in plan.outside_links.iter().take(10) {
            println!("  {}", link.display());
        }
        if plan.outside_links.len() > 10 {
            println!("  and {} more", plan.outside_links.len() - 10);
        }
    }
}

fn print_note(record: &Record) {
    if let Some(note) = &record.note {
        println!("Note: {note}");
    }
}

fn confirm(moves: &Moves, record: &Record, yes: bool) -> Outcome {
    let what = match record.step {
        Step::Moved => record.beside_original(),
        Step::MovedBack => format!("the copy on {}", record.volume_name),
        _ => return Err("there is nothing to confirm for this folder now".into()),
    };
    print_note(record);
    println!("This deletes {what} for good. It does not go to the Trash.");
    println!("The folder you use stays: {}", record.original_path.display());
    if !agreed(yes, "Delete it?")? {
        return Ok(true);
    }
    let freed = moves.confirm(&record.move_id)?;
    println!("Deleted. That was {}. Snapshots can keep some of the space in use for a day.", human(freed));
    Ok(true)
}

pub fn fetch(options: Fetch) -> Outcome {
    let moves = moves()?;
    let record = find(&moves, &options.folder)?;
    let folder = quoted(&record.original_path);
    if options.confirm {
        if record.step != Step::MovedBack {
            return Err("this folder was not moved back".into());
        }
        return confirm(&moves, &record, options.yes);
    }
    if options.cancel {
        if record.step != Step::CopyingBack {
            return Err("this folder has no interrupted move back".into());
        }
        moves.discard(&record.move_id)?;
        println!(
            "Cancelled. The folder is still on {}. An unfinished copy is in the Trash.",
            record.volume_name
        );
        return Ok(true);
    }
    println!("From   {}", record.link_target.display());
    println!("To     {}", record.original_path.display());
    println!("Size   about {}", human(record.size_bytes));
    if !agreed(options.yes, "\nMove this folder back?")? {
        return Ok(true);
    }
    let result = moves.fetch(&record.move_id, &CancelToken::default(), &mut show());
    end_line();
    let back = result?;
    println!("The folder is back in its old place, and nothing uses the drive any more.");
    println!("The copy on {} is still there. If all is well, delete it:", back.volume_name);
    println!("  ham fetch --confirm {folder}");
    Ok(true)
}

pub fn status(json: bool) -> Outcome {
    print_status(moves()?.status()?, json)
}

pub fn repair(options: Repair) -> Outcome {
    let moves = moves()?;
    let Some(folder) = &options.folder else {
        return print_status(moves.repair()?, false);
    };
    let id = find(&moves, folder)?.move_id;
    if let Some(place) = &options.locate {
        match moves.locate(&id, place, options.force) {
            Err(error @ MoveError::Doubtful { percent }) => {
                let advice = if percent < 40 {
                    "This is probably the wrong folder, so nothing was changed."
                } else {
                    "It may have changed a lot since, so nothing was changed."
                };
                return Err(format!("{error} {advice} To use it anyway, add --force").into());
            }
            other => print_status(vec![other?], false)?,
        };
        // Others may have come with the same drive.
        moves.repair()?;
        return Ok(true);
    }
    if let Some(keep) = options.keep {
        let (side, text) = match keep {
            Keep::Ssd => (Side::Ssd, "The local folder goes to the Trash."),
            Keep::Local => {
                (Side::Local, "The folder on the drive stays there, but nothing leads to it any more.")
            }
        };
        println!("{text}");
        if !agreed(options.yes, "Go on?")? {
            return Ok(true);
        }
        moves.keep(&id, side)?;
        println!("Done.");
        return Ok(true);
    }
    if options.start_empty {
        println!("Programs will find an empty folder. The moved one is only on its drive.");
        if !agreed(options.yes, "Go on?")? {
            return Ok(true);
        }
        moves.start_local(&id, true)?;
        println!("Done. When the drive comes back, run: ham repair");
        return Ok(true);
    }
    print_status(moves.repair()?.into_iter().filter(|status| status.record.move_id == id).collect(), false)
}

/// Returns false if something needs the user.
fn print_status(list: Vec<Status>, json: bool) -> Outcome {
    let mut out = io::stdout().lock();
    let all_well = list.iter().all(|status| {
        status.problem.is_none()
            && (!status.record.step.is_on_drive() || status.record.state == State::Healthy)
            && !status.record.step.is_unfinished()
    });
    if json {
        // The bookmark means nothing outside of macOS.
        let list: Vec<_> = list
            .into_iter()
            .map(|mut status| {
                status.record.bookmark = None;
                status
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&list)?)?;
        return Ok(all_well);
    }
    if list.is_empty() {
        writeln!(out, "No folders are moved. To move one: ham wormhole <folder>")?;
    }
    for status in &list {
        let record = &status.record;
        writeln!(out, "{}", record.original_path.display())?;
        writeln!(out, "    {} on {}. {}", human(record.size_bytes), record.volume_name, describe(status))?;
        for line in [&status.done, &status.problem, &record.note].into_iter().flatten() {
            writeln!(out, "    {line}")?;
        }
        for found in &status.candidates {
            let match_text =
                found.percent.map(|percent| format!(", {percent}% the same")).unwrap_or_default();
            writeln!(
                out,
                "    Found: {} (last changed {}{match_text})",
                found.path.display(),
                ago(found.last_change)
            )?;
        }
        if !status.candidates.is_empty() {
            writeln!(out, "    Choose one: ham repair {} --locate <path>", quoted(&record.original_path))?;
        }
    }
    Ok(all_well)
}

fn describe(status: &Status) -> String {
    let record = &status.record;
    let folder = quoted(&record.original_path);
    let state = match record.step {
        Step::Copying | Step::Switching => {
            return format!(
                "The move was interrupted. The folder is still here. Go on: ham wormhole --continue {folder} Give up: ham wormhole --cancel {folder}"
            );
        }
        Step::MovedBack | Step::SwitchingBack | Step::DeletingCopy => {
            return format!(
                "Moved back. The copy on the drive is still there. Delete it: ham fetch --confirm {folder}"
            );
        }
        _ => match record.state {
            State::Healthy | State::Moving => "Connected.".to_owned(),
            State::DriveMissing => match record.kind {
                Kind::Cache => format!(
                    "The drive is not connected. To work without it: ham repair {folder} --start-empty"
                ),
                _ => "The drive is not connected.".to_owned(),
            },
            State::TemporaryLocal => {
                "The drive is not connected. An empty local folder stands in for it.".to_owned()
            }
            State::NeedsRelink => match &status.used_by {
                Some(program) => format!("The link needs a repair, but {program} is using the folder."),
                None if status.candidates.is_empty() => "The link needs a repair: ham repair".to_owned(),
                None => "Several folders may be the moved one.".to_owned(),
            },
            State::Conflict => format!(
                "There is another item at the old place now{}. Nothing was changed. Compare both, then: ham repair {folder} --keep ssd (or local)",
                status
                    .found_at
                    .as_ref()
                    .map(|path| format!(", and the moved folder is at {}", path.display()))
                    .unwrap_or_default()
            ),
            State::Lost => format!(
                "The moved folder was not found. If you know where it is: ham repair {folder} --locate <path>"
            ),
        },
    };
    match record.step {
        Step::Moved => {
            format!("{state} The original is still here too. Free its space: ham wormhole --confirm {folder}")
        }
        Step::CopyingBack => format!(
            "{state} The move back was interrupted. Go on: ham fetch {folder} Give up: ham fetch --cancel {folder}"
        ),
        _ => state,
    }
}

fn ago(time: i64) -> String {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    match (now as i64 - time).max(0) / 86_400 {
        0 => "today".into(),
        1 => "yesterday".into(),
        days => format!("{days} days ago"),
    }
}
