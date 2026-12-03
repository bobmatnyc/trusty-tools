//! `task_progress.run`: one progress pass, and its state file.
//!
//! Why: the poller moves every open IL task's percent once a minute from its
//! tagged output (aq-T79); the pass must count each event once across runs.
//! What: [`load_state`] / [`save_state`] (`task-progress.json`: `last_run`
//! and the `seen` event ids), and [`run`]: the live tasks of the ledger, the
//! events of [`Sources`] since the last run minus an hour, [`apply_events`],
//! then one `pulse` op per moved task through [`Ledger::write_ops`] and the
//! state saved. Both writers take their paths from a [`ShadowRoot`] only:
//! the ledger is `<shadow>/il` and the state `<shadow>/task-progress.json`,
//! so nothing reaches the live ledger before the poller flip (#12292 item 3).
//! A read that fails (other than an absent file) fails the run before any
//! write, so `last_run` never moves past events it could not read.
//! Test: `progress_run_matches_python`, `progress_run_fails_closed_on_a_bad_source`,
//! `progress_state_corrupt_fails_closed`.
// #12292: W3d1, the task_progress pulse.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::git_tx::{git_events, try_tx_events};
use super::progress::{ProgressEvent, apply_events, ilio_events, inbox_events};
use super::shadow::ShadowRoot;
use crate::Clock;
use crate::il::json::{Json, obj};
use crate::il::store::load_state as load_ledger;
use crate::il::{Ctx, Ledger, Paths};
use crate::pyjson_load::{PyValue, loads};

/// Seen event ids are kept this long.
pub const SEEN_KEEP_S: f64 = 4.0 * 86400.0;
/// A run re-reads this much before its last run.
pub const OVERLAP_S: f64 = 3600.0;
/// `datg.ACTIVE`.
const ACTIVE: [&str; 2] = ["open", "running"];

/// What a run reads: all of it read-only, all of it injected.
#[derive(Debug, Clone)]
pub struct Sources {
    /// The checkout `git log` runs in.
    pub repo: PathBuf,
    /// The inbox holding `mcp-messages.jsonl` and `pm-messages.jsonl`.
    pub inbox: PathBuf,
    /// The IL `log.jsonl` the `ilio` events come from.
    pub il_log: PathBuf,
    /// `tasks.db`, read for the `msgs` table.
    pub tasks_db: PathBuf,
}

/// The state file: `last_run` and `{event id: ts}` in insertion order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// Epoch seconds of the last run, 0 for none.
    pub last_run: f64,
    /// Seen event ids, in the order the script's dict keeps them.
    pub seen: Vec<(String, f64)>,
}

/// One task's move: `(old, new, events applied)`.
pub type Moved = (Option<i64>, i64, usize);

fn num(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Int(crate::pyjson_load::PyInt::Small(i)) => Some(*i as f64),
        PyValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// `load_state(path)`: an absent file is the empty state.
///
/// # Errors
/// An unreadable, malformed or misshapen file. The script reset to the empty
/// state, which re-applies four days of events; the port refuses instead.
// #12292 item 5: a corrupt state never resets the seen ids.
pub fn load_state(path: &Path) -> Result<State, String> {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8(b).map_err(|e| format!("ValueError: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
        Err(e) => return Err(format!("OSError: {e}")),
    };
    let v = loads(&text).map_err(|e| format!("ValueError: {}", e.py_str()))?;
    let PyValue::Dict(top) = &v else {
        return Err("TypeError: state is not an object".to_owned());
    };
    let field = |k: &str| top.iter().find(|(key, _)| key == k).map(|(_, v)| v);
    let last_run = field("last_run")
        .and_then(num)
        .ok_or_else(|| "KeyError: 'last_run'".to_owned())?;
    let Some(PyValue::Dict(seen)) = field("seen") else {
        return Err("KeyError: 'seen'".to_owned());
    };
    let seen = seen
        .iter()
        .map(|(k, v)| num(v).map(|t| (k.clone(), t)))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "TypeError: a seen time is not a number".to_owned())?;
    Ok(State { last_run, seen })
}

/// `repr(float)` for the JSON numbers the state holds.
fn float(x: f64) -> String {
    serde_json::to_string(&x).unwrap_or_else(|_| "NaN".to_owned())
}

/// `json.dump(st)`: `{"last_run": f, "seen": {...}}`, Python separators.
pub fn state_json(st: &State) -> String {
    let seen: Vec<String> = st
        .seen
        .iter()
        .map(|(k, t)| {
            let key = crate::pyjson::to_python_json(k, true).unwrap_or_default();
            format!("{key}: {}", float(*t))
        })
        .collect();
    format!(
        "{{\"last_run\": {}, \"seen\": {{{}}}}}",
        float(st.last_run),
        seen.join(", ")
    )
}

/// `save_state(st, path)` into the trial store: temp file, then rename.
///
/// # Errors
/// The failed step's text.
pub fn save_state(st: &State, shadow: &ShadowRoot) -> Result<(), String> {
    let path = shadow.progress_state();
    std::fs::create_dir_all(shadow.dir()).map_err(|e| format!("OSError: {e}"))?;
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    std::fs::write(&tmp, state_json(st)).map_err(|e| format!("OSError: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("OSError: {e}")
    })
}

/// An absent file is fine; any other open failure is the run's failure.
fn readable(path: &Path) -> Result<(), String> {
    match std::fs::File::open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("OSError: {}: {e}", path.display())),
    }
}

/// A task's `pct`: `int(pct or 0)` keeps `None` apart from 0.
fn pct_of(t: &Json) -> Result<Option<i64>, String> {
    match t.get("pct") {
        None | Some(Json::Null) => Ok(None),
        Some(v) => match (v.as_i64(), v.as_str().map(str::trim)) {
            (Some(n), _) => Ok(Some(n)),
            (None, Some("")) => Ok(None),
            (None, Some(s)) => s
                .parse()
                .map(Some)
                .map_err(|_| format!("ValueError: pct {s:?}")),
            _ if !v.truthy() => Ok(None),
            _ => Err("TypeError: pct".to_owned()),
        },
    }
}

/// `datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")`.
fn stamp(now: f64) -> String {
    chrono::DateTime::from_timestamp(now.floor() as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// Why: `task_progress.run(since, dry)`, the poller's pass.
/// What: see the module doc. `since` overrides the default window; a dry
/// run reads and computes only. `env_session` is `$DATG_SESSION`.
/// Test: `progress_run_matches_python`, `progress_run_fails_closed_on_a_bad_source`.
///
/// # Errors
/// `"<Type>: <message>"` as the script's `main` prints it: the ledger
/// (`DatgError`), a source or the state (`OSError`, `ValueError`), `git`.
pub fn run(
    shadow: &ShadowRoot,
    src: &Sources,
    since: Option<f64>,
    dry: bool,
    clock: &dyn Clock,
    env_session: &str,
) -> Result<BTreeMap<String, Moved>, String> {
    let now = clock.now_unix();
    let st = load_state(&shadow.progress_state())?;
    let since = since.unwrap_or(if st.last_run != 0.0 {
        st.last_run - OVERLAP_S
    } else {
        now - 86400.0
    });
    let ledger = Ledger::new(Paths::at(shadow.progress_il()));
    let dst = load_ledger(&ledger.paths).map_err(|e| datg_err(&e))?;
    let mut pcts: BTreeMap<String, Option<i64>> = BTreeMap::new();
    for t in dst.arr("tasks") {
        if ACTIVE.contains(&t.s("status")) && !t.s("id").is_empty() {
            pcts.insert(t.s("id").to_owned(), pct_of(t)?);
        }
    }
    let live: BTreeSet<String> = pcts.keys().cloned().collect();
    for f in ["mcp-messages.jsonl", "pm-messages.jsonl"] {
        readable(&src.inbox.join(f))?;
    }
    readable(&src.il_log)?;
    let mut events: Vec<ProgressEvent> = git_events(since, &live, &src.repo)?;
    events.extend(inbox_events(since, &live, &src.inbox));
    events.extend(ilio_events(since, &live, &src.il_log));
    events.extend(
        try_tx_events(since, &live, &src.tasks_db).map_err(|e| format!("OperationalError: {e}"))?,
    );
    let mut seen: BTreeMap<String, f64> = st.seen.iter().cloned().collect();
    let res = apply_events(&mut pcts, &events, &mut seen);
    if !dry {
        let at = stamp(now);
        let ops: Vec<Json> = res
            .iter()
            .map(|(tid, (_, new, _))| {
                obj([
                    ("op", "pulse".into()),
                    ("id", tid.as_str().into()),
                    ("pct", new.to_string().into()),
                    ("progress_at", at.as_str().into()),
                ])
            })
            .collect();
        if !ops.is_empty() {
            let mut ctx = Ctx {
                clock,
                env_session: env_session.to_owned(),
                warnings: Vec::new(),
            };
            ledger.write_ops(&mut ctx, &ops).map_err(|e| datg_err(&e))?;
        }
        save_state(&next_state(&st, &seen, now), shadow)?;
    }
    Ok(res)
}

/// The saved state: the loaded ids in their order, then the new ones in the
/// order `apply_events` met them (by time, then id), minus those past
/// [`SEEN_KEEP_S`].
fn next_state(st: &State, seen: &BTreeMap<String, f64>, now: f64) -> State {
    let old: BTreeSet<&str> = st.seen.iter().map(|(k, _)| k.as_str()).collect();
    let mut fresh: Vec<(String, f64)> = seen
        .iter()
        .filter(|(k, _)| !old.contains(k.as_str()))
        .map(|(k, t)| (k.clone(), *t))
        .collect();
    fresh.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let keep = now - SEEN_KEEP_S;
    State {
        last_run: now,
        seen: st
            .seen
            .iter()
            .cloned()
            .chain(fresh)
            .filter(|(_, t)| *t > keep)
            .collect(),
    }
}

/// `DatgError: <msg>`, or `OSError` for a failed file step.
fn datg_err(e: &crate::il::IlError) -> String {
    match e {
        crate::il::IlError::Io { .. } => format!("OSError: {e}"),
        _ => format!("DatgError: {e}"),
    }
}
