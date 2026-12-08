//! `task_events.py`, the ledger half: tracked task-id events from a datg
//! Intent Ledger log, and the incarnation rule for recycled IL ids.
//!
//! Why: IL ids cycle (one id names several tasks over time), so movement and
//! spend must drop events older than the current task with that id.
//! What: [`Event`] (`task_events.Event`), [`parse_ledger`] (one `log.jsonl`
//! line -> `ledger_open` / `ledger_update` / `ledger_done`),
//! [`incarnation_floor`]. Reads only.
//! Test: `tests/tasks_track_parity.rs` (`parse_ledger_matches_python`,
//! `incarnation_floor_matches_python`).
// #12292: W3d1 tasks part 1.

use serde_json::Value;

use super::iso::epoch;
use super::tag::is_il_id;

/// `TEXT_KEEP`: characters of text an event keeps.
pub const TEXT_KEEP: usize = 1200;

/// `task_events.Event(at, kind, src, text, pct)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Epoch seconds.
    pub at: i64,
    /// `relay`, `report`, `handback`, `ledger_open`, ...
    pub kind: String,
    /// Where it came from (`ledger:<session>`, `pm`, `relay`, `item`).
    pub src: String,
    /// The text, at most [`TEXT_KEEP`] characters.
    pub text: String,
    /// A hand-back percent.
    pub pct: Option<i64>,
}

impl Event {
    /// An event with no percent.
    pub fn new(at: i64, kind: &str, src: &str, text: &str) -> Self {
        Self {
            at,
            kind: kind.to_owned(),
            src: src.to_owned(),
            text: text.to_owned(),
            pct: None,
        }
    }
}

/// Python truthiness of a JSON value.
pub(crate) fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `str(v or "")` for a JSON value.
pub(crate) fn str_or_empty(v: Option<&Value>) -> String {
    match v {
        Some(v) if is_truthy(v) => match v {
            Value::Bool(_) => "True".to_owned(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        },
        _ => String::new(),
    }
}

/// The first `n` characters of `s`.
pub(crate) fn keep(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `parse_ledger(line, session)`: `[(task id, Event)]` for one datg log line.
pub fn parse_ledger(line: &[u8], session: &str) -> Vec<(String, Event)> {
    let Ok(Value::Object(r)) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let ev = r.get("ev").and_then(Value::as_str).unwrap_or_default();
    if !matches!(ev, "open" | "update" | "done") {
        return Vec::new();
    }
    let Some(id) = r.get("id").and_then(Value::as_str).filter(|i| is_il_id(i)) else {
        return Vec::new();
    };
    let Some(at) = r.get("t").and_then(Value::as_str).and_then(epoch) else {
        return Vec::new();
    };
    let text = keep(&str_or_empty(r.get("note")), TEXT_KEEP);
    vec![(
        id.to_owned(),
        Event::new(
            at,
            &format!("ledger_{ev}"),
            &format!("ledger:{session}"),
            &text,
        ),
    )]
}

/// `incarnation_floor(events)`: when the CURRENT task with this IL id was
/// opened (oldest-first events), or `None` with no open event.
pub fn incarnation_floor(events: &[Event]) -> Option<i64> {
    let (mut start, mut closed) = (None, true);
    for e in events {
        if e.kind == "ledger_open" && closed {
            start = Some(e.at);
            closed = false;
        } else if e.kind == "ledger_done" {
            closed = true;
        }
    }
    start
}
