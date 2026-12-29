//! The eight gates of `ctx-cycle.py` (#12289).
//!
//! Why: a `/clear` is only safe when the IL holds everything the session
//! needs and the pane is idle; every gate must pass, every time.
//! What: [`il_gates`] runs gates 1-3, 7 and 8 from the IL, `datg fresh`,
//! `ctx-cycle.jsonl` and the schedule; [`pane_gates`] runs gates 4-6 from
//! three pane captures five seconds apart. Each gate is `{n, name, ok, detail}`.
//! Test: `tests/ctxcycle_parity.rs` (the `gate-*` and `il-fresh-*` cases),
//! `owed_exact_names_the_first_vague_entry`, `gate7_fails_closed_on_an_unreadable_cycle_log`.

use crate::classify::parse_pane;
use crate::ctxwatch::{Thresholds, parse_iso_value, py_str, read_il, state_path_for};
use crate::il::json::Json;

use super::{Cx, Fail, py_len, repr};

/// Values the owed gate refuses as not exact.
const VAGUE: [&str; 10] = [
    "", "latest", "main", "master", "head", "current", "tbd", "?", "n/a", "none",
];
/// Pane reads per gate check, and the seconds between them.
const TURN_CHECKS: usize = 3;
const TURN_GAP: u64 = 5;
/// The row steps `cli::steps` sets before its `clear` step. #13289: gate 7
/// counts any other step, so a missing or unknown one fails closed.
pub(super) const BEFORE_CLEAR: [&str; 5] = ["start", "gates", "snapshot", "checkpoint", "regate"];

/// One gate's result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Gate {
    pub(crate) n: u8,
    pub(crate) name: &'static str,
    pub(crate) ok: bool,
    pub(crate) detail: String,
}

impl Gate {
    /// `f"{n} {name}: {detail}"`, the logged form of a failed gate.
    pub(crate) fn line(&self) -> String {
        format!("{} {}: {}", self.n, self.name, self.detail)
    }
}

fn gate(n: u8, name: &'static str, ok: bool, detail: impl Into<String>) -> Gate {
    Gate {
        n,
        name,
        ok,
        detail: detail.into(),
    }
}

/// `str(v)[:n]` by characters.
fn cut(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// `owed_exact(il)`: gate 2.
pub(crate) fn owed_exact(il: &Json) -> (bool, String) {
    if il.get("owed_none") == Some(&Json::Bool(true)) {
        return (true, "owed_none".into());
    }
    let owed = match il.get("owed") {
        Some(Json::Arr(a)) if !a.is_empty() => a,
        _ => {
            return (
                false,
                "owed missing (record exact values or owed_none)".into(),
            );
        }
    };
    for o in owed {
        let exact = matches!(o, Json::Obj(_)) && {
            let check = py_str(Some(o.get("check").unwrap_or(&Json::Str(String::new()))));
            let expect = py_str(Some(o.get("expect").unwrap_or(&Json::Str(String::new()))));
            !crate::pystr::strip(&check).is_empty()
                && !VAGUE.contains(&crate::pystr::strip(&expect).to_lowercase().as_str())
        };
        if !exact {
            return (
                false,
                format!("owed entry without an exact value: {}", cut(&repr(o), 80)),
            );
        }
    }
    (true, format!("{} owed with exact values", owed.len()))
}

/// `il_fresh(entry, il, readable, rc, out, now, max_age)`: gate 1, naming
/// the first real cause.
pub(crate) fn il_fresh(
    entry: &Json,
    il: &Json,
    readable: bool,
    rc: i32,
    out: &str,
    now: f64,
    max_age: f64,
) -> Result<(bool, String), Fail> {
    let path = state_path_for(entry)?;
    let shown = path.display();
    if !readable {
        return Ok((
            false,
            format!("state file unreadable or missing: {shown} (datg fresh rc={rc})"),
        ));
    }
    let written = match il.get("written_epoch") {
        Some(Json::Int(n)) => Some(*n as f64),
        Some(Json::Float(f)) => Some(*f),
        _ => parse_iso_value(il.get("written_at")),
    };
    let Some(written) = written else {
        let shown_at = il.get("written_at").map_or_else(|| "None".to_owned(), repr);
        return Ok((
            false,
            format!(
                "session.written_at {shown_at} missing or unparseable in {shown}: the PM has not written its IL (datg fresh rc={rc})"
            ),
        ));
    };
    let age = (now - written).trunc() as i64;
    if rc != 0 {
        let said = cut(crate::pystr::strip(out), 120);
        let said = if said.is_empty() {
            "no output".to_owned()
        } else {
            said
        };
        return Ok((
            false,
            format!("datg fresh rc={rc}: {said}; written {age}s ago"),
        ));
    }
    if age as f64 > max_age {
        return Ok((
            false,
            format!(
                "IL written {age}s ago, limit {}s: ask the PM to write its IL",
                max_age.trunc() as i64
            ),
        ));
    }
    Ok((true, format!("fresh, written {age}s ago")))
}

/// `x in (v or [])` for the schedule's name lists.
fn listed(v: Option<&Json>, x: &str) -> Result<bool, Fail> {
    match v {
        None => Ok(false),
        Some(l) if !l.truthy() => Ok(false),
        Some(Json::Arr(a)) => Ok(a.iter().any(|i| i.as_str() == Some(x))),
        Some(Json::Str(s)) => Ok(s.contains(x)),
        Some(Json::Obj(m)) => Ok(m.iter().any(|(k, _)| k == x)),
        Some(_) => Err(Fail::Fatal(
            "TypeError: argument of type 'int' is not iterable".into(),
        )),
    }
}

/// Gate 7, `rate-limit`: this session's live cycles that reached the `/clear`
/// step in the last hour and day.
///
/// Why: #12289 D6: the script read an unreadable log as no clears and a row
/// whose `ts` does not parse as 1970, so both passed the limit (fail open).
/// #13289: departure: the script counts only exit 0, so a cycle that keeps
/// failing after `/clear` never reaches the limit there.
/// What: counts the rows of `ctx-cycle.jsonl` for `name` with `live` true
/// and a `step` not in [`BEFORE_CLEAR`], whatever the `exit`, against
/// `rate_per_hour` and `rate_per_day`. A read error
/// other than NotFound (warned once), or any such row without a parsable
/// `ts`, fails the gate. A line that is not a JSON object is still skipped.
/// Test: `gate7_fails_closed_on_an_unreadable_cycle_log`,
/// `gate7_fails_closed_on_a_live_row_without_a_parsable_ts`,
/// `gate7_fails_closed_at_the_regate_before_clear`,
/// `gate7_counts_every_live_row_that_reached_the_clear_step`,
/// `gate7_stops_the_cycle_after_one_that_cleared_and_failed`.
fn rate_limit(cx: &Cx<'_>, name: &str, th: &Thresholds, now: f64) -> Result<Gate, Fail> {
    let fail = |detail: String| -> Result<Gate, Fail> { Ok(gate(7, "rate-limit", false, detail)) };
    let rows = match cx.try_read_jsonl(&cx.p.jsonl) {
        Ok(rows) => rows,
        Err(e) => {
            let shown = cx.p.jsonl.display();
            cx.warn(&format!(
                "{shown} is unreadable ({e}); gate 7 rate-limit fails closed"
            ));
            return fail(format!("{shown} is unreadable: clears cannot be counted"));
        }
    };
    let (mut stamps, mut bad) = (Vec::new(), 0usize);
    for r in rows.iter().filter(|r| {
        r.get("session").and_then(Json::as_str) == Some(name)
            && r.get("live").is_some_and(Json::truthy)
            && !r
                .get("step")
                .and_then(Json::as_str)
                .is_some_and(|s| BEFORE_CLEAR.contains(&s))
    }) {
        match parse_iso_value(r.get("ts")) {
            Some(t) => stamps.push(t),
            None => bad += 1,
        }
    }
    if bad > 0 {
        return fail(format!(
            "{bad} live clear row(s) without a parsable ts: clears cannot be counted"
        ));
    }
    let hour = stamps.iter().filter(|t| now - **t < 3600.0).count();
    let day = stamps.iter().filter(|t| now - **t < 86400.0).count();
    let ok = (hour as f64) < th.num("rate_per_hour")? && (day as f64) < th.num("rate_per_day")?;
    Ok(gate(
        7,
        "rate-limit",
        ok,
        format!("{hour} clears in 60 min, {day} in 24 h"),
    ))
}

/// `il_gates(entry, sched, th, now, signal)`: gates 1-3, 7 and 8, and the IL.
pub(crate) fn il_gates(
    cx: &Cx<'_>,
    entry: &Json,
    sched: &Json,
    th: &Thresholds,
    now: f64,
) -> Result<(Vec<Gate>, Json), Fail> {
    let name = entry.s("name").to_owned();
    let project = entry.s("project").to_owned();
    let sink = cx.sink();
    let (il, readable) = read_il(entry, &sink)?;
    let mut g = Vec::new();
    let (rc, out) = super::steps::datg(cx, entry, &project, &["fresh"])?;
    let (ok, why) = il_fresh(entry, &il, readable, rc, &out, now, th.num("il_max_age_s")?)?;
    g.push(gate(1, "il-fresh", ok, why));
    let (ok, why) = owed_exact(&il);
    g.push(gate(2, "owed-exact", ok, why));
    let crons = matches!(il.get("crons"), Some(Json::Arr(_)));
    g.push(gate(
        3,
        "crons-recorded",
        crons,
        if crons {
            "crons listed"
        } else {
            "session.crons missing"
        },
    ));
    g.push(rate_limit(cx, &name, th, now)?);
    let blocked = listed(sched.get("paused_sessions"), &name)?
        || listed(sched.get("do_not_clear"), &name)?
        || listed(sched.get("do_not_clear"), &project)?;
    let ok = entry.get("enabled") == Some(&Json::Bool(true)) && !blocked;
    g.push(gate(
        8,
        "enabled-not-paused",
        ok,
        if ok {
            "enabled"
        } else {
            "disabled, paused or do_not_clear"
        },
    ));
    Ok((g, il))
}

/// `pane_gates(session, il)`: gates 4-6 from three captures `TURN_GAP` apart.
pub(crate) fn pane_gates(cx: &Cx<'_>, session: &str, il: &Json) -> Result<Vec<Gate>, Fail> {
    let agents = il.get("agents").is_some_and(Json::truthy);
    let (mut turn, mut pane_agents) = (false, 0usize);
    let mut info = None;
    for i in 0..TURN_CHECKS {
        let p = parse_pane(&super::pane::capture(cx, session, true)?);
        turn = turn || p.turn_active;
        pane_agents = pane_agents.max(p.agents);
        info = Some(p);
        if i < TURN_CHECKS - 1 {
            cx.sleep(TURN_GAP);
        }
    }
    let info = info.ok_or_else(|| Fail::Fatal("TypeError: no pane read".into()))?;
    let n_agents = py_len(il.get("agents"))?;
    let turn_text = if turn { "True" } else { "False" };
    let box_state = info.box_reading.as_str();
    Ok(vec![
        gate(
            4,
            "no-agent-no-tool",
            !agents && !turn && pane_agents == 0,
            format!("il agents={n_agents}, pane agents={pane_agents}, turn_active={turn_text}"),
        ),
        gate(
            5,
            "input-box",
            matches!(box_state, "empty" | "suggestion"),
            format!("box={box_state}"),
        ),
        gate(
            6,
            "no-dialog",
            info.dialog.is_none(),
            if info.dialog.is_some() {
                "dialog open"
            } else {
                "none"
            },
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(text: &str) -> Json {
        Json::parse(text).expect("json")
    }

    #[test]
    fn owed_exact_names_the_first_vague_entry() {
        assert_eq!(
            owed_exact(&j(r#"{"owed_none": true}"#)),
            (true, "owed_none".into())
        );
        assert!(!owed_exact(&j(r#"{"owed": []}"#)).0);
        let (ok, why) = owed_exact(&j(r#"{"owed": [{"check": "x", "expect": " HEAD "}]}"#));
        assert!(!ok);
        assert_eq!(
            why,
            "owed entry without an exact value: {'check': 'x', 'expect': ' HEAD '}"
        );
        assert!(!owed_exact(&j(r#"{"owed": [{"check": "x"}]}"#)).0);
        assert!(!owed_exact(&j(r#"{"owed": ["x"]}"#)).0);
        assert_eq!(
            owed_exact(&j(r#"{"owed": [{"check": "x", "expect": 7}]}"#)),
            (true, "1 owed with exact values".into())
        );
    }
}
