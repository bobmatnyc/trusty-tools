//! The store side of `task_ingest.py`: `tasks.db`'s ingest tables, their
//! migration, and the ingest lock.
//!
//! Why: the crate links no SQLite (#9171 A1), so the ingest talks to the
//! host `sqlite3` as `commit_hooks::tasks_db` and `shadow::record` do; and
//! the database is the trial store's, never the live one (#12292 item 3).
//! What: [`Db`] (opened only from a [`ShadowRoot`]; [`Db::connect`] is the
//! script's `connect`: WAL, the schema, [`Db::migrate`]), [`Db::query`]
//! (one `SELECT` read back as JSON, so `NULL` and `''` stay apart),
//! [`Db::exec`] (one script in a transaction; the first error rolls it
//! back), and [`Lock`] (`flock` on `tasks.db.lock`, bounded wait).
//! Test: `ingest_schema_and_migration_match_python`, `ingest_lock_is_exclusive`
//! (tests/tasks_track_ingest.rs).
// #12292: W3d1, the task_ingest writer side.

use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::shadow::ShadowRoot;
use crate::process::run_bounded_input;

/// `SCHEMA_SQL`, byte for byte.
pub const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, project TEXT NOT NULL, session TEXT NOT NULL, kind TEXT NOT NULL,
  agent TEXT NOT NULL DEFAULT '', what TEXT NOT NULL DEFAULT '', tm TEXT NOT NULL DEFAULT '', transcript TEXT NOT NULL DEFAULT '', agent_task TEXT);
CREATE TABLE IF NOT EXISTS msgs (msg_id TEXT PRIMARY KEY, file_id INTEGER NOT NULL, task_id TEXT NOT NULL, col TEXT, raw_task TEXT, origin TEXT NOT NULL DEFAULT '',
  ts REAL NOT NULL, out_tokens INTEGER NOT NULL, src TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS msgs_ts ON msgs(ts);
CREATE TABLE IF NOT EXISTS cursors (path TEXT PRIMARY KEY, offset INTEGER NOT NULL, size INTEGER NOT NULL, mtime REAL NOT NULL, sticky_task TEXT, sticky_ts REAL);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, val TEXT);
CREATE VIEW IF NOT EXISTS msgv AS SELECT m.msg_id, f.project, f.session, m.task_id, m.col, m.raw_task, m.origin, date(m.ts, 'unixepoch') AS day, m.ts, f.kind,
  f.path AS agent_file, m.out_tokens, m.src FROM msgs m JOIN files f ON f.id = m.file_id;
CREATE VIEW IF NOT EXISTS rollup AS SELECT project, session, task_id, col, day, count(*) AS n, sum(out_tokens) AS tokens, max(ts) AS last FROM msgv
  GROUP BY project, session, task_id, col, day;
";

/// `USAGE_COLS`: the usage columns added to a `msgs` table made before them.
pub const USAGE_COLS: [(&str, &str); 5] = [
    ("in_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("cache_read", "INTEGER NOT NULL DEFAULT 0"),
    ("cache_write", "INTEGER NOT NULL DEFAULT 0"),
    ("model", "TEXT"),
    ("ing", "REAL NOT NULL DEFAULT 0"),
];

const TRIGGER: &str = "CREATE TRIGGER IF NOT EXISTS msgs_ing AFTER INSERT ON msgs BEGIN UPDATE msgs SET ing = (julianday('now') - 2440587.5) * 86400.0 WHERE msg_id = NEW.msg_id; END;";

/// The trial `tasks.db`.
#[derive(Debug, Clone)]
pub struct Db {
    path: PathBuf,
}

impl Db {
    /// The trial store's database (`<root>/shadow/tasks.db`).
    pub fn open(shadow: &ShadowRoot) -> Self {
        Self {
            path: shadow.tasks_db(),
        }
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn run(&self, flags: &[&str], script: String) -> Result<String, String> {
        let mut cmd = Command::new("sqlite3");
        cmd.args(["-batch", "-bail", "-noheader"])
            .args(flags)
            .args(["-cmd", ".timeout 5000"])
            .arg(&self.path);
        let done = crate::commit_hooks::checked(
            "sqlite3",
            run_bounded_input(cmd, Some(script.into_bytes()), Duration::from_secs(120)),
        )?;
        Ok(String::from_utf8_lossy(&done.stdout).into_owned())
    }

    /// One `SELECT`: its rows as JSON objects (`[]` for none).
    ///
    /// # Errors
    /// The `sqlite3` failure text or unreadable output.
    pub fn query(&self, sql: &str) -> Result<Vec<serde_json::Map<String, Value>>, String> {
        let out = self.run(&["-json"], format!("{sql};\n"))?;
        if out.trim().is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<Value> =
            serde_json::from_str(&out).map_err(|e| format!("sqlite3 output: {e}"))?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r {
                Value::Object(o) => Some(o),
                _ => None,
            })
            .collect())
    }

    /// `script` inside `BEGIN` / `COMMIT`; the first error rolls all of it back.
    ///
    /// # Errors
    /// The `sqlite3` failure text.
    pub fn exec(&self, script: &str) -> Result<(), String> {
        self.run(
            &[],
            format!("PRAGMA synchronous=NORMAL;\nBEGIN IMMEDIATE;\n{script}\nCOMMIT;\n"),
        )
        .map(drop)
    }

    /// Why: `connect(path)`, before every ingest command.
    /// What: the directory, WAL, the schema, then [`Db::migrate`].
    /// Test: `ingest_schema_and_migration_match_python`.
    ///
    /// # Errors
    /// The `sqlite3` failure text.
    pub fn connect(shadow: &ShadowRoot) -> Result<Self, String> {
        std::fs::create_dir_all(shadow.dir()).map_err(|e| format!("OSError: {e}"))?;
        let db = Self::open(shadow);
        db.run(&[], format!("PRAGMA journal_mode=WAL;\n{SCHEMA_SQL}"))?;
        db.migrate()?;
        Ok(db)
    }

    fn columns(&self, table: &str) -> Result<Vec<String>, String> {
        Ok(self
            .query(&format!("SELECT name FROM pragma_table_info('{table}')"))?
            .iter()
            .filter_map(|r| r.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    /// `migrate(conn)`: `files.ret` (re-reading every stored subagent's
    /// hand-back), the usage columns, the `ing` trigger. A column another
    /// process added first is not an error.
    ///
    /// # Errors
    /// An `ALTER` that failed while the column is still missing.
    pub fn migrate(&self) -> Result<(), String> {
        if !self.columns("files")?.iter().any(|c| c == "ret") {
            let r = self.exec(
                "ALTER TABLE files ADD COLUMN ret TEXT;\nDELETE FROM cursors WHERE path IN (SELECT path FROM files WHERE kind='agent');",
            );
            if let Err(e) = r
                && !self.columns("files")?.iter().any(|c| c == "ret")
            {
                return Err(e);
            }
        }
        for (name, decl) in USAGE_COLS {
            if !self.columns("msgs")?.iter().any(|c| c == name) {
                let r = self.exec(&format!("ALTER TABLE msgs ADD COLUMN {name} {decl};"));
                if let Err(e) = r
                    && !self.columns("msgs")?.iter().any(|c| c == name)
                {
                    return Err(e);
                }
            }
        }
        self.exec(TRIGGER)
    }

    /// Why: `--stats` counts the PM-event rows whether or not `PM_EVENTS`
    /// is on (`pm_event.Applier(conn, ...).stats()` at `2b2096bf06`).
    /// What: creates the `pm_events` table as the applier does, then
    /// `{result: count}` as Python's `json.dumps` writes it, results in
    /// `GROUP BY` (byte) order; `{}` for an empty table.
    /// Test: `cli_ingest_stats_count_pm_events_as_python`.
    ///
    /// # Errors
    /// The `sqlite3` failure text.
    pub fn pm_event_stats(&self) -> Result<String, String> {
        // #12294: task_ingest --stats gained pm_events at 2b2096bf06.
        self.run(&[], format!("{PM_EVENTS_SQL}\n"))?;
        let rows =
            self.query("SELECT result AS r, count(*) AS n FROM pm_events GROUP BY result")?;
        let mut counts = serde_json::Map::new();
        for row in rows {
            let r = row.get("r").and_then(Value::as_str).unwrap_or_default();
            let n = row.get("n").and_then(Value::as_i64).unwrap_or(0);
            counts.insert(r.to_owned(), Value::from(n));
        }
        crate::pyjson::to_python_json(&counts, true).map_err(|e| format!("pm_events: {e}"))
    }
}

/// `pm_event.SCHEMA_SQL` at `2b2096bf06`, byte for byte.
pub const PM_EVENTS_SQL: &str = "CREATE TABLE IF NOT EXISTS pm_events (msg_id TEXT PRIMARY KEY, task TEXT NOT NULL, item TEXT, pct INTEGER, result TEXT NOT NULL, ts REAL NOT NULL) WITHOUT ROWID;";

/// The ingest lock: `flock(LOCK_EX)` on `<db>.lock`, polled every 50 ms.
#[derive(Debug)]
pub struct Lock {
    _file: std::fs::File,
}

impl Lock {
    /// `Lock(path, wait).__enter__()`: `Ok(None)` when another ingest held it
    /// past `wait`.
    ///
    /// # Errors
    /// The lock file could not be created.
    pub fn acquire(path: &Path, wait: Duration) -> Result<Option<Self>, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("OSError: {e}"))?;
        }
        let file = std::fs::File::create(path).map_err(|e| format!("OSError: {e}"))?;
        let end = Instant::now() + wait;
        loop {
            // SAFETY: flock on a descriptor this function owns.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Some(Self { _file: file }));
            }
            if Instant::now() >= end {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A SQL literal for an optional string.
pub fn opt_lit(v: Option<&str>) -> String {
    v.map_or_else(|| "NULL".to_owned(), crate::commit_hooks::tasks_db::lit)
}
