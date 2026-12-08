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
//! The task-progress readers [`task_events`] and [`max_eid`] and the kinds
//! [`LEDGER`] and [`OWNER`] are as at freeze `2b2096bf06`, with fallible
//! twins [`try_max_eid`] and [`try_task_events`] for the run that fails
//! closed (#12294); the writers
//! `record_ledger` and `record_owner` have no Rust caller and are not ported.
//! Test: `tests/tasks_track_parity.rs` (`track_events_reads_match_python`,
//! `track_events_task_progress_readers_match_python`).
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

// #12294: the task-progress event kinds and readers of track_events.py at 2b2096bf06.
/// `LEDGER`: an `ilio apply` wrote the task's ledger row (src `ilio`).
pub const LEDGER: &str = "ledger";
/// `OWNER`: the owner answered an item that names the task (src `owner`).
pub const OWNER: &str = "owner";

/// One `task_events` row: `(eid, ts, kind, ref, msg_id)`.
pub type TaskEvent = (i64, f64, String, String, String);

/// `bare(task)`: a task id without its `@MMDD` stamp.
pub fn bare(task: &str) -> &str {
    task.split('@').next().unwrap_or_default()
}

/// Why: `task_progress.py` exits on an unchanged cursor before it reads
/// events; the newest event id is that cursor's first part.
/// What: `max_eid(db)`, the newest `eid`; 0 for a missing database, a
/// missing table or an empty one.
/// Test: `track_events_task_progress_readers_match_python`.
pub fn max_eid(db: &Path) -> i64 {
    try_max_eid(db).unwrap_or(0)
}

/// Why: the task-progress run fails closed on a `tasks.db` it cannot read
/// (#12294, a stated deviation); [`max_eid`] keeps the script's 0.
/// What: the newest `eid` (0 for an empty table), or why it could not be
/// read: a missing file, the `sqlite3` failure (corrupt, locked past the
/// timeout, no `events` table) or output that is not a count.
/// Test: `progress_run_fails_closed_on_a_bad_source`.
///
/// # Errors
/// The read failure text.
pub fn try_max_eid(db: &Path) -> Result<i64, String> {
    if !db.exists() {
        return Err("tasks.db missing".to_owned());
    }
    let rows = query(db, "SELECT coalesce(max(eid), 0) FROM events;")?;
    rows.first()
        .and_then(|r| r.first())
        .and_then(|n| n.trim().parse::<i64>().ok())
        .ok_or_else(|| "sqlite3 returned no max(eid)".to_owned())
}

/// One task's rows, oldest first, or the read failure text.
fn events_of(db: &Path, t: &str) -> Result<Vec<TaskEvent>, String> {
    // #12294: text columns travel as hex, so a newline in a value cannot split its row.
    let sql = format!(
        "SELECT eid, quote(ts), hex(kind), hex(ref), hex(msg_id) FROM events WHERE task = {} OR task LIKE {} ORDER BY ts, eid;",
        crate::commit_hooks::tasks_db::lit(t),
        crate::commit_hooks::tasks_db::lit(&format!("{t}@%"))
    );
    query(db, &sql)?
        .iter()
        .map(Vec::as_slice)
        .map(event_row)
        .collect()
}

/// Why: a row the port cannot read must stop the run, never drop out of the
/// figure (#12294); the script counts every row and raises on a bad `ts`.
/// What: one `eid | quote(ts) | hex(kind) | hex(ref) | hex(msg_id)` line as
/// a [`TaskEvent`]. An error names the row when the column count is wrong,
/// `ts` is not a number (text or NULL: the script's comparison raises
/// `TypeError`) or a text column is not UTF-8.
/// Test: `progress_run_counts_an_event_value_with_a_newline`,
/// `progress_run_fails_closed_on_a_non_numeric_event_ts`.
fn event_row(row: &[String]) -> Result<TaskEvent, String> {
    let [eid, ts, kind, rf, msg_id] = row else {
        return Err(format!("events row {}: wrong column count", row.join("|")));
    };
    let Ok(eid) = eid.parse::<i64>() else {
        return Err(format!("events row eid {eid} is not an integer"));
    };
    let Ok(ts) = ts.parse::<f64>() else {
        return Err(format!("events row {eid}: ts {ts} is not a number"));
    };
    let kind = text_col(eid, kind)?;
    let rf = text_col(eid, rf)?;
    let msg_id = text_col(eid, msg_id)?;
    Ok((eid, ts, kind, rf, msg_id))
}

/// A `hex(...)` column of row `eid` as text, or an error naming it.
fn text_col(eid: i64, h: &str) -> Result<String, String> {
    match unhex(h) {
        Some(s) => Ok(s),
        None => Err(format!("events row {eid}: {h} is not UTF-8 hex")),
    }
}

/// `hex(x)` text back to the value, read as UTF-8 as the script's `sqlite3`
/// module reads text; `None` for anything else.
fn unhex(h: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(h.len() / 2);
    for i in (0..h.len()).step_by(2) {
        bytes.push(u8::from_str_radix(h.get(i..i + 2)?, 16).ok()?);
    }
    String::from_utf8(bytes).ok()
}

/// Why: progress counts a task's own recorded events, never a parent's.
/// What: `task_events(db, tasks)`, `{bare id: rows oldest first}` for rows
/// whose task is the id or the id stamped `@MMDD`; every asked id has an
/// entry. A missing database leaves every list empty; a failed read, or a
/// row that will not read, keeps the ids read before it, as the script's
/// `except sqlite3.Error: pass`.
/// Test: `track_events_task_progress_readers_match_python`.
pub fn task_events(db: &Path, tasks: &[String]) -> BTreeMap<String, Vec<TaskEvent>> {
    let mut out: BTreeMap<String, Vec<TaskEvent>> =
        tasks.iter().map(|t| (t.clone(), Vec::new())).collect();
    if !db.exists() {
        return out;
    }
    for t in tasks {
        let Ok(list) = events_of(db, t) else {
            break;
        };
        out.insert(t.clone(), list);
    }
    out
}

/// Why: the task-progress run must not compute figures from an events
/// table it could not read (#12294, a stated deviation from the script).
/// What: [`task_events`] that fails instead: a missing file, or the first
/// `sqlite3` failure or row that will not read (#12294), is an error even
/// when `tasks` is empty. A database
/// that reads and has no rows for a task gives that task an empty list.
/// Test: `progress_run_fails_closed_on_a_bad_source`.
///
/// # Errors
/// The read failure text.
pub fn try_task_events(
    db: &Path,
    tasks: &[String],
) -> Result<BTreeMap<String, Vec<TaskEvent>>, String> {
    if !db.exists() {
        return Err("tasks.db missing".to_owned());
    }
    tasks
        .iter()
        .map(|t| events_of(db, t).map(|list| (t.clone(), list)))
        .collect()
}
