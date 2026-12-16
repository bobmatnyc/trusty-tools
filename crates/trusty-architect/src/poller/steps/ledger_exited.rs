//! #12301 wire-3c: `list_panes` and `exited_step`, in Rust.
//!
//! Why: `fleet-poll-ledger.py` ran `exited_step(state, list_panes(), now,
//! dry_run)` in Python; Dt7 retired Decision F2, so it moves behind the
//! Rust [`super::ledger_fleet::RustFleetPoll`].
//! What: [`pane_rows`] is `fleet-poll.list_panes()`: one `list-panes -a`
//! with [`LIST_FORMAT`], each row split like `line.split("\t", 5)`, a row of
//! 4 or 5 fields padded with `""`, as dicts keyed `session pane cmd active
//! path dead`. [`exit_reason`] and [`exited`] are the script's functions of
//! those names: every `tm-` session record in the dashboard store's
//! `sessions` collection that is not skipped, parked or a test fixture and
//! whose panes show no Claude raises one `session_exited` alert and, live,
//! is written `state "exited"` with a stable `Exited: <reason> (detected
//! HH:MMZ)` status; one whose pane runs Claude again is reset to `idle`. The
//! detected time lives in `state["exited"]`, set only when the step got
//! through every record. A `now` before 2020, or a store that cannot be
//! listed, is an `exited step ERROR` line, no alert and no state change; a
//! failed record write is its own ERROR line and the step goes on.
//! Departures, each marked at its site: the skip set is the environment's
//! (#12433, `poller::skip::skip_sessions`), not the frozen fixed names; a non-blank
//! `list-panes` row with fewer than 4 fields fails the call (#11543), where
//! the script drops it and would then report that pane's session as gone; a
//! tmux that cannot start or times out keeps the Rust error text; a truthy
//! non-string `at` in `state["exited"]` is a `TypeError`.
//! Test: `exited_step_marks_writes_and_alerts_live`,
//! `exited_step_dry_run_alerts_without_writing`,
//! `exited_step_recovers_a_session_running_again`,
//! `exited_step_store_error_logs_and_leaves_state`,
//! `exited_step_refuses_a_clock_before_2020`,
//! `exited_step_write_error_fails_the_step_and_retries_with_the_same_at`,
//! `list_panes_failure_fails_the_step_and_leaves_state`,
//! `list_panes_pads_short_rows_and_keeps_any_pane_field`,
//! `exit_reason_reads_gone_dead_shell_and_claude` (tests/ledger_wire3c.rs).

use std::path::Path;

use super::ledger_dash::{DashDeps, class_line};
use super::ledger_fleet::{Raised, raised, to_json};
use crate::classify::alert;
use crate::classify::alerts::iso;
use crate::error::TmuxError;
use crate::il::json::{Json, obj};
use crate::poller::pyfmt::py_float_repr;
use crate::poller::{LIST_FORMAT, is_shell};
use crate::pyjson_load::PyValue;
use crate::pystr::splitlines;
use crate::pyval::{from_json, get, py_str, type_name};
use crate::quiet::is_test_fixture_session;
use crate::tmux::Tmux;

/// `MIN_SANE_NOW`: 2020-01-01Z; an earlier `now` is a clock bug or a test.
pub const MIN_SANE_NOW: f64 = 1_577_836_800.0;
/// The pane dict keys, in `list_panes` order.
const KEYS: [&str; 6] = ["session", "pane", "cmd", "active", "path", "dead"];

/// `TmuxError(f"{args[0]}: {stderr[:200]}")` for a tmux call that failed.
fn tmux_raised(e: &TmuxError) -> Raised {
    let message = match e {
        TmuxError::Failed { verb, stderr, .. } => format!("{verb}: {stderr}"),
        // #12301: departure: a tmux that cannot start or times out keeps the Rust error text.
        other => format!("list-panes: {other}"),
    };
    raised("TmuxError", &message)
}

/// Why: `list_panes()`, the panes `exited_step` reads.
/// What: see the module docs; a failed call is a `TmuxError`.
/// Test: `list_panes_pads_short_rows_and_keeps_any_pane_field`,
/// `list_panes_failure_fails_the_step_and_leaves_state`.
pub fn pane_rows(tmux: &dyn Tmux) -> Result<Json, Raised> {
    let out = tmux
        .run(&["list-panes", "-a", "-F", LIST_FORMAT])
        .map_err(|e| tmux_raised(&e))?;
    let mut rows = Vec::new();
    for line in splitlines(&out) {
        let mut parts: Vec<&str> = line.splitn(6, '\t').collect();
        if parts.len() < 4 {
            // #12301: departure: an unreadable row fails the call (#11543), never a "gone" session.
            if !line.trim().is_empty() {
                let msg = format!("list-panes: unreadable row {line:?}");
                return Err(raised("TmuxError", &msg));
            }
            continue;
        }
        parts.resize(6, "");
        let pairs = KEYS.iter().zip(parts);
        rows.push(Json::Obj(
            pairs
                .map(|(k, v)| ((*k).to_owned(), Json::Str(v.to_owned())))
                .collect(),
        ));
    }
    Ok(Json::Arr(rows))
}

/// Why: `exit_reason(session_panes)`; why a recorded session is down.
/// What: no panes is `tmux session gone`; every pane dead (`dead == "1"`) is
/// `pane dead`; the front live pane (the first with `active == "11"`, else
/// the first) running a shell is `pane runs <cmd>, not Claude`; else `None`.
/// Test: `exit_reason_reads_gone_dead_shell_and_claude`.
pub fn exit_reason(panes: &[&Json]) -> Option<String> {
    if panes.is_empty() {
        return Some("tmux session gone".to_owned());
    }
    let live: Vec<&Json> = panes
        .iter()
        .copied()
        .filter(|p| p.get("dead").and_then(Json::as_str) != Some("1"))
        .collect();
    let Some(first) = live.first() else {
        return Some("pane dead".to_owned());
    };
    let front = live
        .iter()
        .find(|p| p.get("active").and_then(Json::as_str) == Some("11"))
        .unwrap_or(first);
    let cmd = front.s("cmd");
    is_shell(cmd).then(|| format!("pane runs {cmd}, not Claude"))
}

/// `'<type>' object has no attribute 'get'` for a value that is not a dict.
fn no_get(v: &Json) -> Raised {
    let class = type_name(&from_json(v));
    raised(
        "AttributeError",
        &format!("'{class}' object has no attribute 'get'"),
    )
}

/// `state.get("exited", {}).get(name, {}).get("at")` when truthy.
fn prev_at(state: &Json, name: &str) -> Result<Option<String>, Raised> {
    let Some(prev) = state.get("exited") else {
        return Ok(None);
    };
    if !matches!(prev, Json::Obj(_)) {
        return Err(no_get(prev));
    }
    let Some(entry) = prev.get(name) else {
        return Ok(None);
    };
    if !matches!(entry, Json::Obj(_)) {
        return Err(no_get(entry));
    }
    match entry.get("at") {
        Some(Json::Str(at)) if !at.is_empty() => Ok(Some(at.clone())),
        // #12301: departure: a truthy non-string `at` is a TypeError (the script slices a list).
        Some(v) if v.truthy() => Err(raised("TypeError", "exited 'at' is not a string")),
        _ => Ok(None),
    }
}

/// `at[11:16]`, the `HH:MM` of an ISO time.
fn hhmm(at: &str) -> String {
    at.chars().skip(11).take(5).collect()
}

/// The two-field store patch `exited_step` writes, with `updated`.
fn patch(state: &str, status: &str, now: f64) -> PyValue {
    let s = |v: &str| PyValue::Str(v.to_owned());
    PyValue::Dict(vec![
        ("state".to_owned(), s(state)),
        ("status".to_owned(), s(status)),
        ("updated".to_owned(), s(&iso(now))),
    ])
}

/// Why: `exited_step(state, panes, now, dry_run)`; one alert per exit, and
/// the dashboard record says so.
/// What: see the module docs. `skip` is the skip set; `dry` writes nothing.
/// Test: `exited_step_marks_writes_and_alerts_live`,
/// `exited_step_dry_run_alerts_without_writing`,
/// `exited_step_recovers_a_session_running_again`,
/// `exited_step_store_error_logs_and_leaves_state`,
/// `exited_step_refuses_a_clock_before_2020`.
///
/// # Errors
/// What the script lets through: a pane row or record that is not a dict,
/// a pane without `session`, a bad `state["exited"]` shape.
#[allow(clippy::too_many_arguments)]
pub fn exited(
    d: &DashDeps<'_>,
    checkout: &Path,
    skip: &[String],
    state: &mut Json,
    panes: &Json,
    now: f64,
    dry: bool,
    logged: &mut Vec<String>,
) -> Result<Vec<Json>, Raised> {
    if now < MIN_SANE_NOW {
        let now = py_float_repr(now);
        logged.push(format!(
            "exited step ERROR now={now} is before 2020; refusing to write"
        ));
        return Ok(Vec::new());
    }
    let coll = PyValue::Str("sessions".to_owned());
    let read = d
        .open(checkout, Some("poller"))
        .and_then(|s| Ok((s.list_docs(&coll, None, None, false, None)?, s)));
    let (docs, store) = match read {
        Ok(found) => found,
        Err(e) => {
            logged.push(format!("exited step ERROR {}", class_line(&e)));
            return Ok(Vec::new());
        }
    };
    let rows = panes
        .as_arr()
        .ok_or_else(|| raised("TypeError", "panes is not a list"))?;
    let mut by: Vec<(String, Vec<&Json>)> = Vec::new();
    for p in rows {
        let session = p
            .get("session")
            .ok_or_else(|| raised("KeyError", "'session'"))?;
        let session = session.py_str();
        match by.iter_mut().find(|(s, _)| *s == session) {
            Some((_, list)) => list.push(p),
            None => by.push((session, vec![p])),
        }
    }
    let (mut kept, mut out) = (Json::Obj(Vec::new()), Vec::new());
    for doc in &docs {
        let data = &doc.data;
        if !matches!(data, PyValue::Dict(_)) {
            let class = type_name(data);
            let msg = format!("'{class}' object has no attribute 'get'");
            return Err(raised("AttributeError", &msg));
        }
        let name = get(data, "name").map(py_str).unwrap_or_default();
        let rec_state = get(data, "state").and_then(|v| match v {
            PyValue::Str(s) => Some(s.as_str()),
            _ => None,
        });
        // #12301: departure: the skip set is the environment's (#12433), not the frozen names.
        if !name.starts_with("tm-")
            || skip.contains(&name)
            || rec_state == Some("parked")
            || is_test_fixture_session(&name)
        {
            continue;
        }
        let mine: &[&Json] = by
            .iter()
            .find(|(s, _)| *s == name)
            .map_or(&[][..], |(_, l)| l.as_slice());
        let id = PyValue::Str(doc.id.clone());
        let Some(reason) = exit_reason(mine) else {
            if rec_state == Some("exited") && !dry {
                let status = format!("Running again (detected {}Z)", hhmm(&iso(now)));
                let p = patch("idle", &status, now);
                if let Err(e) = store.update(&coll, &id, Some(&p), None, None) {
                    let line = format!("exited step recover {} ERROR {}", doc.id, class_line(&e));
                    logged.push(line);
                }
            }
            continue;
        };
        let at = prev_at(state, &name)?.unwrap_or_else(|| iso(now));
        kept.set(&name, obj([("at", Json::Str(at.clone()))]));
        let status = format!("Exited: {reason} (detected {}Z)", hhmm(&at));
        let rec_status = get(data, "status");
        let same = rec_state == Some("exited")
            && matches!(rec_status, Some(PyValue::Str(s)) if *s == status);
        if !same && !dry {
            let p = patch("exited", &status, now);
            if let Err(e) = store.update(&coll, &id, Some(&p), None, None) {
                let line = format!("exited step write {} ERROR {}", doc.id, class_line(&e));
                logged.push(line);
            }
        }
        let detail = format!("{name} exited: {reason}");
        let fp = format!("{}@{at}", doc.id);
        let mut a = alert("session_exited", &fp, &detail, "", "", now);
        a.display = format!("[fleet] {name} exited: {reason} (detected {}Z)", hhmm(&at));
        out.push(to_json(&a));
    }
    state.set("exited", kept);
    Ok(out)
}
