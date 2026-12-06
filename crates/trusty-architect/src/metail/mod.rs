//! The System-maintenance ledger: a port of `meta_il.py` (#12294 W3e-3).
//!
//! Why: the meta routines are tasks under one Architect-only, lowest-rank
//! goal flagged `system: true` (IN0049), kept in a datg-format ledger of
//! their own (`local/meta/il`), so the ~50 standing tasks stay out of the
//! Architect's WIP cap, its state size bar and the dashboard board.
//! What: [`ensure`] creates the ledger (code `sys`), the goal `sys-G01` and
//! one task per registry entry (key `meta` = the M id) and refreshes each
//! task's title, `every` and `to`; [`tasks`] maps M id to task; [`update`]
//! writes the IL fields of [`FIELDS`]. The file is the datg `state.json`
//! shape, so `datg --project <dir> digest` reads it. Writes take the datg
//! lock (and reconcile the archive, as `datg_store.Locked` does) and replace
//! the file atomically; they bypass datg commit's size bar on purpose.
//! #12294: departures: the lock wait is bounded at [`LOCK_WAIT`] (the
//! script waits forever) and the clock is a parameter. A registry entry
//! without a field the script indexes is [`MetaError::Key`], as its `KeyError`.
//! Test: `metail_goldens_replay_against_the_port`, `tests/metail_ported.rs`.

use std::time::Duration;

use crate::Clock;
use crate::il::json::obj;
use crate::il::prune::reconcile_archive;
use crate::il::store::{atomic_write, load_state, lock, resolve};
use crate::il::{IlError, Json, Where};

/// The ledger code.
pub const CODE: &str = "sys";
/// The one goal every meta task sits under.
pub const GOAL: &str = "sys-G01";
/// The IL fields [`update`] may write.
pub const FIELDS: [&str; 7] = [
    "every",
    "next_due",
    "last_triggered",
    "last_ok",
    "misses",
    "alerted",
    "pending",
];
/// `datg_store.DEFAULT_BLOCK_AFTER`.
pub const DEFAULT_BLOCK_AFTER: &str = "2026-10-12T13:30Z";
/// `datg_store.PREFIXES`.
pub const PREFIXES: [&str; 4] = ["G", "D", "A", "T"];
/// How long a write waits for another writer's lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);

/// A failure of the meta ledger.
#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    /// The ledger could not be read, locked or written (`DatgError` / `OSError`).
    #[error(transparent)]
    Il(#[from] IlError),
    /// `KeyError` (its first argument): a missing registry field, a field
    /// [`update`] does not write, or an M id with no task.
    #[error("{0}")]
    Key(String),
    /// `ValueError` from `ids36.next_digits` on a bad `next` counter.
    #[error(transparent)]
    Ids(#[from] crate::ids36::Ids36Error),
}

impl MetaError {
    /// The Python exception class the script raises for this failure.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Il(IlError::Io { .. }) => "OSError",
            Self::Il(_) => "DatgError",
            Self::Key(_) => "KeyError",
            Self::Ids(_) => "ValueError",
        }
    }
}

/// `datg_store.now_iso()`: `%Y-%m-%dT%H:%MZ`.
pub fn now_iso(clock: &dyn Clock) -> String {
    let full = crate::ctxwatch::iso(clock.now_unix()).unwrap_or_default();
    format!("{}Z", full.get(..16).unwrap_or(&full))
}

/// `meta_registry.label(s)`: `every <every>` when the schedule has it, else `cron <cron>`.
///
/// # Errors
/// A schedule with neither key (`KeyError: 'cron'`).
pub fn label(schedule: &Json) -> Result<String, MetaError> {
    if let Some(v) = schedule.get("every") {
        return Ok(format!("every {}", v.py_str()));
    }
    Ok(format!("cron {}", key(schedule, "cron")?.py_str()))
}

/// `d[k]`, or the script's `KeyError`.
fn key<'a>(d: &'a Json, k: &str) -> Result<&'a Json, MetaError> {
    d.get(k).ok_or_else(|| MetaError::Key(k.to_owned()))
}

/// `_save`: bump `v`, stamp the session, write `state.json` compact with a newline.
fn save(w: &Where, st: &mut Json, clock: &dyn Clock) -> Result<(), MetaError> {
    let v = st.i("v").unwrap_or(0);
    st.set("v", Json::Int(v + 1));
    if st.get("session").is_none() {
        st.set("session", Json::Obj(Vec::new()));
    }
    let ses = st
        .get_mut("session")
        .ok_or_else(|| MetaError::Key("session".to_owned()))?;
    ses.set("written_at", now_iso(clock));
    // `int(time.time())`: truncation toward zero, as Python's int().
    ses.set("written_epoch", Json::Int(clock.now_unix().trunc() as i64));
    let paths = resolve(w)?;
    atomic_write(&paths.state, format!("{}\n", st.dump()).as_bytes(), false)?;
    Ok(())
}

/// `_load_or_new`: the state, or a fresh `sys` ledger when `state.json` is missing.
fn load_or_new(w: &Where) -> Result<Json, MetaError> {
    match load_state(&resolve(w)?) {
        Ok(st) => Ok(st),
        Err(e) if e.to_string().contains("missing") => {
            let next = Json::Obj(
                PREFIXES
                    .iter()
                    .map(|p| ((*p).to_owned(), "01".into()))
                    .collect(),
            );
            Ok(obj([
                ("code", CODE.into()),
                ("v", Json::Int(0)),
                (
                    "config",
                    obj([
                        ("block_after", DEFAULT_BLOCK_AFTER.into()),
                        ("wip_cap", Json::Int(999)),
                    ]),
                ),
                ("goals", Json::Arr(Vec::new())),
                ("items", Json::Arr(Vec::new())),
                ("tasks", Json::Arr(Vec::new())),
                ("next", next),
                ("session", Json::Obj(Vec::new())),
            ]))
        }
        Err(e) => Err(e.into()),
    }
}

/// `st["next"][p] = next_digits(st["next"][p])`, returning the old digits.
fn bump(st: &mut Json, p: &str) -> Result<String, MetaError> {
    let next = st
        .get_mut("next")
        .ok_or_else(|| MetaError::Key("next".to_owned()))?;
    let digits = key(next, p)?.py_str();
    next.set(p, crate::ids36::next_digits(&digits)?);
    Ok(digits)
}

/// `datg_store.Locked(project)`: the lock, then the archive reconciled.
fn locked(w: &Where) -> Result<crate::il::store::LockGuard, MetaError> {
    let paths = resolve(w)?;
    let guard = lock(&paths, LOCK_WAIT)?;
    reconcile_archive(&paths, false)?;
    Ok(guard)
}

/// Why: the registry is the source; the ledger holds one task per checked job.
/// What: `ensure(project, entries, now_iso)`: see the module doc; returns
/// the number of tasks created. An entry's title is `"<id> <title>"` cut to
/// 120 characters. Two entries with one id in a call create two tasks, as
/// the script's lookup is built before the loop.
/// Test: `metail_goldens_replay_against_the_port`, `test_due_triggers_architect_alert_and_sets_il_fields`.
///
/// # Errors
/// A ledger that does not load (other than missing), lock or write; a
/// registry entry without a field the script indexes.
pub fn ensure(
    w: &Where,
    entries: &[Json],
    now: &str,
    clock: &dyn Clock,
) -> Result<usize, MetaError> {
    let _held = locked(w)?;
    let mut st = load_or_new(w)?;
    if !st
        .arr("goals")
        .iter()
        .any(|g| g.get("id").and_then(Json::as_str) == Some(GOAL))
    {
        let goal = obj([
            ("id", GOAL.into()),
            ("rank", Json::Int(999)),
            ("title", "System maintenance".into()),
            ("system", Json::Bool(true)),
            (
                "finish",
                "standing: lowest rank, Architect only, hidden from the board".into(),
            ),
            ("status", "active".into()),
            ("maps", "".into()),
        ]);
        st.arr_or_insert("goals").push(goal);
        bump(&mut st, "G")?;
    }
    // `{t.get("meta"): t for t in st["tasks"]}`: the last task with a key wins.
    let mut by_meta: Vec<(Json, usize)> = Vec::new();
    for (i, t) in st.arr("tasks").iter().enumerate() {
        let k = t.get("meta").cloned().unwrap_or(Json::Null);
        match by_meta.iter_mut().find(|(m, _)| *m == k) {
            Some(slot) => slot.1 = i,
            None => by_meta.push((k, i)),
        }
    }
    let mut created = 0;
    for e in entries {
        let id = key(e, "id")?;
        let full = format!("{} {}", id.py_str(), key(e, "title")?.py_str());
        let title: String = full.chars().take(120).collect();
        let found = by_meta.iter().find(|(m, _)| m == id).map(|(_, i)| *i);
        let idx = match found {
            Some(i) => i,
            None => {
                let max_age = key(key(key(e, "check")?, "artifact")?, "max_age_h")?.py_str();
                let task = obj([
                    ("id", format!("{CODE}-T{}", bump(&mut st, "T")?).into()),
                    ("goal", GOAL.into()),
                    ("title", title.as_str().into()),
                    ("status", "open".into()),
                    ("to", key(e, "owner")?.clone()),
                    ("outcome", "".into()),
                    ("created", now.into()),
                    (
                        "done_when",
                        format!(
                            "output fresh within {max_age} h (registry.json {})",
                            id.py_str()
                        )
                        .into(),
                    ),
                    ("meta", id.clone()),
                    ("every", label(key(e, "schedule")?)?.into()),
                    ("next_due", Json::Null),
                    ("last_triggered", Json::Null),
                    ("last_ok", Json::Null),
                    ("misses", Json::Int(0)),
                ]);
                let tasks = st.arr_or_insert("tasks");
                tasks.push(task);
                created += 1;
                tasks.len() - 1
            }
        };
        let every = label(key(e, "schedule")?)?;
        let owner = key(e, "owner")?.clone();
        let t = st
            .arr_mut("tasks")
            .and_then(|v| v.get_mut(idx))
            .ok_or_else(|| MetaError::Key(format!("task {idx}")))?;
        t.set("title", title);
        t.set("every", every);
        t.set("to", owner);
    }
    save(w, &mut st, clock)?;
    Ok(created)
}

/// Why: the due check reads each job's IL fields by its M id.
/// What: `tasks(project)`: `(M id, task)` for every task with a truthy
/// `meta`, a later duplicate replacing the earlier in place; empty when the
/// ledger does not load.
/// Test: `metail_goldens_replay_against_the_port`.
pub fn tasks(w: &Where) -> Vec<(String, Json)> {
    let Ok(st) = resolve(w).and_then(|p| load_state(&p)) else {
        return Vec::new();
    };
    let mut out: Vec<(String, Json)> = Vec::new();
    for t in st.arr("tasks") {
        let Some(m) = t.get("meta").filter(|m| m.truthy()) else {
            continue;
        };
        let k = m.py_str();
        match out.iter_mut().find(|(id, _)| *id == k) {
            Some(slot) => slot.1 = t.clone(),
            None => out.push((k, t.clone())),
        }
    }
    out
}

/// Why: the due check records each run's outcome on the job's task.
/// What: `update(project, eid, **fields)`: sets `fields` on the first task
/// whose `meta` is `eid` and saves.
/// Test: `metail_goldens_replay_against_the_port`, `update_refuses_a_field_outside_fields`.
///
/// # Errors
/// A field outside [`FIELDS`] (nothing is read or written), a ledger that
/// does not load, lock or write, or no task for `eid`.
pub fn update(
    w: &Where,
    eid: &str,
    fields: &[(&str, Json)],
    clock: &dyn Clock,
) -> Result<(), MetaError> {
    let mut bad: Vec<&str> = fields
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !FIELDS.contains(k))
        .collect();
    if !bad.is_empty() {
        bad.sort_unstable();
        bad.dedup();
        let shown: Vec<String> = bad.iter().map(|k| crate::pystr::py_repr(k)).collect();
        return Err(MetaError::Key(format!(
            "not an IL meta field: [{}]",
            shown.join(", ")
        )));
    }
    let _held = locked(w)?;
    let mut st = load_state(&resolve(w)?)?;
    let idx = st
        .arr("tasks")
        .iter()
        .position(|t| t.get("meta").and_then(Json::as_str) == Some(eid));
    let Some(idx) = idx else {
        return Err(MetaError::Key(format!("no task for {eid}")));
    };
    if let Some(t) = st.arr_mut("tasks").and_then(|v| v.get_mut(idx)) {
        for (k, v) in fields {
            t.set(k, v.clone());
        }
    }
    save(w, &mut st, clock)
}
