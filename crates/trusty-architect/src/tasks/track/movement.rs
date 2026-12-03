//! `task_movement.py`, the pure rules: a task's lifecycle stage from its
//! events, its moving/quiet/stale state, and the exact ids it is tracked
//! under.
//!
//! Why: the dashboard Tasks section shows movement from task-id tracking,
//! deterministically; the stage also feeds the budget checkpoints.
//! What: [`stage_of`] (the highest stage the event texts reach, skipping a
//! negated phrase), [`state_of`], [`aliases`]. The regexes `PR_OPEN`,
//! `PR_NUMBER`, `MERGED` and `LIVE` (all `re.I`) are hand matchers (#9171 A1).
//! The `Movement.annotate` cache and the token block are not in this part.
//! Reads only: the movement object is computed, never stored.
//! Test: `tests/tasks_track_parity.rs` (`stage_of_matches_python`,
//! `state_of_and_aliases_match_python`).
// #12292: W3d1 tasks part 1.

use std::collections::BTreeSet;

use serde_json::Value;

use super::events::Event;
use super::tag::{is_dash_id, is_il_id};
use crate::pystr::{is_digit, is_space, is_word};

/// Newest stamped event this recent: moving.
pub const MOVING_S: i64 = 24 * 3600;
/// Newest stamped event this recent: quiet; older is stale.
pub const STALE_S: i64 = 72 * 3600;
const PM_KINDS: [&str; 8] = [
    "report",
    "handback",
    "ledger_update",
    "progress",
    "log",
    "reported",
    "signal",
    "step",
];
const TEXT_KINDS: [&str; 5] = ["report", "handback", "ledger_update", "log", "reported"];
const NEG_BEFORE: [&str; 30] = [
    "not", "no", "never", "to", "be", "will", "would", "should", "could", "can", "must", "once",
    "until", "till", "unless", "before", "after", "when", "if", "then", "awaiting", "await",
    "awaits", "wait", "waits", "waiting", "pending", "needs", "need", "needed",
];
const NEG_AFTER: [&str; 11] = [
    "pending", "owed", "due", "next", "required", "needed", "not", "after", "waits", "wait",
    "waiting",
];

/// `STAGE_PCT[stage]`.
fn stage_pct(stage: &str) -> i64 {
    match stage {
        "dispatched" => 10,
        "working" => 20,
        "pr_open" => 50,
        "pr_merged" => 75,
        "live_check" => 90,
        "ledger_closed" => 95,
        "closed" => 100,
        _ => 0,
    }
}

/// Case-insensitive `pat` (lowercase ASCII) at `t[i..]`: the end index.
fn ci(t: &[char], i: usize, pat: &str) -> Option<usize> {
    let mut k = i;
    for p in pat.chars() {
        if t.get(k).map(char::to_ascii_lowercase) != Some(p) {
            return None;
        }
        k += 1;
    }
    Some(k)
}

/// `\b` before a word character at `i`.
fn wb_before(t: &[char], i: usize) -> bool {
    i == 0 || !is_word(t[i - 1])
}

/// `\b` after a word character ending at `e`.
fn wb_after(t: &[char], e: usize) -> bool {
    t.get(e).is_none_or(|c| !is_word(*c))
}

/// `\s+` at `i`: the end, when at least one.
fn spaces1(t: &[char], i: usize) -> Option<usize> {
    let n = t[i.min(t.len())..]
        .iter()
        .take_while(|c| is_space(**c))
        .count();
    (n > 0).then_some(i + n)
}

/// `(?:PR|pull request)` at `i`: each possible end.
fn pr_word(t: &[char], i: usize) -> Vec<usize> {
    ["pr", "pull request"]
        .iter()
        .filter_map(|w| ci(t, i, w))
        .collect()
}

/// `PR_OPEN` matched at `i`.
fn pr_open_at(t: &[char], i: usize) -> bool {
    if !wb_before(t, i) {
        return false;
    }
    // `\b(?:PR|pull request)s?\s*#?\d+`
    for k in pr_word(t, i) {
        for k2 in [ci(t, k, "s"), Some(k)].into_iter().flatten() {
            let mut k3 = k2
                + t[k2.min(t.len())..]
                    .iter()
                    .take_while(|c| is_space(**c))
                    .count();
            if t.get(k3) == Some(&'#') {
                k3 += 1;
            }
            if t.get(k3).is_some_and(|c| is_digit(*c)) {
                return true;
            }
        }
    }
    // `\bdraft PR\b`
    if ci(t, i, "draft pr").is_some_and(|e| wb_after(t, e)) {
        return true;
    }
    // `\b(?:opened|open)\s+(?:a\s+|the\s+)?(?:draft\s+)?(?:PR|pull request)\b`
    for head in ["opened", "open"] {
        let Some(k) = ci(t, i, head).and_then(|k| spaces1(t, k)) else {
            continue;
        };
        let arts = ["a", "the"]
            .iter()
            .filter_map(|a| ci(t, k, a).and_then(|e| spaces1(t, e)));
        for k2 in arts.chain([k]) {
            let draft = ci(t, k2, "draft").and_then(|e| spaces1(t, e));
            for k3 in draft.into_iter().chain([k2]) {
                if pr_word(t, k3).into_iter().any(|e| wb_after(t, e)) {
                    return true;
                }
            }
        }
    }
    false
}

/// `PR_OPEN.search(text)`.
fn pr_open(t: &[char]) -> bool {
    (0..t.len()).any(|i| pr_open_at(t, i))
}

/// `PR_NUMBER.search(text)`: `#\d{2,}|\bPR\s*\d+`.
fn pr_number(t: &[char]) -> bool {
    (0..t.len()).any(|i| {
        let hash = t[i] == '#' && t[i + 1..].iter().take_while(|c| is_digit(**c)).count() >= 2;
        let pr = wb_before(t, i)
            && ci(t, i, "pr").is_some_and(|k| {
                let k2 = k + t[k..].iter().take_while(|c| is_space(**c)).count();
                t.get(k2).is_some_and(|c| is_digit(*c))
            });
        hash || pr
    })
}

/// `MERGED.finditer(text)`: `(start, end)` of each `\bmerged\b`.
fn merged_spans(t: &[char]) -> Vec<(usize, usize)> {
    (0..t.len())
        .filter(|i| wb_before(t, *i))
        .filter_map(|i| {
            ci(t, i, "merged")
                .filter(|e| wb_after(t, *e))
                .map(|e| (i, e))
        })
        .collect()
}

/// One `LIVE` match at `i`: its end.
fn live_at(t: &[char], i: usize) -> Option<usize> {
    if !wb_before(t, i) {
        return None;
    }
    let sep = |k: usize| matches!(t.get(k), Some('-' | ' ')).then_some(k + 1);
    // `live[- ]check(?:ed)?\b`
    if let Some(k) = ci(t, i, "live")
        .and_then(sep)
        .and_then(|k| ci(t, k, "check"))
    {
        if let Some(e) = ci(t, k, "ed").filter(|e| wb_after(t, *e)) {
            return Some(e);
        }
        if wb_after(t, k) {
            return Some(k);
        }
    }
    // `verified live\b`
    if let Some(e) = ci(t, i, "verified live").filter(|e| wb_after(t, *e)) {
        return Some(e);
    }
    // `live[- ]verif\w*`
    if let Some(k) = ci(t, i, "live")
        .and_then(sep)
        .and_then(|k| ci(t, k, "verif"))
    {
        return Some(k + t[k..].iter().take_while(|c| is_word(**c)).count());
    }
    // `on prod(?:uction)?\b`
    if let Some(k) = ci(t, i, "on prod") {
        if let Some(e) = ci(t, k, "uction").filter(|e| wb_after(t, *e)) {
            return Some(e);
        }
        if wb_after(t, k) {
            return Some(k);
        }
    }
    // `deployed\b`
    ci(t, i, "deployed").filter(|e| wb_after(t, *e))
}

/// `LIVE.finditer(text)`: non-overlapping `(start, end)` spans.
fn live_spans(t: &[char]) -> Vec<(usize, usize)> {
    let (mut i, mut out) = (0, Vec::new());
    while i < t.len() {
        match live_at(t, i) {
            Some(e) => {
                out.push((i, e));
                i = e.max(i + 1);
            }
            None => i += 1,
        }
    }
    out
}

/// `[.;:!?\n]`.
fn clause_break(c: char) -> bool {
    matches!(c, '.' | ';' | ':' | '!' | '?' | '\n')
}

/// `WORD.findall(s)` (`[A-Za-z']+`), lowercased.
fn words(s: &[char]) -> Vec<String> {
    s.split(|c| !(c.is_ascii_alphabetic() || *c == '\''))
        .filter(|w| !w.is_empty())
        .map(|w| w.iter().collect::<String>().to_ascii_lowercase())
        .collect()
}

/// `_hit(text, pattern, after)` over the pattern's spans.
fn hit(t: &[char], spans: &[(usize, usize)], after: bool) -> bool {
    spans.iter().any(|(s, e)| {
        let seg_start = t[..*s]
            .iter()
            .rposition(|c| clause_break(*c))
            .map_or(0, |p| p + 1);
        let before = words(&t[seg_start..*s]);
        let neg = |w: &String| NEG_BEFORE.contains(&w.as_str());
        if before.iter().rev().take(3).any(neg) {
            return false;
        }
        if after {
            let seg_end = t[*e..]
                .iter()
                .position(|c| clause_break(*c))
                .map_or(t.len(), |p| e + p);
            if words(&t[*e..seg_end])
                .iter()
                .take(2)
                .any(|w| NEG_AFTER.contains(&w.as_str()))
            {
                return false;
            }
        }
        true
    })
}

/// `stage_of(events, item_closed)`: `(stage, pct, active_days)`.
pub fn stage_of(events: &[Event], item_closed: bool) -> (String, i64, i64) {
    let done = |s: &str, days: i64| (s.to_owned(), stage_pct(s), days);
    if item_closed {
        return done("closed", 0);
    }
    if events.is_empty() {
        return done("none", 0);
    }
    if events.iter().any(|e| e.kind == "ledger_done") {
        return done("ledger_closed", 0);
    }
    let texts: Vec<Vec<char>> = events
        .iter()
        .filter(|e| TEXT_KINDS.contains(&e.kind.as_str()) && !e.text.is_empty())
        .map(|e| e.text.chars().collect())
        .collect();
    if texts.iter().any(|t| hit(t, &live_spans(t), true)) {
        return done("live_check", 0);
    }
    if texts
        .iter()
        .any(|t| hit(t, &merged_spans(t), false) && (pr_number(t) || pr_open(t)))
    {
        return done("pr_merged", 0);
    }
    if texts.iter().any(|t| pr_open(t)) {
        return done("pr_open", 0);
    }
    let days = events
        .iter()
        .filter(|e| PM_KINDS.contains(&e.kind.as_str()))
        .map(|e| e.at.div_euclid(86400))
        .collect::<BTreeSet<i64>>()
        .len() as i64;
    if days > 0 {
        return (
            "working".to_owned(),
            stage_pct("working") + 5 * days.min(5),
            days,
        );
    }
    done("dispatched", 0)
}

/// `state_of(last_at, now, parked)`: moving / quiet / stale / parked.
/// `last_at` is a `tasks.db` stamp (`REAL`), so the age is a float.
// #12292 part 2: takes the stamp as stored (`last_real_stamps` values are f64).
pub fn state_of(last_at: Option<f64>, now: i64, parked: bool) -> &'static str {
    let age = |t: f64| now as f64 - t;
    let s = match last_at {
        None => "stale",
        Some(t) if age(t) <= MOVING_S as f64 => "moving",
        Some(t) if age(t) <= STALE_S as f64 => "quiet",
        Some(_) => "stale",
    };
    if parked && s != "moving" { "parked" } else { s }
}

/// `aliases(item_id, data)`: the item id, `il` and `task`, when each is an
/// IL or dashboard id, without repeats.
pub fn aliases(item_id: &str, data: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let cands = [
        Some(item_id),
        data.get("il").and_then(Value::as_str),
        data.get("task").and_then(Value::as_str),
    ];
    for v in cands.into_iter().flatten() {
        if (is_il_id(v) || is_dash_id(v)) && !out.iter().any(|o| o == v) {
            out.push(v.to_owned());
        }
    }
    out
}
