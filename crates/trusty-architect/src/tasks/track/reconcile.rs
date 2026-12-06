//! `task_reconcile.py`: token budget versus actual per IL task.
//!
//! Why: the Architect estimates a budget per task and reads the actuals
//! from `tasks.db`; same inputs give the same numbers (no clock, model or
//! network in the reads).
//! What: [`open_ro`], [`actual`], [`unattributed`], [`reconcile`],
//! [`rollup`], [`models_label`], [`moved`] and [`plan_push`] read `tasks.db`
//! read-only through the host `sqlite3` (the crate links no SQLite, #9171
//! A1). The writers [`push`] and [`set_est`] write `pulse` ops to the trial
//! ledger `<shadow>/il` and the push times to
//! `<shadow>/task-reconcile-push.json` only (#12293); the push time is
//! recorded only after the ledger write succeeded.
//! Departure: an unreadable push-state file is an error (the script read it
//! as `{}`, which re-pushes every task); a non-number estimate or actual is
//! an error where the script raised `TypeError`.
//! Test: `reconcile_matches_python`, `reconcile_push_writes_only_the_shadow`,
//! `reconcile_push_state_corrupt_fails_closed`.
// #12293: W3d2 tasks part 2.

use std::collections::BTreeMap;
use std::path::Path;

use super::drive_io::{atomic_write, dumps, num, read_state};
use super::shadow::ShadowRoot;
use super::track_events::query;
use crate::Clock;
use crate::il::json::{Json, obj};
use crate::il::store::load_state as load_ledger;
use crate::il::{Ctx, Ledger, Paths};
use crate::poller::pyfmt::py_float_repr;

/// The model key of a message with none.
pub const UNKNOWN: &str = "unknown";
/// At most one push per task per this many seconds.
pub const PUSH_MIN_S: f64 = 300.0;
/// ... and only when in+out moved by this many tokens,
pub const PUSH_MIN_TOKENS: i64 = 1000;
/// ... or by this fraction of the last pushed in+out.
pub const PUSH_MIN_FRAC: f64 = 0.05;
const SUMS: &str = "count(*), coalesce(sum(in_tokens + cache_write),0), coalesce(sum(out_tokens),0), coalesce(sum(cache_read),0)";
const ACTIVE: [&str; 2] = ["open", "running"];

/// One model's sums.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sums {
    /// Messages.
    pub n: i64,
    /// `in_tokens + cache_write`.
    pub input: i64,
    /// `out_tokens`.
    pub output: i64,
    /// `cache_read`.
    pub cache_read: i64,
}

/// `{model: sums}` in `ORDER BY model` order.
pub type ByModel = Vec<(String, Sums)>;

/// One task's actuals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Actual {
    /// The totals.
    pub total: Sums,
    /// Per model.
    pub by_model: ByModel,
}

/// `open_ro(path)`: `Ok(false)` when the database is absent or its `msgs`
/// table has no `model` column yet.
///
/// # Errors
/// `sqlite3` failed on an existing file.
pub fn open_ro(db: &Path) -> Result<bool, String> {
    if !db.exists() {
        return Ok(false);
    }
    let rows = query(db, "PRAGMA table_info(msgs);")?;
    Ok(rows
        .iter()
        .any(|r| r.get(1).map(String::as_str) == Some("model")))
}

fn int(s: Option<&String>) -> Result<i64, String> {
    s.and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("sqlite3: not an integer: {s:?}"))
}

/// `_by_model(rows)`: a `NULL` or empty model reads as [`UNKNOWN`]; a later
/// row of the same key replaces the earlier one in its place.
fn by_model(db: &Path, where_sql: &str) -> Result<ByModel, String> {
    let sql = format!(
        "SELECT quote(model), {SUMS} FROM msgs WHERE {where_sql} GROUP BY model ORDER BY model;"
    );
    let mut out: ByModel = Vec::new();
    for r in query(db, &sql)? {
        let m = r.first().map(String::as_str).unwrap_or("NULL");
        let key = if m == "NULL" || m == "''" {
            UNKNOWN.to_owned()
        } else {
            unquote(m)
        };
        let s = Sums {
            n: int(r.get(1))?,
            input: int(r.get(2))?,
            output: int(r.get(3))?,
            cache_read: int(r.get(4))?,
        };
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = s,
            None => out.push((key, s)),
        }
    }
    Ok(out)
}

/// A `quote()`d SQL text literal back to its text.
fn unquote(q: &str) -> String {
    q.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map_or_else(|| q.to_owned(), |s| s.replace("''", "'"))
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `actual(conn, tid)`: zeros when the task has no messages.
///
/// # Errors
/// `sqlite3` failed.
pub fn actual(db: &Path, tid: &str) -> Result<Actual, String> {
    let bm = by_model(db, &format!("col={0} OR task_id={0}", lit(tid)))?;
    let mut total = Sums::default();
    for (_, s) in &bm {
        total.n += s.n;
        total.input += s.input;
        total.output += s.output;
        total.cache_read += s.cache_read;
    }
    Ok(Actual {
        total,
        by_model: bm,
    })
}

/// `unattributed(conn)`: messages with `col IS NULL`, by model.
///
/// # Errors
/// `sqlite3` failed.
pub fn unattributed(db: &Path) -> Result<ByModel, String> {
    by_model(db, "col IS NULL")
}

/// `_by_model` as the JSON the script prints.
pub fn by_model_json(bm: &ByModel) -> Json {
    Json::Obj(
        bm.iter()
            .map(|(m, s)| {
                (
                    m.clone(),
                    obj([
                        ("n", Json::Int(s.n)),
                        ("in", Json::Int(s.input)),
                        ("out", Json::Int(s.output)),
                        ("cache_read", Json::Int(s.cache_read)),
                    ]),
                )
            })
            .collect(),
    )
}

/// `round(x, 2)`.
fn round2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

/// `ratio(act, est)`: `None` for a falsy estimate.
fn ratio(act: i64, est: Option<&Json>) -> Result<Option<f64>, String> {
    match est.filter(|e| e.truthy()) {
        None => Ok(None),
        Some(e) => num(e)
            .map(|e| Some(round2(act as f64 / e)))
            .ok_or_else(|| format!("TypeError: estimate is {}", e.dump())),
    }
}

fn float(x: Option<f64>) -> Json {
    x.map_or(Json::Null, Json::Float)
}

/// Why: budget versus actual for one IL task.
/// What: `reconcile(conn, task)`: the estimate, the actuals by model and the
/// in/out ratios, keyed as the script prints them.
/// Test: `reconcile_matches_python`.
///
/// # Errors
/// `sqlite3` failed, or an estimate is not a number.
pub fn reconcile(db: &Path, task: &Json) -> Result<Json, String> {
    let a = actual(db, task.s("id"))?;
    let (ei, eo) = (task.get("est_in"), task.get("est_out"));
    Ok(obj([
        ("task", task.get("id").cloned().unwrap_or(Json::Null)),
        ("goal", task.get("goal").cloned().unwrap_or(Json::Null)),
        ("est_in", ei.cloned().unwrap_or(Json::Null)),
        ("est_out", eo.cloned().unwrap_or(Json::Null)),
        ("n", Json::Int(a.total.n)),
        ("in", Json::Int(a.total.input)),
        ("out", Json::Int(a.total.output)),
        ("cache_read", Json::Int(a.total.cache_read)),
        ("by_model", by_model_json(&a.by_model)),
        ("ratio_in", float(ratio(a.total.input, ei)?)),
        ("ratio_out", float(ratio(a.total.output, eo)?)),
    ]))
}

/// `_k(n)`: `12k` from 1000 up (half to even), else the number.
pub fn k(n: i64) -> String {
    if n >= 1000 {
        format!("{}k", (n as f64 / 1000.0).round_ties_even() as i64)
    } else {
        n.to_string()
    }
}

/// `models_label(by_model)`: `opus-4-7 12k, sonnet-5 3k`, heaviest first, 120 characters.
pub fn models_label(bm: &ByModel) -> String {
    let mut parts: Vec<&(String, Sums)> = bm.iter().collect();
    parts.sort_by(|a, b| (-(a.1.input + a.1.output), &a.0).cmp(&(-(b.1.input + b.1.output), &b.0)));
    parts
        .iter()
        .map(|(m, s)| format!("{} {}", m.replace("claude-", ""), k(s.input + s.output)))
        .collect::<Vec<_>>()
        .join(", ")
        .chars()
        .take(120)
        .collect()
}

/// `statistics.median` of a non-empty list.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[derive(Default)]
struct Acc {
    input: Vec<f64>,
    output: Vec<f64>,
    r_in: Vec<f64>,
    r_out: Vec<f64>,
}

/// Why: the forecast input: what a task of this goal on this model costs.
/// What: `rollup(conn, tasks)`: per `(goal or "-", model)`, sorted, the task
/// count, the median actual in/out, the median actual/estimate ratios over
/// single-model tasks with an estimate, and how many had one.
/// Test: `reconcile_matches_python`.
///
/// # Errors
/// `sqlite3` failed, or an estimate is not a number.
pub fn rollup(db: &Path, tasks: &[Json]) -> Result<Vec<Json>, String> {
    let mut per: BTreeMap<(String, String), Acc> = BTreeMap::new();
    for t in tasks {
        let a = actual(db, t.s("id"))?;
        let goal = t
            .get("goal")
            .filter(|g| g.truthy())
            .map_or_else(|| "-".to_owned(), Json::py_str);
        let single = a.by_model.len() == 1;
        for (model, v) in &a.by_model {
            let e = per.entry((goal.clone(), model.clone())).or_default();
            e.input.push(v.input as f64);
            e.output.push(v.output as f64);
            if single {
                if let Some(r) = ratio(v.input, t.get("est_in"))? {
                    e.r_in.push(r);
                }
                if let Some(r) = ratio(v.output, t.get("est_out"))? {
                    e.r_out.push(r);
                }
            }
        }
    }
    let med = |xs: &[f64]| (!xs.is_empty()).then(|| round2(median(xs.to_vec())));
    Ok(per
        .into_iter()
        .map(|((g, m), e)| {
            let with = if e.r_in.is_empty() {
                e.r_out.len()
            } else {
                e.r_in.len()
            };
            obj([
                ("goal", g.into()),
                ("model", m.into()),
                ("tasks", Json::Int(e.input.len() as i64)),
                (
                    "median_in",
                    Json::Int(median(e.input.clone()).trunc() as i64),
                ),
                (
                    "median_out",
                    Json::Int(median(e.output.clone()).trunc() as i64),
                ),
                ("median_ratio_in", float(med(&e.r_in))),
                ("median_ratio_out", float(med(&e.r_out))),
                ("with_estimate", Json::Int(with as i64)),
            ])
        })
        .collect())
}

/// The `rollup` text line: `<goal> <model>: N tasks, median in .. out .., ratio in .. out ..`.
pub fn rollup_line(r: &Json) -> String {
    let ratio = |k: &str| match r.get(k) {
        Some(Json::Float(f)) => py_float_repr(*f),
        _ => "None".to_owned(),
    };
    format!(
        "{} {}: {} tasks, median in {} out {}, ratio in {} out {}",
        r.s("goal"),
        r.s("model"),
        r.i("tasks").unwrap_or(0),
        k(r.i("median_in").unwrap_or(0)),
        k(r.i("median_out").unwrap_or(0)),
        ratio("median_ratio_in"),
        ratio("median_ratio_out")
    )
}

/// `moved(t, want)`: unset actuals, or a move of at least
/// [`PUSH_MIN_TOKENS`] or [`PUSH_MIN_FRAC`] of the stored in+out.
///
/// # Errors
/// A stored actual that is not a number.
pub fn moved(t: &Json, want_in: i64, want_out: i64) -> Result<bool, String> {
    let (Some(ai), Some(ao)) = (t.opt("act_in"), t.opt("act_out")) else {
        return Ok(true);
    };
    let n = |v: &Json| num(v).ok_or_else(|| format!("TypeError: actual is {}", v.dump()));
    let old = n(ai)? + n(ao)?;
    let d = ((want_in + want_out) as f64 - old).abs();
    Ok(d >= PUSH_MIN_TOKENS as f64 || (d > 0.0 && d >= PUSH_MIN_FRAC * old))
}

/// One planned push: `(task id, act_in, act_out, act_models)`.
pub type Push = (String, i64, i64, String);

/// Why: at most one IL commit per task per 5 minutes, only for a real move.
/// What: `plan_push(conn, tasks, last, now)`; `last` is `{task id: time of
/// its last push}`. A task with no messages is skipped.
/// Test: `reconcile_matches_python`.
///
/// # Errors
/// `sqlite3` failed, a stored actual or a `last` time is not a number.
pub fn plan_push(db: &Path, tasks: &[Json], last: &Json, now: f64) -> Result<Vec<Push>, String> {
    let mut out = Vec::new();
    for t in tasks {
        let tid = t.s("id");
        let a = actual(db, tid)?;
        let prev = match last.get(tid) {
            None => 0.0,
            Some(v) => num(v).ok_or_else(|| format!("TypeError: push time is {}", v.dump()))?,
        };
        if a.total.n == 0 || now - prev < PUSH_MIN_S {
            continue;
        }
        if moved(t, a.total.input, a.total.output)? {
            out.push((
                tid.to_owned(),
                a.total.input,
                a.total.output,
                models_label(&a.by_model),
            ));
        }
    }
    Ok(out)
}

fn datg_err(e: &crate::il::IlError) -> String {
    format!("DatgError: {e}")
}

fn write_pulses(il: &Paths, ops: &[Json], clock: &dyn Clock) -> Result<(), String> {
    let ledger = Ledger::new(il.clone());
    let mut ctx = Ctx {
        clock,
        env_session: String::new(),
        warnings: Vec::new(),
    };
    ledger
        .write_ops(&mut ctx, ops)
        .map(|_| ())
        .map_err(|e| datg_err(&e))
}

/// The live (`open`/`running`) tasks of the trial ledger.
///
/// # Errors
/// The ledger does not load.
pub fn live_tasks(shadow: &ShadowRoot) -> Result<Vec<Json>, String> {
    live_tasks_at(&Paths::at(shadow.progress_il()))
}

/// The live (`open`/`running`) tasks of the ledger at `il` (#12294: the sync's live IL).
///
/// # Errors
/// The ledger does not load.
pub fn live_tasks_at(il: &Paths) -> Result<Vec<Json>, String> {
    let st = load_ledger(il).map_err(|e| datg_err(&e))?;
    Ok(st
        .arr("tasks")
        .iter()
        .filter(|t| ACTIVE.contains(&t.s("status")))
        .cloned()
        .collect())
}

/// Why: the digest and the dashboard show the actuals from the ledger.
/// What: `push(il_project, conn, dry)` on the trial store: plans over the
/// trial ledger's live tasks, writes one `pulse` op per task (values as
/// strings) in one commit, then records each push time. Dry: plans only.
/// Test: `reconcile_push_writes_only_the_shadow`, `reconcile_push_state_corrupt_fails_closed`.
///
/// # Errors
/// The state, the ledger, `sqlite3` or a write failed; the push time is
/// not recorded for a failed ledger write.
pub fn push(
    shadow: &ShadowRoot,
    db: &Path,
    dry: bool,
    clock: &dyn Clock,
) -> Result<Vec<Push>, String> {
    push_at(
        &Paths::at(shadow.progress_il()),
        &shadow.reconcile_push_state(),
        db,
        dry,
        clock,
    )
}

/// Why: `il_dashboard_sync` pushes onto the live IL, the trial store onto its own (#12294 W3e-3).
/// What: [`push`] on the ledger at `il` with the push times in `state`.
/// Test: `test_sync_reports_a_failed_token_push_and_carries_on`, `reconcile_push_writes_only_the_shadow`.
///
/// # Errors
/// As [`push`].
pub fn push_at(
    il: &Paths,
    state: &Path,
    db: &Path,
    dry: bool,
    clock: &dyn Clock,
) -> Result<Vec<Push>, String> {
    let now = clock.now_unix();
    // #12293: a corrupt push state fails closed: reading it as {} re-pushes every task.
    let mut last = read_state(state)?.unwrap_or(Json::Obj(Vec::new()));
    if !matches!(last, Json::Obj(_)) {
        return Err("task-reconcile-push.json is not an object".to_owned());
    }
    let plan = plan_push(db, &live_tasks_at(il)?, &last, now)?;
    if plan.is_empty() || dry {
        return Ok(plan);
    }
    let ops: Vec<Json> = plan
        .iter()
        .map(|(tid, ai, ao, m)| {
            obj([
                ("op", "pulse".into()),
                ("id", tid.as_str().into()),
                ("act_in", ai.to_string().into()),
                ("act_out", ao.to_string().into()),
                ("act_models", m.as_str().into()),
            ])
        })
        .collect();
    write_pulses(il, &ops, clock)?;
    for (tid, ..) in &plan {
        last.set(tid, Json::Float(now));
    }
    atomic_write(state, &dumps(&last))?;
    Ok(plan)
}

/// `set_est(il_project, tid, est_in, est_out)` on the trial ledger.
///
/// # Errors
/// The ledger write failed.
pub fn set_est(
    shadow: &ShadowRoot,
    tid: &str,
    est_in: i64,
    est_out: i64,
    clock: &dyn Clock,
) -> Result<(), String> {
    let op = obj([
        ("op", "pulse".into()),
        ("id", tid.into()),
        ("est_in", est_in.to_string().into()),
        ("est_out", est_out.to_string().into()),
    ]);
    write_pulses(&Paths::at(shadow.progress_il()), &[op], clock)
}
