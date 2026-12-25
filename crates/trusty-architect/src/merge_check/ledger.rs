//! The job's side of the Intent Ledger: which issues have a verify task, and
//! the two writes, add and close.
//!
//! Why: one live task per issue (#14154). The key is the issue reference in
//! the title, so the lookup must see every place a task can be: `state.json`,
//! `parked.json`, `archive.jsonl` and the monthly `archive-<YYYYMM>.jsonl`.
//! What: [`read`] is strict: a file it cannot read is an error, never an empty
//! ledger. [`add`] and [`close`] go through [`Ledger::write_ops`]. New tasks
//! serve one goal of rank [`GOAL_RANK`], which gives them the lowest priority:
//! the WIP cap parks them and never the Architect's own work. Verify tasks it
//! parks move to `parked.json` in the same call, so a backfill does not fill
//! `state.json` to its size bar.
//! Test: `key_only_in_an_archive_is_not_added_again_and_is_named_once`,
//! `an_unreadable_ledger_changes_nothing_and_alerts`,
//! `a_failed_ledger_write_alerts_and_is_retried` (tests/merge_check.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::clock::Clock;
use crate::il::json::{Json, obj};
use crate::il::ledger::Ledger;
use crate::il::ops::Ctx;
use crate::il::park::read_parked;
use crate::il::store::{Paths, Where, load_state, resolve};
use crate::il::time::parse_ts;
use crate::il::{IlError, IlResult};

/// Adds per commit: about 11 KB, so a batch fits under the 64 KB bar.
const BATCH: usize = 40;
/// The `done_when` of every verify task; short, for the ledger's size.
const DONE_WHEN: &str = "issue closed, each criterion has evidence";

/// How the outcome of a task this job closed starts.
const OUTCOME: &str = "closed with evidence for each criterion: ";
/// The goal every verify task serves.
const GOAL: &str = "Check merged issues before they close";
/// From rank 7 on a goal's tasks have priority 5, the lowest.
const GOAL_RANK: i64 = 9;

/// An issue reference: the repository in lower case, and the number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Key {
    pub(crate) repo: String,
    pub(crate) n: u64,
}

impl Key {
    pub(crate) fn new(repo: &str, n: u64) -> Self {
        Self {
            repo: repo.to_lowercase(),
            n,
        }
    }

    /// The key of `<owner>/<repo>#N`, the form [`std::fmt::Display`] writes.
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let (repo, n) = s.split_once('#')?;
        n.parse().ok().map(|n| Self::new(repo, n))
    }

    /// The key of a `verify <owner>/<repo>#N ...` title.
    fn from_title(title: &str) -> Option<Self> {
        let (repo, rest) = title.trim().strip_prefix("verify ")?.split_once('#')?;
        let n = rest.split_whitespace().next()?.trim_end_matches([':', ',']);
        (repo.contains('/') && !repo.contains(' '))
            .then(|| n.parse().ok())
            .flatten()
            .map(|n| Self::new(repo, n))
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.repo, self.n)
    }
}

/// One live verify task.
#[derive(Debug, Clone)]
pub(crate) struct Task {
    pub(crate) key: Key,
    pub(crate) id: String,
    pub(crate) to: String,
    /// When it was added, Unix seconds.
    pub(crate) created: Option<i64>,
    pub(crate) blocked: bool,
    /// It is in `parked.json`.
    aside: bool,
}

impl Task {
    /// A task that would be added now (report mode).
    pub(crate) fn new(key: Key, to: &str, now: i64) -> Self {
        Self {
            key,
            id: String::new(),
            to: to.to_owned(),
            created: Some(now),
            blocked: false,
            aside: false,
        }
    }
}

/// The verify tasks of a ledger.
#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) live: Vec<Task>,
    /// The last closed task of each key.
    pub(crate) archived: HashMap<Key, Closed>,
}

/// What a closed verify task tells about its close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Closed {
    /// When the task was closed, Unix seconds.
    pub(crate) at: Option<i64>,
    /// The `closed_at` of the issue when this job closed the task; `None` when
    /// a person did.
    pub(crate) issue_closed: Option<String>,
}

impl Snapshot {
    /// Notes a closed task; the latest one of a key counts.
    fn closed(&mut self, t: &Json, at: Option<i64>) {
        let Some(key) = Key::from_title(t.s("title")) else {
            return;
        };
        let ours = t.s("outcome").strip_prefix(OUTCOME);
        let seen = ours.and_then(|o| o.strip_suffix(')')?.rsplit_once("(issue closed "));
        let new = Closed {
            at,
            issue_closed: seen.map(|(_, at)| at.to_owned()),
        };
        if self.archived.get(&key).is_none_or(|old| old.at <= at) {
            self.archived.insert(key, new);
        }
    }
}

/// The Architect's ledger: `$ARCHITECT_IL_DIR`, else `<root>/local/il`, with
/// the ledger's own `$DATG_STATE_DIR` and `$DATG_SESSION`.
pub(crate) fn paths(root: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<Paths, String> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let project = set("ARCHITECT_IL_DIR").map_or_else(|| root.join("local/il"), PathBuf::from);
    resolve(&Where {
        project,
        state_dir: set("DATG_STATE_DIR").map(PathBuf::from),
        env_session: set("DATG_SESSION"),
        ..Where::default()
    })
    .map_err(|e| format!("ledger: {e}"))
}

/// True when a task names what blocks it: `blocker` or `waiting_on`, or
/// `blocked by X`, `blocked on X` or `blocker: X` in its notes.
///
/// Test: `overdue_is_seven_days_or_thirty_with_a_named_blocker`, `a_blocker_needs_a_name`.
fn blocked(t: &Json) -> bool {
    let named = |s: &str| {
        let first = s.trim_start_matches([':', ' ']).split_whitespace().next();
        first.is_some_and(|w| {
            let w = w
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            !matches!(w.as_str(), "" | "none" | "no" | "nothing" | "na" | "n/a")
        })
    };
    let field = ["blocker", "waiting_on"];
    let notes = ["pulse", "progress_note", "remaining"];
    field.iter().any(|k| named(t.s(k)))
        || notes.iter().any(|k| {
            let low = t.s(k).to_lowercase();
            ["blocked by ", "blocked on ", "blocker:"].iter().any(|m| {
                low.split_once(m)
                    .is_some_and(|(before, after)| !before.ends_with("not ") && named(after))
            })
        })
}

fn task(t: &Json, aside: bool) -> Option<Task> {
    Some(Task {
        key: Key::from_title(t.s("title"))?,
        id: t.s("id").to_owned(),
        to: t.s("to").to_owned(),
        created: parse_ts(t.s("created")),
        blocked: blocked(t),
        aside,
    })
}

/// `archive.jsonl` and every `archive-*.jsonl` beside it.
fn archive_files(paths: &Paths) -> Result<Vec<PathBuf>, String> {
    let bad = |e: std::io::Error| format!("ledger: read {}: {e}", paths.dir.display());
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&paths.dir).map_err(bad)? {
        let entry = entry.map_err(bad)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "archive.jsonl" || (name.starts_with("archive-") && name.ends_with(".jsonl")) {
            out.push(entry.path());
        }
    }
    Ok(out)
}

/// Notes the archived tasks of `file`; lines above `v` never committed.
fn archived(file: &Path, v: i64, out: &mut Snapshot) -> Result<(), String> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("ledger: read {}: {e}", file.display()))?;
    for (i, line) in text.lines().enumerate() {
        let row = match Json::parse(line) {
            Ok(row) => row,
            // A torn line that may name a verify task cannot be passed over.
            Err(e) if line.contains("verify ") => {
                return Err(format!("ledger: {} line {}: {e}", file.display(), i + 1));
            }
            Err(_) => continue,
        };
        if row.i("cv").is_some_and(|cv| cv > v) {
            continue;
        }
        if let Some(t) = row.get("item") {
            out.closed(t, parse_ts(row.s("closed_at")));
        }
    }
    Ok(())
}

/// Every verify task, live and closed.
///
/// Why: a task missed here would be added twice.
/// What: reads the state, the parked file and the archives, then the state's
/// `v` again; a write in between (a task moving from one file to another)
/// starts the read over, three times at most.
/// Test: `an_unreadable_ledger_changes_nothing_and_alerts`.
///
/// # Errors
/// Any file that exists and cannot be read whole; a ledger that keeps moving.
pub(crate) fn read(paths: &Paths) -> Result<Snapshot, String> {
    let bad = |e: IlError| format!("ledger: {e}");
    for _ in 0..3 {
        let st = load_state(paths).map_err(bad)?;
        let v = st.i("v").unwrap_or(0);
        let mut snap = Snapshot::default();
        for t in st.arr("tasks") {
            if t.s("status") == "done" {
                snap.closed(t, None);
            } else if let Some(t) = task(t, false) {
                snap.live.push(t);
            }
        }
        for t in read_parked(paths, true).map_err(bad)? {
            // A stopped move leaves a task in both files.
            if let Some(t) = task(&t, true).filter(|t| !snap.live.iter().any(|l| l.id == t.id)) {
                snap.live.push(t);
            }
        }
        for file in archive_files(paths)? {
            archived(&file, v, &mut snap)?;
        }
        if load_state(paths).map_err(bad)?.i("v") == Some(v) {
            return Ok(snap);
        }
    }
    Err("ledger: it changed during three reads".to_owned())
}

fn ctx(clock: &dyn Clock) -> Ctx<'_> {
    Ctx {
        clock,
        env_session: String::new(),
        warnings: Vec::new(),
    }
}

/// The id of the active [`GOAL`], added when the ledger lacks it.
fn goal(ledger: &Ledger, clock: &dyn Clock) -> IlResult<String> {
    let st = load_state(&ledger.paths)?;
    let is_ours = |g: &&Json| g.s("title") == GOAL && g.s("status") == "active";
    if let Some(g) = st.arr("goals").iter().find(is_ours) {
        return Ok(g.s("id").to_owned());
    }
    let op = obj([
        ("op", "add".into()),
        ("kind", "G".into()),
        ("title", GOAL.into()),
        ("rank", GOAL_RANK.into()),
        (
            "finish",
            "standing: every merged issue has its check".into(),
        ),
    ]);
    let (events, _) = ledger.write_ops(&mut ctx(clock), &[op])?;
    Ok(events.first().map(|e| e.id.clone()).unwrap_or_default())
}

/// Adds one task per `(repo, number, owner)`.
///
/// Test: `planted_merged_issue_gets_one_task_and_one_alert`,
/// `a_backfill_of_180_issues_stays_inside_the_request_bound`,
/// `new_tasks_never_park_the_architects_own_work`.
///
/// # Errors
/// The first refused or failed write; the batches before it stay.
pub(crate) fn add(
    paths: &Paths,
    clock: &dyn Clock,
    rows: &[(String, u64, String)],
) -> IlResult<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let ledger = Ledger::new(paths.clone());
    let goal = goal(&ledger, clock)?;
    for batch in rows.chunks(BATCH) {
        let ops: Vec<Json> = batch
            .iter()
            .map(|(repo, n, to)| {
                obj([
                    ("op", "add".into()),
                    ("kind", "T".into()),
                    ("goal", goal.as_str().into()),
                    ("title", format!("verify {repo}#{n}").into()),
                    ("to", to.as_str().into()),
                    ("done_when", DONE_WHEN.into()),
                ])
            })
            .collect();
        let (_, st) = ledger.write_ops(&mut ctx(clock), &ops)?;
        let aside: Vec<String> = st
            .arr("tasks")
            .iter()
            .filter(|t| t.s("goal") == goal && t.s("status") == "parked")
            .filter(|t| t.arr("reminders").is_empty())
            .map(|t| t.s("id").to_owned())
            .collect();
        // No ids would mean every parked task.
        if !aside.is_empty() {
            ledger.park_archive(&ctx(clock), &aside, false)?;
        }
    }
    Ok(())
}

/// Closes `task`; the outcome links its issue and names the issue's own close
/// time `at`, so a later run can tell another close from this one.
///
/// Test: `full_evidence_clears_the_task`.
///
/// # Errors
/// A refused or failed write; the task then stays open.
pub(crate) fn close(paths: &Paths, clock: &dyn Clock, task: &Task, at: &str) -> IlResult<()> {
    let ledger = Ledger::new(paths.clone());
    if task.aside {
        ledger.park_restore(&ctx(clock), &task.id)?;
    }
    let outcome = format!(
        "{OUTCOME}https://github.com/{}/issues/{} (issue closed {at})",
        task.key.repo, task.key.n
    );
    let op = obj([
        ("op", "close".into()),
        ("id", task.id.as_str().into()),
        ("outcome", outcome.into()),
    ]);
    ledger.write_ops(&mut ctx(clock), &[op])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_come_from_verify_titles_only() {
        let key = |s| Key::from_title(s).map(|k| k.to_string());
        assert_eq!(key("verify A/b#7").as_deref(), Some("a/b#7"));
        assert_eq!(key("verify a/b#7: on the Mac").as_deref(), Some("a/b#7"));
        for no in [
            "verify b#7",
            "check a/b#7",
            "verify a/b#x",
            "verify the a/b#7",
        ] {
            assert_eq!(key(no), None, "{no}");
        }
    }

    #[test]
    fn a_blocker_needs_a_name() {
        let t = |k: &str, v: &str| blocked(&obj([(k, v.into())]));
        assert!(t("pulse", "waiting; blocked by #12"));
        assert!(t("remaining", "Blocker: release 2"));
        assert!(t("waiting_on", "owner"));
        for no in [
            "blocked by none",
            "blocker:",
            "not blocked by #1",
            "blocked",
        ] {
            assert!(!t("pulse", no), "{no}");
        }
    }
}
