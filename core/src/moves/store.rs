//! The records of all moves, in a small database in the user's Library.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use super::{MoveError, Record, Result};

/// Where HamsterDisk keeps its own records.
pub(crate) const FOLDER: &str = "Library/Application Support/HamsterDisk";

pub(super) struct Store(Connection);

impl From<rusqlite::Error> for MoveError {
    fn from(error: rusqlite::Error) -> Self {
        MoveError::Record(error.to_string())
    }
}

impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        let folder = home.join(FOLDER);
        fs::create_dir_all(&folder).map_err(|error| MoveError::io(&folder, error))?;
        let database = Connection::open(folder.join("moves.db"))?;
        database.busy_timeout(std::time::Duration::from_secs(5))?;
        // A record must be on the disk before the step it announces is taken.
        database.pragma_update(None, "synchronous", "FULL")?;
        database.pragma_update(None, "fullfsync", true)?;
        database.execute(
            "CREATE TABLE IF NOT EXISTS moves (
                move_id TEXT PRIMARY KEY,
                original_path TEXT NOT NULL UNIQUE,
                record TEXT NOT NULL
            ) STRICT",
            [],
        )?;
        Ok(Store(database))
    }

    pub fn all(&self) -> Result<Vec<Record>> {
        let mut query = self.0.prepare("SELECT record FROM moves ORDER BY original_path")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|text| read(&text?)).collect()
    }

    pub fn get(&self, id: &str) -> Result<Record> {
        let query = "SELECT record FROM moves WHERE move_id = ?1";
        let text: Option<String> = self.0.query_row(query, [id], |row| row.get(0)).optional()?;
        read(
            &text.ok_or_else(|| {
                MoveError::Refused("This folder is not on the list of moved folders.".into())
            })?,
        )
    }

    pub fn save(&self, record: &Record) -> Result<()> {
        let text = serde_json::to_string(record).map_err(|error| MoveError::Record(error.to_string()))?;
        self.0.execute(
            "INSERT INTO moves (move_id, original_path, record) VALUES (?1, ?2, ?3)
             ON CONFLICT (move_id) DO UPDATE SET record = excluded.record",
            params![record.move_id, record.original_path.to_string_lossy(), text],
        )?;
        Ok(())
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        self.0.execute("DELETE FROM moves WHERE move_id = ?1", [id])?;
        Ok(())
    }
}

fn read(text: &str) -> Result<Record> {
    serde_json::from_str(text).map_err(|error| MoveError::Record(error.to_string()))
}

/// Held while something changes. Lets go by itself when the program ends, also
/// when it crashes.
pub(super) struct Lock(File);

impl Lock {
    pub fn take(home: &Path) -> Result<Self> {
        let folder = home.join(FOLDER);
        fs::create_dir_all(&folder).map_err(|error| MoveError::io(&folder, error))?;
        let path = folder.join("moves.lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| MoveError::io(&path, error))?;
        // SAFETY: an open file, and plain integer arguments.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock(file));
        }
        match io::Error::last_os_error() {
            error if error.kind() == io::ErrorKind::WouldBlock => Err(MoveError::Busy),
            error => Err(MoveError::io(&path, error)),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough: a program that another thread starts at
        // this moment has a copy of it until it runs, and would keep the lock.
        // SAFETY: an open file, and plain integer arguments.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that starts at the same moment, such as lsof, holds a copy of
    /// every open file until it runs. A clone of the file is such a copy.
    #[test]
    fn lets_go_even_if_a_starting_program_still_has_the_file() {
        let home = tempfile::tempdir().unwrap();
        let lock = Lock::take(home.path()).unwrap();
        let copy = lock.0.try_clone().unwrap();
        assert!(matches!(Lock::take(home.path()), Err(MoveError::Busy)));
        drop(lock);
        assert!(Lock::take(home.path()).is_ok());
        drop(copy);
    }
}
