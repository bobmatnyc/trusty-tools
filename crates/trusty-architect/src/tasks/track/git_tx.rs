//! `task_progress.py`'s `git_events` and `tx_events`: commits and attributed
//! transcript messages as progress events.
//!
//! Why: a commit naming an open IL task, and an hour of attributed messages
//! in `tasks.db`, each move that task's percent by one step (aq-T79).
//! What: [`git_events`] (`git log --since=@<since>` in the given repo: one
//! event per live task a commit message names, `git:<sha>:<task>`, never an
//! explicit pct) and [`tx_events`] (`msgs` grouped by column and hour,
//! `tx:<task>:<hour>`). Both read only; the repo and database are inputs.
//! Test: `git_events_match_python`, `tx_events_match_python`.
// #12292: W3d1 part 2.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::progress::{ProgressEvent, line_events};
use super::track_events::query;
use crate::commit_hooks::tasks_db::real;
use crate::process::{RunFailure, run_bounded};

/// `git_events(since, tids, repo)`.
///
/// # Errors
/// `git` could not start or ran past 30 s (the script raised). A non-zero
/// exit reads as no commits, as the script ignores the return code.
pub fn git_events(
    since: f64,
    tids: &BTreeSet<String>,
    repo: &Path,
) -> Result<Vec<ProgressEvent>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("log")
        .arg(format!("--since=@{}", since as i64))
        .arg("--format=%H%x1f%ct%x1f%B%x1e")
        .current_dir(repo);
    let done = match run_bounded(cmd, Duration::from_secs(30)) {
        Ok(d) => d,
        Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => return Err(format!("git: {e}")),
        Err(RunFailure::Timeout) => return Err("git log timed out".to_owned()),
    };
    let text = String::from_utf8_lossy(&done.stdout);
    let mut out = Vec::new();
    for rec in text.split('\u{1e}') {
        let mut parts = rec.trim_matches('\n').splitn(3, '\u{1f}');
        let (Some(sha), Some(ct), Some(body)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Ok(ts) = ct.trim().parse::<f64>() else {
            continue;
        };
        out.extend(
            line_events("git", sha.trim(), ts, body, tids)
                .into_iter()
                .map(|e| ProgressEvent { pct: None, ..e }),
        );
    }
    Ok(out)
}

/// `tx_events(since, tids, db)`: `[]` when the database is absent or
/// unreadable.
pub fn tx_events(since: f64, tids: &BTreeSet<String>, db: &Path) -> Vec<ProgressEvent> {
    try_tx_events(since, tids, db).unwrap_or_default()
}

/// [`tx_events`] answering a failed read instead of `[]`, so a run that
/// advances its cursor never steps past a read it could not make (#12292
/// item 5). An absent database, or one with no `msgs` table yet, is
/// still `[]`.
///
/// # Errors
/// The `sqlite3` failure text.
pub fn try_tx_events(
    since: f64,
    tids: &BTreeSet<String>,
    db: &Path,
) -> Result<Vec<ProgressEvent>, String> {
    if !db.exists() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT col, CAST(ts/3600 AS INTEGER) h, quote(max(ts)) FROM msgs WHERE ts >= {} AND col IS NOT NULL GROUP BY col, h;",
        real(since)
    );
    let rows = match query(db, &sql) {
        Ok(r) => r,
        // A store with no ingest yet holds no `msgs` table: no messages.
        Err(e) if e.contains("no such table: msgs") => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(rows
        .into_iter()
        .filter_map(|row| match row.as_slice() {
            [c, h, ts] if tids.contains(c) => Some(ProgressEvent {
                ts: ts.parse().ok()?,
                id: format!("tx:{c}:{h}"),
                task: c.clone(),
                pct: None,
            }),
            _ => None,
        })
        .collect())
}
