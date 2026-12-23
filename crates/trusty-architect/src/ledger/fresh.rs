//! The Intent Ledger fresh/ready predicate, ported from `datg_read.op_fresh`
//! and `datg_ready.op_ready` (#11366).
//!
//! Why: `tm architect restart` (#11365) must refuse unless the Architect's
//! ledger holds a fresh checkpoint. Only `datg.py` computed that verdict, so
//! the gate needs it in Rust. `datg.py` itself stays Python (ruling Dpe).
//! What: [`fresh`] and [`ready`] read a `datg` state directory (`state.json`
//! plus the optional `stamp.json`; [`fresh`] also the act logs, #12294) and return the same exit code `datg.py
//! fresh` / `datg.py ready` print: 0 fresh/ready, 1 stale/not ready,
//! 2 missing or unreadable. Read-only; never writes the store.
//! Test: `tests/ledger_fresh.rs`.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::dashboard::ids::truthy;
use crate::il::Json;
use crate::il::Paths as IlPaths;
use crate::il::freshness::{gap_verdict, newest_act};

/// Session values `datg.py` treats as no value at all (`datg_store.VAGUE`).
const VAGUE: [&str; 11] = [
    "latest", "main", "master", "head", "current", "tbd", "unknown", "?", "n/a", "none", "-",
];
/// The marker `tm fleet init` seeds when no task or next is known (`datg_ready.NEEDS_INPUT`).
const NEEDS_INPUT: &str = "needs owner input:";

/// A `datg.py fresh` / `ready` verdict: the exit code and its text lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// 0 fresh/ready, 1 stale/not ready, 2 missing or unreadable.
    pub code: i32,
    /// One line per reason (`fresh` prints exactly one).
    pub reasons: Vec<String>,
}

impl Verdict {
    fn new(code: i32, reason: impl Into<String>) -> Self {
        Self {
            code,
            reasons: vec![reason.into()],
        }
    }

    /// True only for code 0; every other code, unreadable included, is not fresh.
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

/// The `datg` state directory of `project`, as `datg_store.datg_dir` resolves
/// it without tmux: `<project>/.trusty-mpm/datg/<session>` when `session`
/// names a directory holding a `state.json`, else the legacy single directory.
pub fn state_dir(project: &Path, session: Option<&str>) -> PathBuf {
    let base = project.join(".trusty-mpm").join("datg");
    match session {
        Some(s) if !s.is_empty() && base.join(s).join("state.json").is_file() => base.join(s),
        _ => base,
    }
}

/// `load_state`: the parsed `state.json`, or the reason it is unusable.
fn load_state(dir: &Path) -> Result<Map<String, Value>, String> {
    let text = std::fs::read_to_string(dir.join("state.json")).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "state.json missing; run init".to_owned()
        } else {
            format!("state.json malformed ({e}); refusing to write")
        }
    })?;
    let st: Value = serde_json::from_str(&text)
        .map_err(|e| format!("state.json malformed ({e}); refusing to write"))?;
    let shaped = st.as_object().filter(|o| {
        let code_ok = o.get("code").and_then(Value::as_str).is_some_and(code_ok);
        code_ok
            && o.get("v").is_some_and(Value::is_i64)
            && o.get("next").is_some_and(Value::is_object)
            && ["goals", "items", "tasks"]
                .iter()
                .all(|k| o.get(*k).is_some_and(Value::is_array))
            && o.get("session").is_none_or(Value::is_object)
    });
    shaped
        .cloned()
        .ok_or_else(|| "state.json malformed (bad shape); refusing to write".to_owned())
}

/// `CODE_RE`: `^[a-z][a-z0-9]{1,7}$`.
fn code_ok(code: &str) -> bool {
    let b = code.as_bytes();
    (2..=8).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// `parse_ts`: `YYYY-MM-DDTHH:MM[:SS]Z` as UTC epoch seconds; `None` otherwise.
fn parse_ts(v: Option<&Value>) -> Option<i64> {
    let norm = super::limits::normalize_ts(v?.as_str()?).ok()?;
    let n = |r: std::ops::Range<usize>| norm.get(r)?.parse::<i64>().ok();
    let days = crate::classify::alerts::days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days * 86_400 + n(11..13)? * 3_600 + n(14..16)? * 60 + n(17..19)?)
}

/// Why: the restart gate asks `datg.py fresh`, which since Architect
/// `82c838b8b2`/`78fc1e2888` also fails a SESSION block the act log has
/// outrun, and an act log it cannot read (#12294).
/// What: `datg.py fresh [--since EPOCH] [--max-age MIN]` against the store in
/// `dir`. Fresh when the session was written after the last recorded change
/// (`stamp.json` `changed_epoch`, or `since`), with `max_age_min` no older
/// than that, and no older than the newest act by more than the gap
/// (`FRESH_GAP_S`, 3600 s; a positive int `config.fresh_gap_s` overrides).
/// An act log that exists but cannot be read is stale. A store that cannot be
/// read is code 2, never fresh. The stderr notes `datg.py` prints are dropped.
/// Test: `fresh_is_stale_when_session_written_at_trails_newest_act_by_over_gap`,
/// `fresh_unreadable_act_log_is_stale`, `fresh_config_gap_overrides_default`,
/// `fresh_replays_the_act_gap_golden`.
pub fn fresh(dir: &Path, since: Option<f64>, max_age_min: Option<f64>, now: f64) -> Verdict {
    verdict(dir, since, max_age_min, now, true)
}

/// `op_fresh`; `acts` adds the act-log rules of `datg.op_fresh` (#12294). Without
/// them it is `datg_read.op_fresh`, the one `datg_ready.op_ready` reads.
fn verdict(
    dir: &Path,
    since: Option<f64>,
    max_age_min: Option<f64>,
    now: f64,
    acts: bool,
) -> Verdict {
    let st = match load_state(dir) {
        Ok(st) => st,
        Err(e) => return Verdict::new(2, format!("unreadable: {e}")),
    };
    // #12294: an act log that exists but cannot be read may hold a newer act: stale (datg.py 1630-1634).
    let act = if acts {
        match newest_act(&IlPaths::at(dir.to_path_buf()), now) {
            Ok(a) => a,
            Err((first, _)) => {
                return Verdict::new(1, format!("stale: act log unreadable: {first}"));
            }
        }
    } else {
        None
    };
    let empty = Map::new();
    let ses = st
        .get("session")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    // `_read_json`: an absent or malformed stamp reads as {}.
    let stamp: Map<String, Value> = std::fs::read_to_string(dir.join("stamp.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut floor = since.or_else(|| stamp.get("changed_epoch").and_then(Value::as_f64));
    let state_v = st.get("v").and_then(Value::as_i64).unwrap_or(0);
    if since.is_none()
        && stamp
            .get("v")
            .and_then(Value::as_i64)
            .is_some_and(|sv| state_v > sv)
    {
        floor = None; // a write landed after the Stop that recorded the change
    }
    let Some(w_at) = parse_ts(ses.get("written_at")) else {
        return Verdict::new(1, "stale: no session write recorded");
    };
    let exact = ses.get("written_epoch").and_then(Value::as_i64);
    let w = exact.unwrap_or(w_at) as f64;
    if exact.is_none() {
        floor = floor.map(|f| f - f.rem_euclid(60.0)); // written_at has minute precision
    }
    let info = format!(
        "written_at={}",
        ses.get("written_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
    );
    if floor.is_some_and(|f| if exact.is_some() { w <= f } else { w < f }) {
        return Verdict::new(
            1,
            format!("stale: state changed after the last write; {info}"),
        );
    }
    if let Some(max) = max_age_min.filter(|m| now - w > m * 60.0) {
        return Verdict::new(1, format!("stale: write older than {max} min; {info}"));
    }
    if let Some(a) = act {
        // #12294: the SESSION block may trail the newest act by the gap only (datg.py 1648-1657).
        let written_at = ses
            .get("written_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (code, msg) = gap_verdict(&il_state(&st), written_at, w, a, &info, &mut Vec::new());
        return Verdict::new(code, msg);
    }
    Verdict::new(0, format!("fresh: {info}"))
}

/// The state as [`gap_verdict`] reads it: only `config` matters there.
fn il_state(st: &Map<String, Value>) -> Json {
    // serde_json wrote this text, so it parses; an empty object reads as no config (the default gap).
    Json::parse(&Value::Object(st.clone()).to_string()).unwrap_or(Json::Obj(Vec::new()))
}

/// `_placeholder`: no value, under 3 characters, a vague word or the seeded marker.
fn placeholder(v: Option<&Value>) -> bool {
    let text = match v {
        None | Some(Value::Null | Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let t = text.trim().to_lowercase();
    t.chars().count() < 3 || VAGUE.contains(&t.as_str()) || t.starts_with(NEEDS_INPUT)
}

/// Items of `list` in `st` whose `status` is one of `want`; an item that is
/// not an object is an error naming `list` and its index.
fn count_status(st: &Map<String, Value>, list: &str, want: &[&str]) -> Result<usize, String> {
    let Some(items) = st.get(list).and_then(Value::as_array) else {
        return Ok(0);
    };
    let mut n = 0;
    for (i, item) in items.iter().enumerate() {
        // #12298: Python's `.get` raises on a non-dict item; read it as unreadable, never ready.
        let Some(obj) = item.as_object() else {
            return Err(format!("state.json {list}[{i}] is not an object"));
        };
        if obj
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| want.contains(&s))
        {
            n += 1;
        }
    }
    Ok(n)
}

/// One `datg_ready.op_ready` rule a ledger state fails, in the order Python checks them.
// #12298: computed once here; `ready` and `crate::il::ready` each render it in their own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmet {
    /// SESSION `task` is missing or a placeholder.
    Task,
    /// SESSION `next` is missing or a placeholder.
    Next,
    /// No active goal and no open or running task.
    Work,
    /// Neither `owed` nor a truthy `owed_none` is recorded.
    Owed,
    /// `crons` is not recorded.
    Crons,
}

/// Why: the readiness rules of `datg_ready.op_ready` must exist once, for the
/// restart gate's [`ready`] and the Python-worded `crate::il::ready::op_ready` (#12298).
/// What: the rules a loaded `state.json` fails, in Python's order; freshness is
/// not one of them (the callers ask their own `fresh`). `Err` names a `goals`
/// or `tasks` item that is not an object: the ledger is unreadable (code 2),
/// where `datg.py ready` exits 1 with a traceback.
/// Test: `rust_verdict_equals_datg_py_on_every_case`, `ready_golden_replays_against_the_port`,
/// `a_non_object_item_makes_the_gate_unreadable`, `a_non_object_item_makes_op_ready_unreadable`.
pub fn unmet(st: &Map<String, Value>) -> Result<Vec<Unmet>, String> {
    let empty = Map::new();
    let ses = st
        .get("session")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut out = Vec::new();
    if placeholder(ses.get("task")) {
        out.push(Unmet::Task);
    }
    if placeholder(ses.get("next")) {
        out.push(Unmet::Next);
    }
    // #12298: `?` so a non-object item fails the whole read; goals first, as Python reads them.
    let goals = count_status(st, "goals", &["active"])?;
    let tasks = count_status(st, "tasks", &["open", "running"])?;
    if goals + tasks == 0 {
        out.push(Unmet::Work);
    }
    // #12298: `not ses.get("owed_none")` is Python truthiness, so 0, "", [] and {} are unset too.
    let owed_none = ses.get("owed_none").is_some_and(truthy);
    if !ses.contains_key("owed") && !owed_none {
        out.push(Unmet::Owed);
    }
    if !ses.contains_key("crons") {
        out.push(Unmet::Crons);
    }
    Ok(out)
}

/// `datg.py ready`: the readiness check `self-clear.sh` `il_ok` runs.
///
/// Ready (0) needs a SESSION task and next that are not placeholders, an
/// active goal or open/running task, `owed` and `crons` recorded, and
/// [`fresh`]. 1 lists each failed rule; 2 means missing or unreadable,
/// including a `goals` or `tasks` item that is not an object (#12298).
/// Test: `a_non_object_item_makes_the_gate_unreadable`, `the_gate_reads_owed_none_by_truthiness`.
pub fn ready(dir: &Path, since: Option<f64>, max_age_min: Option<f64>, now: f64) -> Verdict {
    if !dir.join("state.json").exists() {
        return Verdict::new(2, "the Intent Ledger is missing; run datg.py init");
    }
    let st = match load_state(dir) {
        Ok(st) => st,
        Err(e) => return Verdict::new(2, format!("the Intent Ledger cannot be read ({e})")),
    };
    // #12298: a non-object `goals`/`tasks` item is unreadable (2), never ready.
    let rules = match unmet(&st) {
        Ok(rules) => rules,
        Err(e) => return Verdict::new(2, format!("the Intent Ledger cannot be read ({e})")),
    };
    // #12298: the rules come from `unmet`; this is the restart gate's wording, unchanged.
    let mut reasons: Vec<String> = rules
        .into_iter()
        .map(|u| {
            match u {
                Unmet::Task => "no task recorded (what is being worked on)",
                Unmet::Next => "no next recorded (the next step)",
                Unmet::Work => "no open goal or task item: there is no saved work to resume",
                Unmet::Owed => "what is owed is not recorded",
                Unmet::Crons => "the scheduled jobs are not recorded",
            }
            .to_owned()
        })
        .collect();
    // #12294: `datg_ready` reads `datg_read.op_fresh`, which has no act rule.
    let f = verdict(dir, since, max_age_min, now, false);
    match f.code {
        0 => {}
        2 => {
            return Verdict::new(
                2,
                format!(
                    "the Intent Ledger cannot be read ({})",
                    f.reasons.join("; ")
                ),
            );
        }
        _ => reasons.push(format!(
            "the ledger was not written after the latest change ({})",
            f.reasons.join("; ")
        )),
    }
    let code = if reasons.is_empty() { 0 } else { 1 };
    if reasons.is_empty() {
        reasons.push("ready: task, next, saved work, owed and crons recorded; fresh".to_owned());
    }
    Verdict { code, reasons }
}
