//! npm's own setting for where its cache is: `cache` in `~/.npmrc`.
//! See https://docs.npmjs.com/cli/using-npm/config#cache

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{MoveError, Result};
use crate::change;
use crate::rules::Rules;

pub(super) const CACHE: &str = ".npm";

fn file(home: &Path) -> PathBuf {
    home.join(".npmrc")
}

fn read(home: &Path) -> Result<String> {
    match fs::read(file(home)) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|_| MoveError::Refused("Your .npmrc file has letters that can't be read.".into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(MoveError::io(&file(home), error)),
    }
}

/// The value of a line that sets the cache.
fn value(line: &str) -> Option<&str> {
    let (key, value) = line.split_once('=')?;
    (key.trim() == "cache").then(|| value.trim())
}

fn unquote(value: &str) -> String {
    if value.starts_with('"') {
        serde_json::from_str(value).unwrap_or_else(|_| value.to_owned())
    } else {
        value.to_owned()
    }
}

/// The place that is set now. `None` means the default, `~/.npm`.
pub(super) fn get(home: &Path) -> Result<Option<PathBuf>> {
    let text = read(home)?;
    // npm uses the last one.
    let value = text.lines().rev().find_map(value).map(unquote);
    Ok(value.map(|value| match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(value),
    }))
}

/// Sets the place, or goes back to the default. Leaves every other line alone.
pub(super) fn set(rules: &Rules, home: &Path, place: Option<&Path>) -> Result<()> {
    let old = read(home)?;
    let mut new: String = old.split_inclusive('\n').filter(|line| value(line).is_none()).collect();
    if let Some(place) = place {
        let place = place.to_string_lossy();
        if place.contains(['\n', '\r']) || place.contains("${") {
            return Err(MoveError::Refused("npm can't use a drive with this name.".into()));
        }
        if !new.is_empty() && !new.ends_with('\n') {
            new.push('\n');
        }
        let special = place.contains(['=', ';', '#', '"', '\'', '\\', '[']);
        let place = if special { serde_json::Value::from(&*place).to_string() } else { place.into_owned() };
        new.push_str(&format!("cache={place}\n"));
    }
    if new == old {
        return Ok(());
    }
    change::replace_file(rules, &file(home), new.as_bytes())
        .map_err(|error| MoveError::io(&file(home), error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_its_own_line() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let rules = Rules::new(&home);
        assert_eq!(get(&home).unwrap(), None);
        for name in ["/Volumes/My SSD/x", "/Volumes/a=b;c#d/x", "/Volumes/say \"hi\"/x"] {
            let place = Path::new(name);
            fs::write(file(&home), "; mine\ncache = ~/old\nfund=false").unwrap();
            assert_eq!(get(&home).unwrap(), Some(home.join("old")));
            set(&rules, &home, Some(place)).unwrap();
            assert_eq!(get(&home).unwrap().as_deref(), Some(place));
            assert!(fs::read_to_string(file(&home)).unwrap().starts_with("; mine\nfund=false\ncache="));
            set(&rules, &home, None).unwrap();
            assert_eq!(fs::read_to_string(file(&home)).unwrap(), "; mine\nfund=false\n");
        }
    }

    #[test]
    fn follows_a_linked_settings_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        fs::write(home.join("dotfiles"), "fund=false\n").unwrap();
        std::os::unix::fs::symlink("dotfiles", file(&home)).unwrap();
        set(&Rules::new(&home), &home, Some(Path::new("/x"))).unwrap();
        assert!(file(&home).symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read_to_string(home.join("dotfiles")).unwrap(), "fund=false\ncache=/x\n");
    }
}
