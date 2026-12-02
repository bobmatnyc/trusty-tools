//! `task_progress.py`, the rule and its readers: every tagged output for an
//! open IL task moves its percent by one fixed rule.
//!
//! Why: the owner asked for deterministic progress where any tagged output
//! moves the needle (aq-T79).
//! What: [`step`] and [`explicit`] (the two rules), [`apply_events`] (each
//! event id counts once), [`line_events`], [`inbox_events`] and
//! [`ilio_events`] (the message and IL-log readers). Reads only: the
//! script's `pulse` write to the ledger and its `il_dashboard_sync` spawn are
//! not ported here (the slice adds no dashboard writer).
//! Test: `tests/tasks_track_parity.rs` (`progress_rules_match_python`,
//! `line_events_match_python`, `inbox_and_ilio_events_match_python`).
// #12292: W3d1 tasks part 1.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::iso::strptime_utc;
use super::tag::{pct_in_line, progress_ids};
use crate::pystr::splitlines;
use crate::sha1::sha1_hex;

/// `CAP`: the step rule never moves a task past this.
pub const CAP: i64 = 90;

/// One progress event: `(ts, event id, task, explicit pct)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressEvent {
    /// Epoch seconds.
    pub ts: f64,
    /// `<kind>:<key>:<task>`, counted once.
    pub id: String,
    /// The task id.
    pub task: String,
    /// An explicit `pct: n` on a line naming the task.
    pub pct: Option<i64>,
}

/// `step(pct)`: `+max(1, round((90 - pct) * 0.05))`, capped at 90.
pub fn step(pct: Option<i64>) -> i64 {
    let pct = pct.unwrap_or(0);
    if pct >= CAP {
        return pct;
    }
    let inc = (((CAP - pct) as f64) * 0.05).round_ties_even() as i64;
    CAP.min(pct + inc.max(1))
}

/// `explicit(pct, n)`: `max(current, min(n, 99))`.
pub fn explicit(pct: Option<i64>, n: i64) -> i64 {
    pct.unwrap_or(0).max(n.min(99))
}

/// `apply_events(pcts, events, seen)`: `{task: (old, new, n applied)}` for
/// tasks in `pcts`; `pcts` and `seen` are updated.
pub fn apply_events(
    pcts: &mut BTreeMap<String, Option<i64>>,
    events: &[ProgressEvent],
    seen: &mut BTreeMap<String, f64>,
) -> BTreeMap<String, (Option<i64>, i64, usize)> {
    let mut sorted: Vec<&ProgressEvent> = events.iter().collect();
    sorted.sort_by(|a, b| a.ts.total_cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
    let mut out: BTreeMap<String, (Option<i64>, i64, usize)> = BTreeMap::new();
    for e in sorted {
        if seen.contains_key(&e.id) {
            continue;
        }
        let Some(cur) = pcts.get(&e.task).copied() else {
            continue;
        };
        seen.insert(e.id.clone(), e.ts);
        let new = match e.pct {
            Some(n) => explicit(cur, n),
            None => step(cur),
        };
        let (old, cnt) = out.get(&e.task).map_or((cur, 0), |(o, _, c)| (*o, *c));
        pcts.insert(e.task.clone(), Some(new));
        out.insert(e.task.clone(), (old, new, cnt + 1));
    }
    out
}

/// `line_events(kind, key, ts, text, tids)`.
pub fn line_events(
    kind: &str,
    key: &str,
    ts: f64,
    text: &str,
    tids: &BTreeSet<String>,
) -> Vec<ProgressEvent> {
    let lines = splitlines(text);
    progress_ids(text)
        .into_iter()
        .filter(|tid| tids.contains(tid))
        .map(|tid| {
            // The last line that names the task and carries a pct wins.
            let pct = lines
                .iter()
                .rev()
                .filter(|ln| ln.contains(tid.as_str()))
                .find_map(|ln| pct_in_line(ln));
            ProgressEvent {
                ts,
                id: format!("{kind}:{key}:{tid}"),
                task: tid,
                pct,
            }
        })
        .collect()
}

/// `_epoch(s)`: the first 19 characters, space as `T`, read as UTC.
pub fn py_epoch(s: &str) -> Option<f64> {
    let head: String = s.chars().take(19).collect::<String>().replace(' ', "T");
    strptime_utc(&head, "%Y-%m-%dT%H:%M:%S")
}

/// `str(v)` for the scalar JSON values the logs hold (`None` for null).
fn py_text(v: Option<&Value>, default: &str) -> String {
    match v {
        None => default.to_owned(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// `open(path, errors="replace").readlines()`: universal newlines, each line
/// keeping its `\n`; `None` when the file cannot be read.
fn read_lines(path: &Path) -> Option<Vec<String>> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    Some(text.split_inclusive('\n').map(str::to_owned).collect())
}

/// The last `n` items.
fn tail(v: &[String], n: usize) -> &[String] {
    &v[v.len().saturating_sub(n)..]
}

/// `inbox_events(since, tids, inbox)`: `mcp-messages.jsonl` then
/// `pm-messages.jsonl`, the last 2000 lines of each.
pub fn inbox_events(since: f64, tids: &BTreeSet<String>, inbox: &Path) -> Vec<ProgressEvent> {
    let mut out = Vec::new();
    for name in ["mcp-messages.jsonl", "pm-messages.jsonl"] {
        let Some(lines) = read_lines(&inbox.join(name)) else {
            continue;
        };
        for raw in tail(&lines, 2000) {
            let Ok(Value::Object(r)) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            let Some(ts) = r.get("ts").and_then(Value::as_str).and_then(py_epoch) else {
                continue;
            };
            if ts < since {
                continue;
            }
            let key = match r.get("id") {
                Some(v) if super::events::str_or_empty(Some(v)).is_empty() => {
                    keep_hex(&sha1_hex(raw.as_bytes()), 12)
                }
                Some(v) => py_text(Some(v), ""),
                None => keep_hex(&sha1_hex(raw.as_bytes()), 12),
            };
            let text = py_text(r.get("text"), "");
            out.extend(line_events("msg", &key, ts, &text, tids));
        }
    }
    out
}

/// The first `n` characters of a hex digest.
fn keep_hex(h: &str, n: usize) -> String {
    h.chars().take(n).collect()
}

/// `ilio_events(since, tids, log_path)`: IL `update` events, minus commit
/// notes and the script's own `pulse`, from the last 4000 lines.
pub fn ilio_events(since: f64, tids: &BTreeSet<String>, log_path: &Path) -> Vec<ProgressEvent> {
    let Some(lines) = read_lines(log_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw in tail(&lines, 4000) {
        let Ok(Value::Object(r)) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let t = py_text(r.get("t"), "");
        let ts = if t.chars().count() == 17 {
            py_epoch(&t.replace('Z', ":00"))
        } else {
            py_epoch(&t)
        };
        let note = py_text(r.get("note"), "");
        let id = r.get("id").and_then(Value::as_str).unwrap_or_default();
        let Some(ts) = ts else { continue };
        if r.get("ev").and_then(Value::as_str) != Some("update")
            || ts < since
            || !tids.contains(id)
            || note.starts_with("commit ")
            || note == "pulse"
        {
            continue;
        }
        out.push(ProgressEvent {
            ts,
            id: format!("ilio:{t}:{id}:{}", keep_hex(&sha1_hex(note.as_bytes()), 6)),
            task: id.to_owned(),
            pct: None,
        });
    }
    out
}
