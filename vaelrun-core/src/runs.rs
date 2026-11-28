//! Task run history stored in SQLite.
//!
//! A row is unfinished until [`RunStore::finish`]. Retention counts finished rows only,
//! per task name and folder. The log is the raw bytes the child wrote, including escape
//! sequences.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Error;
use crate::task::home_dir;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY,
    task TEXT NOT NULL,
    folder TEXT NOT NULL,
    started INTEGER NOT NULL,
    finished INTEGER,
    exit_code INTEGER,
    log BLOB NOT NULL
);
";

/// One stored run, including the raw log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    /// Row id assigned when the run starts.
    pub id: i64,
    /// Task name. Retention is per name and folder, not per id.
    pub task: String,
    /// Folder text recorded with the run. Compared exactly.
    pub folder: String,
    /// Unix time in milliseconds when the run started.
    pub started: i64,
    /// Unix time in milliseconds when the run finished. Absent while it is running.
    pub finished: Option<i64>,
    /// Exit code. Null until the child is waited, then the wait status.
    pub exit_code: Option<i32>,
    /// Stdout and stderr bytes, unchanged.
    pub log: Vec<u8>,
}

/// A run without its log, for a list of running and recent runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    /// Row id assigned when the run starts.
    pub id: i64,
    /// Task name.
    pub task: String,
    /// Folder text recorded with the run.
    pub folder: String,
    /// Unix time in milliseconds when the run started.
    pub started: i64,
    /// Absent while the run is still going.
    pub finished: Option<i64>,
    /// Null until the child is waited.
    pub exit_code: Option<i32>,
}

/// SQLite history of task runs.
///
/// Tests pass [`RunStore::at`]. Production uses [`RunStore::open`], which is
/// `~/.local/share/vaelrun/runs.db` when a home directory is known.
pub struct RunStore {
    conn: Connection,
    retain: usize,
}

impl RunStore {
    /// Opens `path`, creating the parent directory and the table when they are missing.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory or database cannot be created. The message does
    /// not include the path.
    pub fn at(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|_| Error::new(1, "cannot create the run database directory"))?;
        }
        let conn =
            Connection::open(path).map_err(|_| Error::new(1, "cannot open the run database"))?;
        Self::from_connection(conn)
    }

    /// An in-memory database. Used when a window has no history file.
    ///
    /// # Errors
    ///
    /// Returns an error when the in-memory database cannot be created.
    pub fn memory() -> Result<Self, Error> {
        let conn = Connection::open_in_memory()
            .map_err(|_| Error::new(1, "cannot open the run database"))?;
        Self::from_connection(conn)
    }

    /// The store at [`runs_db_path`].
    ///
    /// # Errors
    ///
    /// Returns an error when home is unset, or the database cannot be opened.
    pub fn open() -> Result<Self, Error> {
        let path = runs_db_path().ok_or_else(|| Error::new(1, "home directory is not set"))?;
        Self::at(path)
    }

    /// How many finished runs to keep for each task name and folder. Starts at 10.
    #[must_use]
    pub fn retain(&self) -> usize {
        self.retain
    }

    /// Inserts an unfinished run with an empty log and a null exit code.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be written.
    pub fn begin(&self, task: &str, folder: &str) -> Result<i64, Error> {
        self.conn
            .execute(
                "INSERT INTO runs (task, folder, started, finished, exit_code, log)
                 VALUES (?1, ?2, ?3, NULL, NULL, ?4)",
                params![task, folder, now_millis(), Vec::<u8>::new()],
            )
            .map_err(|_| Error::new(1, "cannot write the run history"))?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Appends raw bytes to the run's log. Does not decode them.
    ///
    /// # Errors
    ///
    /// Returns an error when the run is missing, or the row cannot be written.
    pub fn append(&self, id: i64, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        // `||` converts a blob to text. Read and write the bytes so an escape stays an escape.
        let mut log = self
            .conn
            .query_row("SELECT log FROM runs WHERE id = ?1", [id], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .map_err(|_| Error::new(1, "cannot read the run history"))?;
        log.extend_from_slice(bytes);
        let updated = self
            .conn
            .execute("UPDATE runs SET log = ?1 WHERE id = ?2", params![log, id])
            .map_err(|_| Error::new(1, "cannot write the run history"))?;
        if updated == 0 {
            return Err(Error::new(1, "run is missing"));
        }
        Ok(())
    }

    /// Records the wait status and prunes older finished rows for that task and folder.
    ///
    /// `exit_code` is null only when the caller has no wait status. Unfinished rows are
    /// not deleted to make room. A retain of 0 drops every finished row for the pair.
    ///
    /// # Errors
    ///
    /// Returns an error when the run is missing, already finished, or the prune fails.
    pub fn finish(&self, id: i64, exit_code: Option<i32>) -> Result<(), Error> {
        let updated = self
            .conn
            .execute(
                "UPDATE runs SET finished = ?1, exit_code = ?2 WHERE id = ?3 AND finished IS NULL",
                params![now_millis(), exit_code, id],
            )
            .map_err(|_| Error::new(1, "cannot write the run history"))?;
        if updated == 0 {
            return Err(Error::new(1, "run is missing or already finished"));
        }
        let (task, folder) = self
            .conn
            .query_row("SELECT task, folder FROM runs WHERE id = ?1", [id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| Error::new(1, "cannot read the run history"))?;
        self.prune(&task, &folder)
    }

    /// Changes the retain limit and prunes every task and folder immediately.
    ///
    /// # Errors
    ///
    /// Returns an error when the prune cannot be written.
    pub fn set_retain(&mut self, n: usize) -> Result<(), Error> {
        self.retain = n;
        let pairs = {
            let mut stmt = self
                .conn
                .prepare("SELECT DISTINCT task, folder FROM runs WHERE finished IS NOT NULL")
                .map_err(|_| Error::new(1, "cannot read the run history"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|_| Error::new(1, "cannot read the run history"))?;
            rows.collect::<Result<Vec<(String, String)>, _>>()
                .map_err(|_| Error::new(1, "cannot read the run history"))?
        };
        for (task, folder) in pairs {
            self.prune(&task, &folder)?;
        }
        Ok(())
    }

    /// The run, including its log, or nothing when the id is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    pub fn get(&self, id: i64) -> Result<Option<RunRecord>, Error> {
        self.conn
            .query_row(
                "SELECT id, task, folder, started, finished, exit_code, log
                 FROM runs WHERE id = ?1",
                [id],
                read_record,
            )
            .optional()
            .map_err(|_| Error::new(1, "cannot read the run history"))
    }

    /// Running rows, plus finished rows still inside the retain limit.
    ///
    /// Newest start time first. Logs are not loaded.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn list(&self) -> Result<Vec<RunSummary>, Error> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, task, folder, started, finished, exit_code
                 FROM runs ORDER BY started DESC, id DESC",
            )
            .map_err(|_| Error::new(1, "cannot read the run history"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(RunSummary {
                    id: row.get(0)?,
                    task: row.get::<_, String>(1)?,
                    folder: row.get::<_, String>(2)?,
                    started: row.get(3)?,
                    finished: row.get(4)?,
                    exit_code: row.get(5)?,
                })
            })
            .map_err(|_| Error::new(1, "cannot read the run history"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::new(1, "cannot read the run history"))
    }

    fn from_connection(conn: Connection) -> Result<Self, Error> {
        conn.execute_batch(SCHEMA)
            .map_err(|_| Error::new(1, "cannot prepare the run database"))?;
        Ok(Self { conn, retain: 10 })
    }

    fn prune(&self, task: &str, folder: &str) -> Result<(), Error> {
        self.conn
            .execute(
                "DELETE FROM runs
                 WHERE task = ?1 AND folder = ?2 AND finished IS NOT NULL
                   AND id NOT IN (
                       SELECT id FROM runs
                       WHERE task = ?1 AND folder = ?2 AND finished IS NOT NULL
                       ORDER BY finished DESC, id DESC
                       LIMIT ?3
                   )",
                params![task, folder, i64::try_from(self.retain).unwrap_or(i64::MAX)],
            )
            .map_err(|_| Error::new(1, "cannot prune run history"))?;
        Ok(())
    }
}

/// `~/.local/share/vaelrun/runs.db` when a home directory is known.
#[must_use]
pub fn runs_db_path() -> Option<PathBuf> {
    home_dir().map(|home| {
        home.join(".local")
            .join("share")
            .join("vaelrun")
            .join("runs.db")
    })
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn read_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        id: row.get(0)?,
        task: row.get::<_, String>(1)?,
        folder: row.get::<_, String>(2)?,
        started: row.get(3)?,
        finished: row.get(4)?,
        exit_code: row.get(5)?,
        log: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, RunStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::at(dir.path().join("runs.db")).unwrap();
        (dir, store)
    }

    fn finish_task(store: &RunStore, task: &str, folder: &str, log: &[u8], code: i32) -> i64 {
        let id = store.begin(task, folder).unwrap();
        store.append(id, log).unwrap();
        store.finish(id, Some(code)).unwrap();
        id
    }

    fn finished(store: &RunStore, task: &str, folder: &str) -> Vec<RunSummary> {
        store
            .list()
            .unwrap()
            .into_iter()
            .filter(|run| run.task == task && run.folder == folder && run.finished.is_some())
            .collect()
    }

    #[test]
    fn finished_task_run_stores_exit_code_and_exact_log() {
        let (_dir, store) = store();
        let log = b"\x1b[32mhi\x1b[0m";
        let id = store.begin("build", "/proj").unwrap();
        let pending = store.get(id).unwrap().unwrap();
        assert_eq!(pending.exit_code, None);
        assert!(pending.finished.is_none());
        store.append(id, log).unwrap();
        store.finish(id, Some(0)).unwrap();

        let got = store.get(id).unwrap().unwrap();
        assert_eq!(got.exit_code, Some(0));
        assert_eq!(got.log, log);
        assert_eq!(got.task, "build");
        assert_eq!(got.folder, "/proj");
        assert!(got.finished.is_some());
    }

    #[test]
    fn eleventh_finished_task_run_drops_the_oldest() {
        let (_dir, store) = store();
        let pending = store.begin("build", "/proj").unwrap();
        store.append(pending, b"still-running").unwrap();
        let mut ids = Vec::new();
        for index in 0..11 {
            ids.push(finish_task(&store, "build", "/proj", &[index], 0));
        }
        let kept = finished(&store, "build", "/proj");
        assert_eq!(kept.len(), 10);
        assert!(store.get(ids[0]).unwrap().is_none());
        assert!(store.get(ids[10]).unwrap().is_some());
        let running = store.get(pending).unwrap().unwrap();
        assert!(running.finished.is_none());
        assert_eq!(running.log, b"still-running");
    }

    #[test]
    fn a_different_task_name_keeps_its_own_ten() {
        let (_dir, store) = store();
        for index in 0..10 {
            finish_task(&store, "alpha", "/proj", &[index], 0);
        }
        for index in 0..11 {
            finish_task(&store, "beta", "/proj", &[index], 0);
        }
        assert_eq!(finished(&store, "alpha", "/proj").len(), 10);
        assert_eq!(finished(&store, "beta", "/proj").len(), 10);
    }

    #[test]
    fn set_retain_leaves_three_finished_task_runs() {
        let (_dir, mut store) = store();
        for index in 0..8 {
            finish_task(&store, "paint", "/proj", &[index], 0);
        }
        let pending = store.begin("paint", "/proj").unwrap();
        store.set_retain(3).unwrap();
        assert_eq!(store.retain(), 3);
        assert_eq!(finished(&store, "paint", "/proj").len(), 3);
        assert!(store.get(pending).unwrap().unwrap().finished.is_none());
        store.set_retain(0).unwrap();
        assert!(finished(&store, "paint", "/proj").is_empty());
        assert!(store.get(pending).unwrap().is_some());
    }
}
