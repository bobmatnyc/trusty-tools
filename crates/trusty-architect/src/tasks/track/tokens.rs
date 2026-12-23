//! `task_tokens.py`, the per-line rules of the per-task token ledger.
//!
//! Why: every token spent must land on one task id or on an explicit
//! `unattributed` bucket, and the unit weights must equal the price ratios
//! so a budget does not move when a task switches model.
//! What: [`unit()`] (the weighted unit), [`usage_counts`], [`effort_of`],
//! [`thinking_tokens`], [`split_key`] (a ledger row key) and [`prompt_task`]
//! (the task a user prompt names). The incremental `TokenLedger` reader is
//! not in this part (see the changelog fragment). Reads only.
//! Test: `tests/tasks_track_parity.rs` (`token_rules_match_python`).
// #12292: W3d1 tasks part 1.

use serde_json::Value;

use super::tag::find_tasks;

/// Weights: input, output, 5-minute cache write, 1-hour cache write, read.
pub const WEIGHTS: [f64; 5] = [1.0, 5.0, 1.25, 2.0, 0.1];
/// The bucket of a turn with no task.
pub const UNATTRIBUTED: &str = "unattributed";

/// `unit(row)`: budget units of `[in, out, cc5, cc1h, read, ...]`.
pub fn unit(row: &[i64]) -> f64 {
    row.iter().zip(WEIGHTS).map(|(v, w)| w * *v as f64).sum()
}

/// `d.get(k) or 0` for an integer count.
fn or0(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_i64).unwrap_or(0)
}

/// `usage_counts(u)`: `(in, out, cc5, cc1h, read)`; a cache write with no
/// tier split counts as a 5-minute write.
pub fn usage_counts(u: &Value) -> [i64; 5] {
    let cc = u.get("cache_creation").filter(|c| c.is_object());
    let c1h = or0(cc.and_then(|c| c.get("ephemeral_1h_input_tokens")));
    let c5 = match cc.and_then(|c| c.get("ephemeral_5m_input_tokens")) {
        None | Some(Value::Null) => (or0(u.get("cache_creation_input_tokens")) - c1h).max(0),
        Some(v) => or0(Some(v)),
    };
    [
        or0(u.get("input_tokens")),
        or0(u.get("output_tokens")),
        c5,
        c1h,
        or0(u.get("cache_read_input_tokens")),
    ]
}

/// `effort_of(d)`: the line's effort, `|` as `/`, else `unknown`.
pub fn effort_of(d: &Value) -> String {
    match d.get("effort").and_then(Value::as_str) {
        Some(e) if !e.is_empty() => e.replace('|', "/"),
        _ => "unknown".to_owned(),
    }
}

/// `thinking_tokens(u)`: `usage.output_tokens_details.thinking_tokens`, 0
/// when absent or not an integer.
pub fn thinking_tokens(u: &Value) -> i64 {
    u.get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// `split_key(k)`: `(hour, session, task, effort)`; a three-part key reads
/// as effort `unknown`.
pub fn split_key(k: &str) -> (String, String, String, String) {
    let p: Vec<&str> = k.split('|').collect();
    let at = |i: usize| p.get(i).copied().unwrap_or_default().to_owned();
    if p.len() >= 4 {
        (at(0), at(1), p[2..p.len() - 1].join("|"), at(p.len() - 1))
    } else {
        (
            at(0),
            at(1),
            p.get(2..).map(|s| s.join("|")).unwrap_or_default(),
            "unknown".to_owned(),
        )
    }
}

/// `prompt_task(d)`: the first task id a real user prompt names; never a
/// tool result or a meta line.
pub fn prompt_task(d: &Value) -> Option<String> {
    if d.get("isMeta").is_some_and(super::events::is_truthy) {
        return None;
    }
    let text = match d.get("message").and_then(|m| m.get("content"))? {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let obj = |b: &&Value| b.is_object();
            if blocks
                .iter()
                .filter(obj)
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            {
                return None;
            }
            blocks
                .iter()
                .filter(obj)
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .map(|b| b.get("text").and_then(Value::as_str).unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => return None,
    };
    find_tasks(&text).into_iter().next()
}
