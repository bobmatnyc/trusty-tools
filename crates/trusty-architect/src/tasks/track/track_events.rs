//! `track_events.py`, the readers of the `tasks.db` `events` table
//! (SPEC-TRACK-01 section 4).
//!
//! Why: "moving" means a real, stamped event (a commit, a PR state change or
//! a CI result carrying a task id), not a message or a relay.
//! What: [`last_real_stamps`] (`{bare id: newest ts}` over real stamped
//! rows; `{}` when the table or database is absent or unreadable) and
//! [`recent_real`] (the 24 h count; an error when unreadable). Both open the
//! database read-only through the system `sqlite3` (the crate links no
//! SQLite, #9171 A1). The writer, `record`, is `commit_hooks::tasks_db`.
//! Test: `tests/tasks_track_parity.rs` (`track_events_reads_match_python`).
// #12292: W3d1 tasks part 1.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::poller::pyfmt::py_float_repr;
use crate::process::run_bounded;

/// `WINDOW_S`: the `recent_real` window.
pub const WINDOW_S: f64 = 24.0 * 3600.0;
const SEP: &str = "\u{1f}";

/// Run one read-only query; the rows' columns, or the failure text.
pub(crate) fn query(db: &Path, sql: &str) -> Result<Vec<Vec<String>>, String> {
    let mut cmd = Command::new("sqlite3");
    cmd.args([
        "-batch",
        "-noheader",
        "-readonly",
        "-separator",
        SEP,
        "-cmd",
        ".timeout 5000",
    ])
    .arg(db)
    .arg(sql);
    let done = crate::commit_hooks::checked("sqlite3", run_bounded(cmd, Duration::from_secs(10)))?;
    Ok(String::from_utf8_lossy(&done.stdout)
        .lines()
        .map(|l| l.split(SEP).map(str::to_owned).collect())
        .collect())
}

/// `last_real_stamps(db)`: `{bare task id (no @MMDD): newest ts}`.
pub fn last_real_stamps(db: &Path) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    if !db.exists() {
        return out;
    }
    let sql = "SELECT task, quote(max(ts)) FROM events WHERE real=1 AND src='stamp' AND task IS NOT NULL GROUP BY task;";
    let Ok(rows) = query(db, sql) else {
        return out;
    };
    for row in rows {
        let (Some(task), Some(ts)) = (row.first(), row.get(1).and_then(|t| t.parse::<f64>().ok()))
        else {
            continue;
        };
        let bare = task.split('@').next().unwrap_or_default().to_owned();
        let cur = out.get(&bare).copied().unwrap_or(0.0_f64);
        out.insert(bare, ts.max(cur));
    }
    out
}

/// `recent_real(db, now)`: real stamped rows in the last 24 h.
///
/// # Errors
/// `tasks.db missing`, or the `sqlite3` failure text.
pub fn recent_real(db: &Path, now: f64) -> Result<i64, String> {
    if !db.exists() {
        return Err("tasks.db missing".to_owned());
    }
    let sql = format!(
        "SELECT count(*) FROM events WHERE real=1 AND src='stamp' AND ts >= {};",
        py_float_repr(now - WINDOW_S)
    );
    let rows = query(db, &sql)?;
    rows.first()
        .and_then(|r| r.first())
        .and_then(|n| n.trim().parse::<i64>().ok())
        .ok_or_else(|| "sqlite3 returned no count".to_owned())
}
