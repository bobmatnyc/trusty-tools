//! `task_movement.py`'s readers of a dashboard task's own fields:
//! `item_events`, `steps_candidate`, `reported_candidates` and
//! `_steps_fraction`.
//!
//! Why: an item's own timestamps count as work (progress, log, reported,
//! signal, done steps) or as touches (Architect bookkeeping shown as
//! `note_at`, never counted), and a PM-reported percent is listed next to
//! the token percent, never mixed in.
//! What: [`item_events`], [`steps_candidate`], [`reported_candidates`],
//! [`steps_fraction`], plus the JSON helpers they share ([`ep`], [`iso`],
//! [`py_str_value`]). Pure; reads only.
//! Test: `movement_annotate_matches_python` (tests/tasks_track_part2.rs).
// #12292: W3d1 part 2.

use std::collections::BTreeSet;

use chrono::DateTime;
use serde_json::Value;

use super::events::{Event, is_truthy};
use super::iso::epoch;
use crate::poller::pyfmt::py_float_repr;

/// `task_events.epoch(v)` for a JSON value (a non-string reads as `None`).
pub fn ep(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str).and_then(epoch)
}

/// `iso(t)`: `%Y-%m-%dT%H:%M:%SZ` of epoch seconds.
pub fn iso(t: f64) -> String {
    DateTime::from_timestamp(t.floor() as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// `str(v)` for a JSON scalar (`True`, `None`, Python's float repr).
pub fn py_str_value(v: &Value) -> String {
    match v {
        Value::Null => "None".to_owned(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => n.as_f64().map_or_else(String::new, py_float_repr),
        other => other.to_string(),
    }
}

/// `d.get(k)` when it is a dict.
fn dict<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(|x| x.get(k)).filter(|x| x.is_object())
}

/// `d.get(k)` when it is a list, else empty.
fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `item_events(data, steps)`: `(work events, touch times)`; work events
/// are de-duplicated per `(kind, minute)`.
pub fn item_events(data: &Value, steps: Option<&Value>) -> (Vec<Event>, Vec<i64>) {
    let (mut work, mut touches): (Vec<Event>, Vec<i64>) = (Vec::new(), Vec::new());
    let mut seen: BTreeSet<(String, i64)> = BTreeSet::new();
    let mut add = |v: Option<&Value>, kind: &str, text: Option<&Value>| {
        if let Some(t) = ep(v)
            && seen.insert((kind.to_owned(), t.div_euclid(60)))
        {
            let text = text.and_then(Value::as_str).unwrap_or_default();
            work.push(Event::new(t, kind, "item", text));
        }
    };
    let prog = dict(Some(data), "progress");
    add(prog.and_then(|p| p.get("estimated_at")), "progress", None);
    add(data.get("progress_at"), "progress", None);
    for e in list(data, "log").iter().filter(|e| e.is_object()) {
        add(e.get("at"), "log", e.get("text"));
    }
    let rep = dict(Some(data), "reported");
    add(
        rep.and_then(|r| r.get("at")),
        "reported",
        rep.and_then(|r| r.get("done")),
    );
    add(data.get("last_msg_at"), "reported", None);
    add(data.get("last_signal_at"), "signal", None);
    if let Some(Value::Object(m)) = steps.and_then(|s| s.get("steps")) {
        for v in m.values() {
            if v.is_object() && v.get("done").is_some_and(is_truthy) {
                add(v.get("done_at"), "step", None);
            }
        }
    }
    for e in list(data, "updates").iter().filter(|e| e.is_object()) {
        touches.extend(ep(e.get("at")));
    }
    for k in ["status_at", "updated", "relayed_at"] {
        touches.extend(ep(data.get(k)));
    }
    (work, touches)
}

/// `_pct_ok(v)`: a number (not a bool) in `0..=100`.
fn pct_ok(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|p| (0.0..=100.0).contains(p))
}

/// The checklist and its done map: `(plan, {step key: record})`.
fn plan_of<'a>(
    data: &'a Value,
    steps: Option<&'a Value>,
) -> (Vec<&'a Value>, Option<&'a serde_json::Map<String, Value>>) {
    let plan = list(data, "steps")
        .iter()
        .filter(|x| x.is_object())
        .collect();
    let done = steps
        .and_then(|s| s.get("steps"))
        .and_then(Value::as_object);
    (plan, done)
}

/// The done-map key of step `i`: its id, else `i + 1`.
fn step_key(x: &Value, i: usize) -> String {
    match x.get("id") {
        None | Some(Value::Null) => (i + 1).to_string(),
        Some(Value::String(s)) if s.is_empty() => (i + 1).to_string(),
        Some(v) => py_str_value(v),
    }
}

/// One step's record when it is marked done.
fn done_rec<'a>(m: Option<&'a serde_json::Map<String, Value>>, k: &str) -> Option<&'a Value> {
    m.and_then(|m| m.get(k))
        .filter(|r| r.is_object() && r.get("done").is_some_and(is_truthy))
}

/// `steps_candidate(data, steps)`: `(at, pct, "steps")`, or `None` with no
/// checklist.
pub fn steps_candidate(data: &Value, steps: Option<&Value>) -> Option<(Option<i64>, i64, String)> {
    let (plan, m) = plan_of(data, steps);
    if plan.is_empty() {
        return None;
    }
    let (mut done, mut times) = (0_usize, Vec::new());
    for (i, x) in plan.iter().enumerate() {
        if let Some(rec) = done_rec(m, &step_key(x, i)) {
            done += 1;
            times.extend(ep(rec.get("done_at")));
        }
    }
    let at = times
        .into_iter()
        .max()
        .or_else(|| ep(steps.and_then(|s| s.get("updated"))));
    let pct = (100.0 * done as f64 / plan.len() as f64).round_ties_even() as i64;
    Some((at, pct, "steps".to_owned()))
}

/// `reported_candidates(data, events, steps)`: newest dated first.
pub fn reported_candidates(
    data: &Value,
    events: &[Event],
    steps: Option<&Value>,
) -> Vec<(Option<i64>, i64, String)> {
    let mut c: Vec<(Option<i64>, i64, String)> = events
        .iter()
        .filter(|e| e.kind == "handback")
        .filter_map(|e| {
            e.pct
                .filter(|p| (0..=100).contains(p))
                .map(|p| (Some(e.at), p, "handback".to_owned()))
        })
        .collect();
    let rep = dict(Some(data), "reported");
    if let Some(p) = pct_ok(rep.and_then(|r| r.get("pct"))) {
        c.push((
            ep(rep.and_then(|r| r.get("at"))),
            p.trunc() as i64,
            "reported".to_owned(),
        ));
    }
    let prog = dict(Some(data), "progress");
    if let Some(p) = pct_ok(prog.and_then(|r| r.get("pct"))) {
        // `epoch(estimated_at) or epoch(progress_at)`: a zero epoch is falsy.
        let at = ep(prog.and_then(|r| r.get("estimated_at")))
            .filter(|t| *t != 0)
            .or_else(|| ep(data.get("progress_at")));
        c.push((at, p.round_ties_even() as i64, "progress".to_owned()));
    }
    c.extend(steps_candidate(data, steps));
    // `sort(key=(at is not None, at or 0), reverse=True)`: stable descending.
    c.sort_by_key(|x| std::cmp::Reverse((x.0.is_some(), x.0.unwrap_or(0))));
    c
}

/// `_steps_fraction(data, steps, t)`: the done fraction at `t`, or `None`.
pub fn steps_fraction(data: &Value, steps: Option<&Value>, t: i64) -> Option<f64> {
    let (plan, m) = plan_of(data, steps);
    if plan.is_empty() {
        return None;
    }
    let done = plan
        .iter()
        .enumerate()
        .filter(|(i, x)| {
            done_rec(m, &step_key(x, *i))
                .and_then(|r| ep(r.get("done_at")))
                .is_some_and(|at| at <= t)
        })
        .count();
    Some(done as f64 / plan.len() as f64)
}
