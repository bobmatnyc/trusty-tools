//! `id_headroom.py` at the 2b2096bf06 freeze: is a dashboard id prefix running out of free ids? (#12294)
//!
//! Why: on 2026-12-04 the `D` ids ran out (0 free of 1,155) and new decision
//! items were refused. The scheduler's `ids_headroom` artifact (job M09)
//! must fail while a prefix is low, never pass on an unrelated file's age.
//! What: [`rows`] is `check(root, now)` over a store snapshot: per prefix of
//! the retire pass, `free` now and `after` (free plus what `retire` would
//! free, from the pure [`retire_plan`]). A prefix fails under
//! [`HARD_MARGIN`] free now or under the 289 floor after retire.
//! [`verdict`] opens the store at a root and answers `(ok, detail)`; an
//! unreadable store is a failure, never a pass. Read-only: it never retires,
//! deletes or writes. [`poll`] is the script's `poll` (#12294 C4a, goldens
//! re-recorded at freeze 052219389e): the `ids_low` alerts.
//! Test: `headroom_verdict_matches_the_freeze_goldens`,
//! `headroom_poll_matches_the_freeze_goldens`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::FakeClock;
use crate::dashboard::pyderive::PySnap;
use crate::dashboard::pyderive::ids::{KEEP_FREE, free_count};
use crate::dashboard::pyids::{At, Plan, retire_plan, snapshot};
use crate::dashboard::store::py::{Options, PyStore, PyStoreError};

/// A prefix with fewer free ids than this now fails (`HARD_MARGIN`).
pub const HARD_MARGIN: i64 = 100;
/// The step the detail asks for (`COMMAND`).
pub const COMMAND: &str = "python3 scripts/dashboard_ids.py retire --apply";

/// One prefix of `check()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The id prefix letter.
    pub prefix: String,
    /// Ids free now.
    pub free: i64,
    /// Ids free after the retire pass.
    pub after: i64,
    /// `free < HARD_MARGIN`.
    pub below_margin: bool,
    /// `after < KEEP_FREE`.
    pub below_floor: bool,
}

/// `check(root, now)` over `snap`: one [`Row`] per prefix, in the retire pass's order.
pub(crate) fn rows(snap: &PySnap, now: f64) -> Vec<Row> {
    retire_plan(snap, At { unix: now }, &Plan::default())
        .into_iter()
        .map(|(prefix, planned)| {
            let free = free_count(snap, &prefix);
            let after = free + planned.len() as i64;
            Row {
                below_margin: free < HARD_MARGIN,
                below_floor: after < KEEP_FREE,
                prefix,
                free,
                after,
            }
        })
        .collect()
}

/// `describe(r)`: `P: N free now (why)`.
fn describe(r: &Row) -> String {
    let mut why = Vec::new();
    if r.below_margin {
        why.push(format!("under the hard margin {HARD_MARGIN}"));
    }
    if r.below_floor {
        why.push(format!(
            "{} free after retire, under the {KEEP_FREE} floor",
            r.after
        ));
    }
    format!("{}: {} free now ({})", r.prefix, r.free, why.join("; "))
}

/// `verdict` given `check()`'s rows or the line of the exception it raised.
///
/// Why: `meta_registry` reads the artifact as fresh only when every prefix
/// clears both tests; an unreadable store must not read as a pass.
/// What: `Err(line)` is `(false, "id headroom unreadable: <line>")`; failing
/// rows are `(false, "<describe>; ... . Run: <COMMAND>")`; else `(true, ...)`.
/// Test: `headroom_verdict_matches_the_freeze_goldens`.
pub fn verdict_of(checked: Result<Vec<Row>, String>) -> (bool, String) {
    let rows = match checked {
        Ok(rows) => rows,
        Err(line) => return (false, format!("id headroom unreadable: {line}")),
    };
    let bad: Vec<String> = rows
        .iter()
        .filter(|r| r.below_margin || r.below_floor)
        .map(describe)
        .collect();
    if bad.is_empty() {
        return (
            true,
            format!("every id prefix has {HARD_MARGIN}+ free now and {KEEP_FREE}+ after retire"),
        );
    }
    (false, format!("{}. Run: {COMMAND}", bad.join("; ")))
}

/// `check(root, now)`: the rows of the store at `store_root`, or the
/// `Class: message` line of the store error.
fn check(
    store_root: &Path,
    schema_dir: PathBuf,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
) -> Result<Vec<Row>, String> {
    let line = |e: PyStoreError| format!("{}: {e}", e.class());
    let cwd = store_root.parent().unwrap_or(Path::new("/"));
    let clock = Arc::new(FakeClock::new(now));
    PyStore::new(
        &store_root.to_string_lossy(),
        Options::default(),
        env,
        cwd,
        schema_dir,
        clock,
    )
    .and_then(|store| snapshot(&store))
    .map(|snap| rows(&snap, now))
    .map_err(line)
}

/// `id_headroom.poll(now, make_alert)`: one `ids_low` alert per prefix under
/// [`HARD_MARGIN`] free ids now (#12294 C4a).
///
/// Why: the `ids_low` alarm must come from the Rust poller before the Python
/// one is deleted; `alert_triage` wakes on it.
/// What: [`check`] at `now` (the script reads the wall clock, the poll's `now`
/// in practice); per row with `below_margin`, alert kind `ids_low`,
/// fingerprint the prefix. No state, no write; `fleet-poll.py`'s `dedup()`
/// keeps a repeat silent. Unwired until the poller cutover (#12301).
/// Test: `headroom_poll_matches_the_freeze_goldens`.
///
/// # Errors
/// The store error's `Class: message` line, which `fleet-poll.py` logs as
/// `id_headroom ERROR <line>` and raises nothing for.
pub fn poll(
    store_root: &Path,
    schema_dir: PathBuf,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
) -> Result<Vec<crate::classify::Alert>, String> {
    Ok(check(store_root, schema_dir, env, now)?
        .into_iter()
        .filter(|r| r.below_margin)
        .map(|r| {
            let detail = format!(
                "id prefix {} has {} free ids (hard margin {HARD_MARGIN}, floor {KEEP_FREE}); {} free after retire. Run: {COMMAND}",
                r.prefix, r.free, r.after
            );
            crate::classify::alert(IDS_LOW, &r.prefix, &detail, "", "", now)
        })
        .collect())
}

/// The alert kind of [`poll`].
pub const IDS_LOW: &str = "ids_low";

/// `verdict(root, now)`: `(ok, detail)` for the store at `store_root`.
///
/// Why: the scheduler's `ids_headroom` check (`meta_registry.freshness`).
/// What: opens `ds.Store(root)` (format and schema mode from `env`, as the
/// script's environment), snapshots the id collections and runs
/// [`verdict_of`]; any store error is the unreadable failure.
/// Test: `headroom_verdict_matches_the_freeze_goldens`.
pub fn verdict(
    store_root: &Path,
    schema_dir: PathBuf,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
) -> (bool, String) {
    verdict_of(check(store_root, schema_dir, env, now))
}
