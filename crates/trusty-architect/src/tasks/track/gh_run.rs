//! `track_gh.py`'s side effects: the real `gh` runner and the commit-sha map.
//!
//! Why: [`super::track_gh::sweep`] takes its fetch and its known-sha map as
//! inputs; the poller needs the real ones. The watched repos and the gh
//! config directory of each owner are rig inputs, injected by the caller
//! (#12292 item 4), never constants here.
//! What: [`gh_command`] (`gh <args> --repo <repo>`, `GH_TOKEN` and
//! `GITHUB_TOKEN` removed, `GH_CONFIG_DIR` from the owner map), [`gh_json`]
//! (`track_gh.gh_json`: a bounded run, the parsed JSON list or the error
//! text) and [`commit_tasks`] (`{sha: (task, stamp)}` of the stored commit
//! events, read-only; an unreadable store is an error). Nothing here writes.
//! Test: `gh_command_drops_tokens_and_sets_the_owner_config`,
//! `gh_json_reads_a_list_and_words_a_failure`, `commit_tasks_matches_python`.
// #12292: W3d1 part 2.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::track_events::query;
use super::track_gh::TaskSrc;
use crate::process::{RunFailure, run_bounded};

/// `timeout=60` of the script's `subprocess.run`.
pub const GH_TIMEOUT: Duration = Duration::from_secs(60);

/// `gh <args> --repo <repo>` as `gh_json` runs it: the token variables
/// removed, `GH_CONFIG_DIR` set when `gh_dirs` names the repo's owner.
pub fn gh_command(
    program: &OsStr,
    repo: &str,
    args: &[String],
    gh_dirs: &BTreeMap<String, PathBuf>,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).arg("--repo").arg(repo);
    cmd.env_remove("GH_TOKEN").env_remove("GITHUB_TOKEN");
    let owner = repo.split('/').next().unwrap_or_default();
    if let Some(dir) = gh_dirs.get(owner) {
        cmd.env("GH_CONFIG_DIR", dir);
    }
    cmd
}

/// `gh_json(repo, args)`: the JSON list `gh` printed (`[]` for no output).
///
/// # Errors
/// The script's `RuntimeError` text (`stderr.strip()[:160]`, else
/// `gh exit N`), a JSON error, or the spawn / timeout failure.
pub fn gh_json(
    program: &OsStr,
    repo: &str,
    args: &[String],
    gh_dirs: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Value>, String> {
    let done = match run_bounded(gh_command(program, repo, args, gh_dirs), GH_TIMEOUT) {
        Ok(d) => d,
        Err(RunFailure::Spawn(e)) => return Err(e.to_string()),
        Err(RunFailure::Timeout) => return Err("gh timed out".to_owned()),
        Err(RunFailure::Wait(e)) => return Err(e.to_string()),
    };
    if !done.status.success() {
        let err: String = String::from_utf8_lossy(&done.stderr)
            .trim()
            .chars()
            .take(160)
            .collect();
        return Err(if err.is_empty() {
            format!("gh exit {}", done.status.code().unwrap_or(-1))
        } else {
            err
        });
    }
    let text = String::from_utf8_lossy(&done.stdout);
    let text = if text.is_empty() { "[]" } else { &text };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(v)) => Ok(v),
        Ok(_) => Err("gh printed JSON that is not a list".to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// `commit_tasks(db)`: `{sha: (task, "stamp")}` of the stored stamped commit
/// events. An absent database, or one with no `events` table yet, is `{}`.
///
/// # Errors
/// The `sqlite3` failure text when the database cannot be read; the script
/// answered `{}` and its caller wrote rows without their task (#12292).
pub fn commit_tasks(db: &Path) -> Result<BTreeMap<String, TaskSrc>, String> {
    let sql =
        "SELECT ref, task FROM events WHERE kind='commit' AND src='stamp' AND task IS NOT NULL;";
    if !db.exists() {
        return Ok(BTreeMap::new());
    }
    // #12292: fallible, so a failed read is never read as no rows.
    let rows = match query(db, sql) {
        Ok(r) => r,
        Err(e) if e.contains("no such table: events") => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    Ok(rows
        .into_iter()
        .filter_map(|row| match row.as_slice() {
            [sha, task] => Some((sha.clone(), (Some(task.clone()), "stamp"))),
            _ => None,
        })
        .collect())
}
