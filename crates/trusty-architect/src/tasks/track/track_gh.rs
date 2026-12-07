//! `track_gh.py`, the row builder: PR state changes and CI results of the
//! watched repos as `tasks.db` `events` rows (SPEC-TRACK-01 section 4).
//!
//! Why: a PR opened, merged or closed and a finished CI run are the movement
//! the dashboard "moving" test counts besides commits.
//! What: [`task_of`] (the first `Task:` id, `stamp` with `@MMDD`),
//! [`pr_rows`], [`run_rows`], and [`sweep`], which takes the `gh` fetch and
//! the row writer as closures, and [`write_status`] (`track-gh.json`, into
//! the trial store only). The watched repos and their gh config dirs are
//! rig inputs (`architect_config::rig`), never constants here.
//! Test: `tests/tasks_track_parity.rs` (`track_gh_rows_match_python`,
//! `track_gh_sweep_matches_python`), `track_gh_status_matches_python`.
// #12292: W3d1 tasks part 1.

use std::collections::BTreeMap;

use serde_json::Value;

use super::events::is_truthy;
use super::iso::strptime_utc;
use super::shadow::ShadowRoot;
use crate::commit_hooks::task_ref;

/// Rows older than this are not written.
pub const LOOKBACK_S: f64 = 7.0 * 86400.0;
/// `gh pr list --limit`.
pub const PR_LIMIT: u32 = 30;
/// `gh run list --limit`.
pub const RUN_LIMIT: u32 = 20;

/// One `events` row: `(kind, ts, task, src, ref, msg_id)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// `pr` or `ci`.
    pub kind: &'static str,
    /// Epoch seconds of the state change.
    pub ts: f64,
    /// `id@MMDD` or a bare id.
    pub task: Option<String>,
    /// `stamp` or `inferred`.
    pub src: &'static str,
    /// `owner/name#N` or `owner/name@run id`.
    pub reference: String,
    /// The PR state or the run conclusion.
    pub msg_id: String,
}

/// A task binding: `(task, src)`.
pub type TaskSrc = (Option<String>, &'static str);

/// `epoch(s)`: `%Y-%m-%dT%H:%M:%SZ` as UTC, `None` otherwise.
fn epoch(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_str)
        .and_then(|s| strptime_utc(s, "%Y-%m-%dT%H:%M:%SZ"))
}

/// `f"{v}"` for the scalar fields `gh` returns.
fn display(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(other) => other.to_string(),
    }
}

/// `task_of(*texts)`: the first `Task:` id of the texts.
pub fn task_of(texts: &[Option<&Value>]) -> TaskSrc {
    for t in texts {
        let text = super::events::str_or_empty(*t);
        if let Some((id, date)) = task_ref(&text) {
            return match date {
                Some(d) => (Some(format!("{id}@{d}")), "stamp"),
                None => (Some(id), "inferred"),
            };
        }
    }
    (None, "inferred")
}

/// `pr_rows(repo, prs, now)`: one row per state reached inside the window.
pub fn pr_rows(repo: &str, prs: &[Value], now: f64) -> Vec<Row> {
    let mut out = Vec::new();
    for p in prs {
        let (task, src) = task_of(&[p.get("title"), p.get("body")]);
        for (state, key) in [
            ("OPEN", "createdAt"),
            ("MERGED", "mergedAt"),
            ("CLOSED", "closedAt"),
        ] {
            let Some(t) = epoch(p.get(key)) else { continue };
            if now - t > LOOKBACK_S
                || (state == "CLOSED" && p.get("mergedAt").is_some_and(is_truthy))
            {
                continue;
            }
            out.push(Row {
                kind: "pr",
                ts: t,
                task: task.clone(),
                src,
                reference: format!("{repo}#{}", display(p.get("number"))),
                msg_id: state.to_owned(),
            });
        }
    }
    out
}

/// `run_rows(repo, runs, sha_task, now)`: one row per completed run; a run
/// with no `Task:` in its title takes the task of its head sha.
pub fn run_rows(
    repo: &str,
    runs: &[Value],
    sha_task: &BTreeMap<String, TaskSrc>,
    now: f64,
) -> Vec<Row> {
    let mut out = Vec::new();
    for r in runs {
        let Some(t) = epoch(r.get("updatedAt")) else {
            continue;
        };
        if r.get("status").and_then(Value::as_str) != Some("completed") || now - t > LOOKBACK_S {
            continue;
        }
        let (mut task, mut src) = task_of(&[r.get("displayTitle")]);
        if task.is_none()
            && let Some((t2, s2)) = r
                .get("headSha")
                .and_then(Value::as_str)
                .and_then(|sha| sha_task.get(sha))
        {
            task.clone_from(t2);
            src = *s2;
        }
        let conclusion = r.get("conclusion").filter(|c| is_truthy(c));
        out.push(Row {
            kind: "ci",
            ts: t,
            task,
            src,
            reference: format!("{repo}@{}", display(r.get("databaseId"))),
            msg_id: conclusion.map_or_else(|| "unknown".to_owned(), |c| display(Some(c))),
        });
    }
    out
}

/// The `gh` argument lists `sweep` fetches, PRs then runs.
pub fn fetch_args() -> [Vec<String>; 2] {
    let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    [
        v(&[
            "pr",
            "list",
            "--state",
            "all",
            "--limit",
            &PR_LIMIT.to_string(),
            "--json",
            "number,title,body,createdAt,mergedAt,closedAt,headRefOid",
        ]),
        v(&[
            "run",
            "list",
            "--limit",
            &RUN_LIMIT.to_string(),
            "--json",
            "databaseId,status,conclusion,displayTitle,headSha,updatedAt",
        ]),
    ]
}

/// `sweep(repos, db, now, fetch, dry_run)`: `(rows written, [repo errors])`.
/// `known` is the `{sha: (task, src)}` map of stored commit events;
/// `fetch(repo, args)` is the parsed `gh` JSON list or the error text;
/// `record(row)` is `track_events.record` (true for a new row).
pub fn sweep(
    repos: &[String],
    now: f64,
    known: &BTreeMap<String, TaskSrc>,
    mut fetch: impl FnMut(&str, &[String]) -> Result<Vec<Value>, String>,
    mut record: impl FnMut(&Row) -> bool,
    dry_run: bool,
) -> (usize, Vec<String>) {
    let (mut written, mut errors) = (0, Vec::new());
    let [pr_args, run_args] = fetch_args();
    for repo in repos {
        let prs = match fetch(repo.as_str(), pr_args.as_slice()) {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{repo}: {e}"));
                continue;
            }
        };
        let runs = match fetch(repo.as_str(), run_args.as_slice()) {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{repo}: {e}"));
                continue;
            }
        };
        let mut sha_task = known.clone();
        for p in &prs {
            let (t, s) = task_of(&[p.get("title"), p.get("body")]);
            if let (Some(t), "stamp", Some(sha)) = (
                t,
                s,
                p.get("headRefOid")
                    .filter(|v| is_truthy(v))
                    .and_then(Value::as_str),
            ) {
                sha_task.insert(sha.to_owned(), (Some(t), s));
            }
        }
        for row in pr_rows(repo, &prs, now)
            .iter()
            .chain(run_rows(repo, &runs, &sha_task, now).iter())
        {
            if dry_run || record(row) {
                written += 1;
            }
        }
    }
    (written, errors)
}

/// The `track-gh.json` record, in the script's key order.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Status<'a> {
    /// `time.time()` at the write.
    pub ts: f64,
    /// The number of repos swept.
    pub repos: usize,
    /// New rows written.
    pub rows: usize,
    /// One `"<repo>: <error>"` per failed repo.
    pub errors: &'a [String],
}

/// Why: `main`'s `track-gh.json` write, the sweep's last-run record.
/// What: `json.dump({ts, repos, rows, errors})` (Python separators, ASCII)
/// to the trial store's `track-gh.json`, never the live inbox (#12292
/// item 3). The script dropped a failed write silently; the port answers it.
/// Test: `track_gh_status_matches_python`, `track_gh_status_write_error_is_answered`.
///
/// # Errors
/// The failed step's text.
// #12292: W3d1, the track-gh.json write.
pub fn write_status(shadow: &ShadowRoot, st: &Status<'_>) -> Result<(), String> {
    let text = crate::pyjson::to_python_json(st, true).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(shadow.dir())
        .map_err(|e| format!("{}: {e}", shadow.dir().display()))?;
    let path = shadow.track_gh_status();
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}
