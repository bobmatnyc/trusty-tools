//! The SessionStart hook's reminders line and digest guard, raising where the Python does.
//!
//! Why: `datg.hook_output` wraps the reminders line in `try/except Exception: rl = ""`
//! and the digest in `try/except Exception: dig = rl`, so a ledger shape the
//! Python raises on drops the line (or the digest). The lenient
//! [`super::remind::listing`] prints those shapes instead (#12298 S3 review).
//! What: [`footer`] is `il_remind.footer_line(il_remind.unacked(st, now))`
//! after its `Reminders (ack): ` label, `None` where the Python raises;
//! [`digest_raises`] says whether `_digest_sections` raises on a task line.
//! Source: Architect `scripts/il_remind.py` 176-243 and `scripts/datg.py`
//! 1794-1797, 1854-1862 at freeze 78fc1e2888 (#12298: re-frozen from 2b2096bf06).
//! Test: `hook_golden_replays_against_the_port` (`start-reminder-without-n`,
//! `start-reminder-bad-at`, `start-task-without-id`, `start-reminder-sort-raises`,
//! `start-digest-raises`, `start-digest-raises-after-reminders`).

use super::dispatch::{index, items, py_lt, str_of};
use super::json::Json;
use super::time::{Shape, strptime};
use crate::hooks::pending_dedupe::short;
use crate::pyval::from_json;

/// `il_remind.FOOTER_MAX`.
const FOOTER_MAX: usize = 5;
/// `il_remind.FOOTER_NOTE`, cut by `msg_limits.short`.
const FOOTER_NOTE: usize = 120;

/// `il_remind.of(task)`: `task.get("reminders") or []`, iterated. A truthy
/// non-list raises: a non-dict task has no `.get`, a number is not iterable,
/// and a str or dict yields str elements that `r["state"]` cannot index.
fn of(t: &Json) -> Option<&[Json]> {
    let Json::Obj(_) = t else { return None };
    match t.get("reminders").filter(|r| r.truthy()) {
        None => Some(&[]),
        Some(Json::Arr(a)) => Some(a),
        Some(_) => None,
    }
}

/// `_dt(s)`: `strptime(s, FMT)`; `None` where it raises (a non-str or an unparsed time).
fn dt(at: &Json) -> Option<i64> {
    strptime(at.as_str()?, Shape::Minute)
}

/// Python `a == b` for JSON values: numbers by value, containers by element.
fn py_eq(a: &Json, b: &Json) -> bool {
    let num = |v: &Json| match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    match (a, b) {
        (Json::Arr(x), Json::Arr(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Json::Obj(x), Json::Obj(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// Tuple `a < b`: the first unequal pair decides; `None` where `<` raises.
fn tuple_lt(a: &[&Json], b: &[&Json]) -> Option<bool> {
    match a.iter().zip(b).find(|(p, q)| !py_eq(p, q)) {
        Some((p, q)) => py_lt(p, q).ok(),
        None => Some(a.len() < b.len()),
    }
}

/// `sorted(keys)` as a stable insertion sort over `<` (as `dispatch::top_goal`
/// does); `None` where a comparison raises.
fn sorted_by_key<T>(rows: Vec<(Vec<&Json>, T)>) -> Option<Vec<T>> {
    let mut out: Vec<(Vec<&Json>, T)> = Vec::with_capacity(rows.len());
    for (k, v) in rows {
        let mut at = out.len();
        while at > 0 && tuple_lt(&k, &out[at - 1].0)? {
            at -= 1;
        }
        out.insert(at, (k, v));
    }
    Some(out.into_iter().map(|(_, v)| v).collect())
}

/// `il_remind.unacked(st, now)` as `(task id, n, note)`, oldest first; `None` where it raises.
fn unacked(st: &Json, now: f64) -> Option<Vec<(&Json, &Json, &Json)>> {
    let mut rows = Vec::new();
    for t in items(st, "tasks").ok()? {
        for r in of(t)? {
            let state = index(r, "state").ok()?;
            if state.as_str() == Some("done") {
                continue;
            }
            let due = match state.as_str() {
                Some("fired") => true,
                Some("pending") => (dt(index(r, "at").ok()?)? as f64) <= now,
                _ => false,
            };
            if !due {
                continue;
            }
            // `_row`: `task["id"]`, `r["n"]`, `r["at"]`, `r["note"]` (`r["state"]` is read above).
            let id = index(t, "id").ok()?;
            let n = index(r, "n").ok()?;
            let at = index(r, "at").ok()?;
            let note = index(r, "note").ok()?;
            rows.push((vec![at, id, n], (id, n, note)));
        }
    }
    sorted_by_key(rows)
}

/// `footer_line(unacked(st, now))` after its label: at most [`FOOTER_MAX`]
/// `<task>#<n> <note>` joined by ` · `, then `+N more`; `Some("")` for no rows,
/// `None` where the Python raises (so the hook drops the line).
pub(crate) fn footer(st: &Json, now: f64) -> Option<String> {
    let rows = unacked(st, now)?;
    let mut parts: Vec<String> = rows
        .iter()
        .take(FOOTER_MAX)
        .map(|(id, n, note)| {
            let note = short(&from_json(note), FOOTER_NOTE);
            format!("{}#{} {note}", str_of(id), str_of(n))
        })
        .collect();
    if rows.len() > FOOTER_MAX {
        parts.push(format!("+{} more", rows.len() - FOOTER_MAX));
    }
    Some(parts.join(" \u{b7} "))
}

/// `il_remind.lines(task)` raises: a live reminder without `state`, `at`, `n`
/// or `note`, or `at` values `<` cannot order.
fn lines_raise(t: &Json) -> Option<()> {
    let mut live = Vec::new();
    for r in of(t)? {
        if index(r, "state").ok()?.as_str() != Some("done") {
            live.push((vec![index(r, "at").ok()?], r));
        }
    }
    for r in sorted_by_key(live)? {
        for k in ["n", "at", "state", "note"] {
            index(r, k).ok()?;
        }
    }
    Some(())
}

/// Whether `_digest_sections` raises on a task line: a task without `status`,
/// or a task not done without `id`, `goal` or `title`, or whose reminder lines
/// raise. The other sections are not modelled; [`super::build_digest`] is lenient there.
pub(crate) fn digest_raises(st: &Json) -> bool {
    let check = || -> Option<()> {
        for t in items(st, "tasks").ok()? {
            if index(t, "status").ok()?.as_str() == Some("done") {
                continue;
            }
            for k in ["id", "goal", "title"] {
                index(t, k).ok()?;
            }
            lines_raise(t)?;
        }
        Some(())
    };
    check().is_none()
}
