//! `task_progress.run` on the points rule (freeze 2b2096bf06): one pass over
//! the live IL tasks.
//!
//! Why: a task's figure must come from its own recorded evidence, the same
//! way every time (#12294), and the poller runs the pass every minute.
//! What: [`run`] (Python lines 195-229) and [`report`], the lines the
//! script's `main` prints (lines 254-260). The ledger is the trial ledger
//! `<shadow>/il` and the state `<shadow>/task-progress.json`, so nothing
//! reaches the live ledger before the poller flip (#12292 item 3); the
//! events database and the dashboard root are read only. `main` and the
//! would-be `il_dashboard_sync` arguments are the `task-progress` verb
//! (#12294 C1b); no sync starts in the shadow phase.
//! Test: `progress_run_goldens_replay_against_the_port`,
//! `progress_run_report_matches_main`, `progress_run_fails_closed_on_a_bad_source`
//! (tests/tasks_track_progress_run.rs).
// #12294: C1, the step rule (`seen` ids, git/inbox/ilio/tx sources) is retired.
// #12294: stated deviation — an unreadable tasks.db fails the run (no figure, no cursor) where the script read "no events"; a read failure must not move figures as if a task had no evidence.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::pm_event::pm_held;
use super::points::{PointsError, Progress, compute};
use super::progress_inputs::{
    cursor_of, is_live, iso, iso_epoch, load_state, load_ticks, pm_figures, py_type, save_state,
};
use super::shadow::ShadowRoot;
use super::track_events::try_task_events;
use crate::Clock;
use crate::il::json::{Json, obj};
use crate::il::store::load_state as load_ledger;
use crate::il::{Ctx, IlError, Ledger, Paths};

/// A failure where the script raises; `main` prints `task_progress: <this>`
/// and exits 0.
#[derive(Debug, thiserror::Error)]
pub enum ProgressRunError {
    /// The ledger refused a read or write (`datg.DatgError`).
    #[error("DatgError: {0}")]
    Datg(String),
    /// A file step failed.
    #[error("OSError: {0}")]
    Os(String),
    /// `<type>.<attr>` on a value of the wrong type.
    #[error("AttributeError: '{0}' object has no attribute '{1}'")]
    Attribute(&'static str, &'static str),
    /// A `TypeError` the script raises.
    #[error("TypeError: {0}")]
    Type(String),
    /// A `ValueError` the script raises: an epoch `_iso` cannot format.
    #[error("ValueError: {0}")]
    Value(String),
    /// A live task with no `id`.
    #[error("KeyError: 'id'")]
    NoId,
    /// A figure outside `i64` (the script's integers do not overflow).
    #[error("OverflowError: {0}")]
    Points(#[from] PointsError),
    /// `pm_held` raised.
    #[error("{0}")]
    Pm(String),
    /// `tasks.db` could not be read (#12294, stated deviation: the script
    /// read it as no events). The cause is on one line.
    #[error("tasks.db unreadable: {0}")]
    TasksDbUnreadable(String),
}

impl ProgressRunError {
    /// [`Self::TasksDbUnreadable`] with the cause folded onto one line.
    fn unreadable(cause: String) -> Self {
        Self::TasksDbUnreadable(cause.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

impl From<IlError> for ProgressRunError {
    fn from(e: IlError) -> Self {
        match e {
            IlError::Io { .. } => Self::Os(e.to_string()),
            _ => Self::Datg(e.to_string()),
        }
    }
}

/// The paths a run reads and never writes.
#[derive(Debug, Clone)]
pub struct Inputs {
    /// `tasks.db`, read for the `events` table.
    pub tasks_db: PathBuf,
    /// The dashboard root: `items/` and `step_progress/`.
    pub dashboard_root: PathBuf,
}

/// The script's `run` arguments other than the paths and `now`.
#[derive(Debug, Clone, Default)]
pub struct RunArgs {
    /// `dry`: compute every live task, write nothing, ignore the cursor.
    pub dry: bool,
    /// `only`: compute this one task, ignore the cursor.
    pub only: Option<String>,
    /// `override_pm`: move a task even when its dashboard item holds a newer PM figure.
    pub override_pm: bool,
}

/// One result row: `(old pct, new pct, info)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    /// The ledger's `pct` as stored (`Json::Null` when absent).
    pub old: Json,
    /// The new figure.
    pub new: i64,
    /// The points-rule figure.
    pub info: Progress,
}

/// `run`'s `(results, skipped)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunResult {
    /// By task id: the tasks whose figure or progress time changed (every
    /// task with points in a dry run).
    pub results: BTreeMap<String, Moved>,
    /// A full run found its cursor unchanged and did nothing.
    pub skipped: bool,
}

/// Python `old != new` for a stored `pct` against an int.
fn differs(old: &Json, new: i64) -> bool {
    match old {
        Json::Int(n) => *n != new,
        Json::Float(f) => *f != new as f64,
        Json::Bool(b) => i64::from(*b) != new,
        _ => true,
    }
}

/// `t["id"]`.
fn id_of(t: &Json) -> Result<String, ProgressRunError> {
    t.get("id").map(Json::py_str).ok_or(ProgressRunError::NoId)
}

/// `(done_when or "").strip()`'s argument: a non-string raises.
fn done_when(t: &Json) -> Result<&str, ProgressRunError> {
    match t.get("done_when").filter(|v| v.truthy()) {
        None => Ok(""),
        Some(Json::Str(s)) => Ok(s),
        Some(other) => Err(ProgressRunError::Attribute(py_type(other), "strip")),
    }
}

/// Why: the poller's pass, and the backfill preview (`dry`).
/// What: Python `run` (lines 195-229). The live tasks (`open`/`running`, or
/// only `args.only`); a full run (no `only`, not dry) returns `skipped` at
/// once when [`cursor_of`] equals the saved cursor. Per task with points,
/// unless [`pm_held`] keeps the PM's figure (`override_pm` skips that check):
/// a result when the figure or the activity time moved (always in a dry
/// run), and one `pulse` op (`pct` as text, `progress_at` now when the figure
/// changed, else the activity time). Not dry: the ops through
/// [`Ledger::write_ops`], then the state saved after a full run.
/// Test: `progress_run_goldens_replay_against_the_port`,
/// `progress_run_fails_closed_on_a_bad_source`.
///
/// # Errors
/// [`ProgressRunError`] where the script raises: the ledger, a malformed
/// ticks item or state file, an event time `_iso` cannot format, the state
/// write. Also
/// [`ProgressRunError::TasksDbUnreadable`], before any write, where the
/// script read an unreadable `tasks.db` as no events (#12294).
pub fn run(
    shadow: &ShadowRoot,
    inputs: &Inputs,
    args: &RunArgs,
    clock: &dyn Clock,
    env_session: &str,
) -> Result<RunResult, ProgressRunError> {
    let now = clock.now_unix();
    let root = &inputs.dashboard_root;
    let ledger = Ledger::new(Paths::at(shadow.progress_il()));
    let dst = load_ledger(&ledger.paths)?;
    let mut live: Vec<(String, &Json)> = Vec::new();
    for t in dst.arr("tasks") {
        if !is_live(t.get("status")) {
            continue;
        }
        let id = id_of(t)?;
        if args.only.as_ref().is_none_or(|o| *o == id) {
            live.push((id, t));
        }
    }
    let mut cur = None;
    if args.only.is_none() && !args.dry {
        let pairs: Vec<(String, Json)> = live
            .iter()
            .map(|(id, t)| {
                (
                    id.clone(),
                    t.get("done_when").cloned().unwrap_or(Json::Null),
                )
            })
            .collect();
        let c = cursor_of(&inputs.tasks_db, root, &pairs).map_err(ProgressRunError::unreadable)?;
        let st = load_state(&shadow.progress_state());
        if !matches!(st, Json::Obj(_)) {
            return Err(ProgressRunError::Attribute(py_type(&st), "get"));
        }
        if st.get("cursor").and_then(Json::as_str) == Some(c.as_str()) {
            return Ok(RunResult {
                results: BTreeMap::new(),
                skipped: true,
            });
        }
        cur = Some(c);
    }
    let ids: Vec<String> = live.iter().map(|(id, _)| id.clone()).collect();
    // #12294: stated deviation, fail closed before any write.
    let evs = try_task_events(&inputs.tasks_db, &ids).map_err(ProgressRunError::unreadable)?;
    let figures = if args.override_pm {
        BTreeMap::new()
    } else {
        pm_figures(root)
    };
    let (mut res, mut ops) = (BTreeMap::new(), Vec::new());
    for (id, t) in &live {
        let ticks = load_ticks(root, id)?;
        let events = evs.get(id).map_or(&[][..], Vec::as_slice);
        let Some(info) = compute(done_when(t)?, events, &ticks)? else {
            continue;
        };
        let since = iso_epoch(t.get("progress_at"));
        let fig = figures.get(id).unwrap_or(&Json::Null);
        if pm_held(fig, since, Some(&Json::Int(info.pct)))
            .map_err(|e| ProgressRunError::Pm(e.to_string()))?
        {
            continue;
        }
        let old = t.get("pct").cloned().unwrap_or(Json::Null);
        let have_at = since.unwrap_or(0.0);
        let changed = differs(&old, info.pct);
        let moved = changed || info.last_activity > have_at;
        if moved {
            // #12294: an epoch the script cannot format fails the run before any write.
            let at = iso(if changed { now } else { info.last_activity })?;
            ops.push(obj([
                ("op", "pulse".into()),
                ("id", id.as_str().into()),
                ("pct", info.pct.to_string().as_str().into()),
                ("progress_at", at.as_str().into()),
            ]));
        }
        if moved || args.dry {
            let new = info.pct;
            res.insert(id.clone(), Moved { old, new, info });
        }
    }
    if !args.dry {
        if !ops.is_empty() {
            let mut ctx = Ctx {
                clock,
                env_session: env_session.to_owned(),
                warnings: Vec::new(),
            };
            ledger.write_ops(&mut ctx, &ops)?;
        }
        if let Some(cur) = cur {
            save_state(shadow, &cur, now)?;
        }
    }
    Ok(RunResult {
        results: res,
        skipped: false,
    })
}

/// Why: the poller log and the backfill preview read these lines.
/// What: `main`'s stdout after a successful `run` (lines 254-260): nothing
/// when skipped; else `id: old -> new (met m/n[, moving])` per result in id
/// order (`-` for no old figure), and in a dry run the summary
/// `task_progress (dry-run): tasks=N would_change=M`.
/// Test: `progress_run_report_matches_main`.
pub fn report(res: &RunResult, dry: bool) -> String {
    if res.skipped {
        return String::new();
    }
    let mut out = String::new();
    for (tid, m) in &res.results {
        let old = match &m.old {
            Json::Null => "-".to_owned(),
            v => v.py_str(),
        };
        let moving = if m.info.moving != 0 { ", moving" } else { "" };
        out.push_str(&format!(
            "{tid}: {old} -> {} (met {}/{}{moving})\n",
            m.new, m.info.met, m.info.n
        ));
    }
    if dry {
        let diff = res
            .results
            .values()
            .filter(|m| differs(&m.old, m.new))
            .count();
        out.push_str(&format!(
            "task_progress (dry-run): tasks={} would_change={diff}\n",
            res.results.len()
        ));
    }
    out
}
