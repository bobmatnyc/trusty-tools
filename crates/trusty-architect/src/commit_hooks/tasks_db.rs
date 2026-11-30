//! The two `tasks.db` touches of the commit hooks, through the `sqlite3` CLI.
//!
//! Why: the hook counts a task's messages for its `Tokens:` trailer and the
//! post-commit worker records one `commit` event (SPEC-TRACK-01). The crate
//! links no SQLite (Cargo.toml #9171 A1), so both run the system `sqlite3`
//! with every value written as a SQL literal; a missing `sqlite3`, a locked
//! or unreadable database reads as the script's "unavailable" or `False`.
//! What: [`tokens_line`] is `commit_hooks.tokens_line`; [`record_commit`] is
//! `track_events.record("commit", ...)` (schema ensured, `INSERT OR IGNORE`);
//! its failure is an error, never a silent `False` (#12282 fail-closed).
//! Edge: `track_events.py` belongs to the tasks slice (W3d1); this is the
//! one call the hook needs, not that module's port.
//! Test: `commit_msg_matches_python_goldens`, `post_commit_worker_matches_python_golden`.
// #12282: the W2b commit hooks port.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::poller::pyfmt::py_float_repr;
use crate::process::{run_bounded, run_bounded_input};

/// `track_events.SCHEMA`.
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS events (
  eid INTEGER PRIMARY KEY, ts REAL NOT NULL, ingested REAL NOT NULL, kind TEXT NOT NULL, real INTEGER NOT NULL,
  task TEXT, parent_task TEXT, session TEXT, claude_session TEXT, turn TEXT, msg_id TEXT NOT NULL DEFAULT '', agent_id TEXT, ref TEXT NOT NULL DEFAULT '',
  model TEXT, account TEXT, tokens_in INT, tokens_out INT, saved_pct REAL, src TEXT NOT NULL,
  UNIQUE(kind, ref, msg_id, ts));
CREATE INDEX IF NOT EXISTS events_task ON events(task, ts);
";

/// A SQL string literal.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A SQL real literal, as Python binds a float.
fn real(x: f64) -> String {
    py_float_repr(x)
}

/// `tokens_line(tid, since_ts, db)`: `msgs=N out=M since=...` or `unavailable`.
pub(crate) fn tokens_line(tid: &str, since_ts: Option<f64>, db: &Path) -> String {
    if !db.exists() {
        return "unavailable".to_owned();
    }
    let since = since_ts.filter(|s| *s != 0.0);
    let bound = since.map_or_else(|| "0".to_owned(), real);
    let sql = format!(
        "SELECT count(*), coalesce(sum(out_tokens),0), min(ts) FROM msgs WHERE (task_id = {t} OR col = {t}) AND ts > {bound};",
        t = lit(tid)
    );
    let mut cmd = Command::new("sqlite3");
    cmd.args([
        "-batch",
        "-noheader",
        "-separator",
        "|",
        "-cmd",
        ".timeout 1000",
    ])
    .arg(db)
    .arg(sql);
    let Ok(done) = run_bounded(cmd, Duration::from_secs(10)) else {
        return "unavailable".to_owned();
    };
    let out = String::from_utf8_lossy(&done.stdout);
    let mut cols = out.trim_end_matches('\n').split('|');
    let (Some(n), Some(sum), true) = (cols.next(), cols.next(), done.status.success()) else {
        return "unavailable".to_owned();
    };
    let since = since.map_or_else(
        || "task-start".to_owned(),
        |s| format!("commit@{}", s as i64),
    );
    format!("msgs={n} out={sum} since={since}")
}

/// `track_events.record("commit", ts, True, task, src, ref=sha, db=db)`:
/// `Ok(true)` when a new row was written, `Ok(false)` when the row was
/// already there (`INSERT OR IGNORE`).
///
/// # Errors
/// The text of the failure when the directory, `sqlite3` or the write
/// fails; the script's `False` for those cases dropped the event (#12282).
pub(crate) fn record_commit(
    db: &Path,
    ts: f64,
    task: &str,
    src: &str,
    sha: &str,
    now: f64,
) -> Result<bool, String> {
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let script = format!(
        "{SCHEMA}INSERT OR IGNORE INTO events (ts, ingested, kind, real, task, session, msg_id, ref, src) VALUES ({}, {}, 'commit', 1, {}, NULL, '', {}, {});\nSELECT changes();\n",
        real(ts),
        real(now),
        lit(task),
        lit(sha),
        lit(src)
    );
    let mut cmd = Command::new("sqlite3");
    cmd.args(["-batch", "-noheader", "-cmd", ".timeout 5000"])
        .arg(db);
    let done = super::checked(
        "sqlite3",
        run_bounded_input(cmd, Some(script.into_bytes()), Duration::from_secs(10)),
    )?;
    Ok(String::from_utf8_lossy(&done.stdout).trim() == "1")
}
