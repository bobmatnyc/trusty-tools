//! `work_driver.py`: the deterministic work cue for idle PM panes.
//!
//! Why: idle PMs got work only when a judgement pass remembered them; the
//! cue must follow fixed gates so every send and skip has a logged reason.
//! What: [`unblocked_work`] and [`skipped_by_name`] are the pure rules;
//! [`plan`] is `work_driver.step` over an injected prior state and
//! [`DriverPorts`] (IL reads, the box-empty probe, the sender), returning
//! the log lines, the next state and the alerts. [`step`] runs [`plan`] on
//! the trial store: it reads and writes `work-driver-state.json` and
//! appends `work-driver.jsonl` only under a [`ShadowRoot`] until the poller
//! flip (#12293). No real sender is wired: a caller passes its own
//! [`DriverPorts`]. Skip globs and owner names come from [`DriverRig`].
//! Departures (fail closed, #12293): a state file that does not parse, is
//! not an object, or holds a pane record whose `sent` or `maxed_alerted` is
//! malformed fails the step before any pane is cued (the script read a bad
//! file as empty, which forgets the 24 h cap, and raised on a bad record
//! mid-cycle, after earlier panes were cued and before the save). The state
//! is saved before the log line, so a failed append never drops a send.
//! Test: `work_driver_matches_python`, `work_driver_corrupt_state_fails_closed`,
//! `work_driver_corrupt_later_pane_fails_before_any_send`,
//! `work_driver_write_failure_is_an_error`, `unblocked_work_matches_python`.
// #12293: W3d2 tasks part 2.

use super::drive_io::{append_lines, atomic_write, dumps, fnmatchcase, gm_iso, num, read_state};
use super::shadow::ShadowRoot;
use crate::il::json::{Json, obj};

/// A PM idle this long (seconds) may get the cue.
pub const IDLE_MIN_S: f64 = 600.0;
/// No cue at or above this weekly percent.
pub const PROJECTION_MAX: f64 = 95.0;
/// Cues per session per [`WINDOW_S`].
pub const MAX_CUES: usize = 3;
/// The cap window.
pub const WINDOW_S: f64 = 24.0 * 3600.0;
/// The text typed into an idle pane.
pub const CUE: &str = "[Architect relay] Work driver: you are idle with unblocked work in your IL. Take your highest-ranked unblocked item and run it to a pin ask; no polling (block on a PID), sonnet for routine agents. If nothing is unblocked, reply with one line saying why.";

/// The rig values the script hard-codes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverRig {
    /// `SKIP_GLOBS`: sessions never cued.
    pub skip_globs: Vec<String>,
    /// `OWNER_WHO`: `waiting_on.who` values (lower case) that block an item.
    pub owner_who: Vec<String>,
}

/// `skipped_by_name(session)`.
pub fn skipped_by_name(session: &str, rig: &DriverRig) -> bool {
    rig.skip_globs.iter().any(|g| fnmatchcase(session, g))
}

fn objs(v: Option<&Json>) -> Vec<&Json> {
    v.and_then(Json::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|x| matches!(x, Json::Obj(_)))
        .collect()
}

/// Why: a PM only gets the cue for work that does not wait on the owner.
/// What: `unblocked_work(il_state)`: open/running tasks plus owed rows that
/// no owner `waiting_on` row names (by id, ref or check, case-folded).
/// Test: `unblocked_work_matches_python`.
pub fn unblocked_work(il: &Json, rig: &DriverRig) -> (usize, String) {
    let ses = il.get("session").filter(|s| matches!(s, Json::Obj(_)));
    let owner_text = objs(ses.and_then(|s| s.get("waiting_on")))
        .into_iter()
        .filter(|w| {
            let who = w.get("who").map(py_text).unwrap_or_default();
            rig.owner_who.contains(&who.to_lowercase())
        })
        .map(|w| w.get("what").map(py_text).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let blocked = |keys: &[Option<&Json>]| {
        keys.iter().any(|k| {
            k.filter(|v| v.truthy())
                .is_some_and(|v| owner_text.contains(&py_text(v).to_lowercase()))
        })
    };
    let tasks: Vec<&Json> = objs(il.get("tasks"))
        .into_iter()
        .filter(|t| matches!(t.s("status"), "open" | "running"))
        .collect();
    let owed = objs(ses.and_then(|s| s.get("owed")));
    let free = tasks.iter().filter(|t| !blocked(&[t.get("id")])).count()
        + owed
            .iter()
            .filter(|o| !blocked(&[o.get("ref"), o.get("check")]))
            .count();
    if free > 0 {
        return (
            free,
            format!(
                "{free} unblocked of {} tasks, {} owed",
                tasks.len(),
                owed.len()
            ),
        );
    }
    let why = if tasks.is_empty() && owed.is_empty() {
        "no open task or owed item".to_owned()
    } else {
        format!(
            "{} open tasks, {} owed, none unblocked",
            tasks.len(),
            owed.len()
        )
    };
    (0, why)
}

/// `str(v or "")`.
fn py_text(v: &Json) -> String {
    if v.truthy() {
        v.py_str()
    } else {
        String::new()
    }
}

/// `il_unblocked`: an absent or non-object ledger is 0 (fail closed).
pub fn il_unblocked(il: Option<&Json>, rig: &DriverRig) -> (usize, String) {
    match il {
        Some(st @ Json::Obj(_)) => unblocked_work(st, rig),
        _ => (0, "IL missing or unreadable".to_owned()),
    }
}

/// The multi-account reading (`weekly_multi`).
#[derive(Debug, Clone, PartialEq)]
pub struct Multi {
    /// The current account's weekly percent, `None` when unknown.
    pub pct: Option<f64>,
    /// Weekly capacity left across accounts, in points.
    pub left: f64,
}

/// The gates the poller reads once per cycle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Gates {
    /// The stored builder band (`None` prints as `None`).
    pub band: Option<String>,
    /// The weekly projection at reset.
    pub projection: Option<f64>,
    /// Multi-account mode; replaces the projection gate when set.
    pub multi: Option<Multi>,
    /// Quiet sessions.
    pub quiet: Vec<String>,
}

/// What the step asks of the poller.
pub trait DriverPorts {
    /// `il_unblocked_fn(session)`.
    fn il_unblocked(&mut self, session: &str) -> (usize, String);
    /// `il_stamp_fn(session)`; `None` = unknown (no gate).
    fn il_stamp(&mut self, session: &str) -> Option<f64>;
    /// The box-empty probe, run just before a send.
    fn idle_now(&mut self, session: &str) -> bool;
    /// Types `text` into `session`: `(ok, message)`.
    fn send(&mut self, session: &str, text: &str) -> (bool, String);
}

/// One `make_alert(kind, fingerprint, detail, session)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// `work_driver_maxed`.
    pub kind: String,
    /// `<session>@<window number>`.
    pub fingerprint: String,
    /// The alert text.
    pub detail: String,
    /// The session.
    pub session: String,
}

/// What one cycle decided.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOut {
    /// The alerts to raise.
    pub alerts: Vec<Alert>,
    /// The `work-driver.jsonl` lines (written unless dry).
    pub log: Vec<String>,
    /// The next state.
    pub state: Json,
    /// What a dry run prints.
    pub printed: Vec<String>,
}

fn num_or_err(v: &Json, what: &str) -> Result<f64, String> {
    num(v).ok_or_else(|| format!("TypeError: {what} is {}", v.dump()))
}

/// Why: a bad record met mid-cycle would raise after an earlier pane was
/// cued, and that send would never be saved (#12293).
/// What: checks every pane's prior record up front: `sent`, when truthy, is
/// an array of numbers; `maxed_alerted`, when truthy, is a number. The
/// script checked `maxed_alerted` only at the cap, so this is stricter.
/// Test: `work_driver_corrupt_later_pane_fails_before_any_send`.
fn validate(state: &Json, panes: &[(String, Option<f64>)]) -> Result<(), String> {
    for (session, _) in panes {
        let Some(rec @ Json::Obj(_)) = state.get(session) else {
            continue;
        };
        match rec.get("sent").filter(|v| v.truthy()) {
            None => {}
            Some(Json::Arr(a)) => {
                for t in a {
                    num_or_err(t, "sent")?;
                }
            }
            Some(v) => return Err(format!("TypeError: {session}.sent is {}", v.dump())),
        }
        if let Some(v) = rec.get("maxed_alerted").filter(|v| v.truthy()) {
            num_or_err(v, "maxed_alerted")?;
        }
    }
    Ok(())
}

fn same_num(v: Option<&Json>, x: f64) -> bool {
    v.and_then(num).is_some_and(|n| n == x)
}

/// Why: one poll cycle of the work driver, with every side effect injected.
/// What: `work_driver.step` up to its file writes: the gates in the
/// script's order, one skip line per episode and reason, the 24 h cap with
/// one `work_driver_maxed` alert per window, the send through `ports`.
/// `panes` is `[(session, idle_since or None)]`.
/// Test: `work_driver_matches_python`,
/// `work_driver_corrupt_later_pane_fails_before_any_send`.
///
/// # Errors
/// A non-object state, or a pane record whose `sent` or `maxed_alerted` is
/// malformed (the script raised `TypeError`); checked before any send.
pub fn plan(
    now: f64,
    panes: &[(String, Option<f64>)],
    gates: &Gates,
    ports: &mut dyn DriverPorts,
    prior: Json,
    dry_run: bool,
    rig: &DriverRig,
) -> Result<StepOut, String> {
    let mut state = match prior {
        Json::Obj(_) => prior,
        other => {
            return Err(format!(
                "work-driver state is not an object: {}",
                other.dump()
            ));
        }
    };
    // #12293: every record is checked before the first send, so no error
    // can surface after a pane was cued.
    validate(&state, panes)?;
    let (mut alerts, mut lines) = (Vec::new(), Vec::new());
    let ts = gm_iso(now);
    for (session, since) in panes {
        let mut rec = match state.get(session) {
            Some(r @ Json::Obj(_)) => r.clone(),
            _ => Json::Obj(Vec::new()),
        };
        let mut sent = Vec::new();
        let prior_sent = match rec.get("sent").filter(|v| v.truthy()) {
            None => &[][..],
            Some(Json::Arr(a)) => a.as_slice(),
            Some(v) => return Err(format!("TypeError: sent is {}", v.dump())),
        };
        for t in prior_sent {
            if now - num_or_err(t, "sent")? < WINDOW_S {
                sent.push(t.clone());
            }
        }
        rec.set("sent", Json::Arr(sent));
        let r = cycle(
            now,
            session,
            *since,
            gates,
            ports,
            &mut rec,
            dry_run,
            rig,
            &mut alerts,
        )?;
        if let Some((outcome, why, extra)) = r {
            let mut line = obj([
                ("ts", ts.as_str().into()),
                ("session", session.as_str().into()),
                ("outcome", outcome.into()),
                ("reason", why.into()),
            ]);
            for (k, v) in extra {
                line.set(k, v);
            }
            lines.push(dumps(&line));
        }
        state.set(session, rec);
    }
    if let Json::Obj(m) = &mut state {
        m.retain(|(k, v)| {
            panes.iter().any(|(s, _)| s == k)
                || (matches!(v, Json::Obj(_)) && v.get("sent").is_some_and(Json::truthy))
        });
    }
    let printed = if dry_run {
        lines.iter().map(|l| format!("  work-driver {l}")).collect()
    } else {
        Vec::new()
    };
    Ok(StepOut {
        alerts,
        log: lines,
        state,
        printed,
    })
}

type Note = Option<(&'static str, String, Vec<(&'static str, Json)>)>;

/// One pane: the line to log, if any.
#[allow(clippy::too_many_arguments)]
fn cycle(
    now: f64,
    session: &str,
    since: Option<f64>,
    gates: &Gates,
    ports: &mut dyn DriverPorts,
    rec: &mut Json,
    dry_run: bool,
    rig: &DriverRig,
    alerts: &mut Vec<Alert>,
) -> Result<Note, String> {
    let Some(since) = since else {
        rec.remove("episode"); // activity: re-armed
        return Ok(None);
    };
    let idle_s = now - since;
    let ep = since.trunc();
    if !same_num(rec.get("episode"), ep) {
        rec.set("episode", Json::Int(ep as i64));
        rec.set("sent_ep", false);
        rec.set("logged", Json::Null);
    }
    if idle_s < IDLE_MIN_S || rec.get("sent_ep").is_some_and(Json::truthy) {
        return Ok(None);
    }
    let skip = |rec: &mut Json, reason: String| -> Note {
        if rec.get("logged").and_then(Json::as_str) == Some(reason.as_str()) {
            return None;
        }
        rec.set("logged", reason.as_str());
        Some(("skip", reason, vec![("dry_run", Json::Bool(dry_run))]))
    };
    let band = gates.band.as_deref();
    let reason = if skipped_by_name(session, rig) {
        Some("skip_list".to_owned())
    } else if gates.quiet.iter().any(|q| q == session) {
        Some("quiet_session".to_owned())
    } else if band != Some("open") {
        Some(format!("band_not_open ({})", band.unwrap_or("None")))
    } else if let Some(m) = &gates.multi {
        match m.pct {
            None => Some("projection_unknown".to_owned()),
            Some(p) if p >= PROJECTION_MAX => Some(format!(
                "weekly {p:.0}% >= {PROJECTION_MAX:.0}% (switch account)"
            )),
            Some(_) if m.left <= 0.0 || m.left.is_nan() => {
                Some("no capacity across accounts".to_owned())
            }
            Some(_) => None,
        }
    } else {
        match gates.projection {
            None => Some("projection_unknown".to_owned()),
            Some(p) if p >= PROJECTION_MAX => {
                Some(format!("projection {p:.0}% >= {PROJECTION_MAX:.0}%"))
            }
            Some(_) => None,
        }
    };
    if let Some(r) = reason {
        return Ok(skip(rec, r));
    }
    let (n, why) = ports.il_unblocked(session);
    let stamp = ports.il_stamp(session);
    if n < 1 {
        return Ok(skip(rec, format!("no_unblocked_work ({why})")));
    }
    if let Some(s) = stamp
        && same_num(rec.get("cue_stamp"), s)
    {
        return Ok(skip(rec, "il_unchanged_since_last_cue".to_owned()));
    }
    if rec.arr("sent").len() >= MAX_CUES {
        let note = skip(rec, format!("cap {MAX_CUES}/24h"));
        let last = match rec.get("maxed_alerted").filter(|v| v.truthy()) {
            None => None,
            Some(v) => Some(num_or_err(v, "maxed_alerted")?),
        };
        if last.is_none_or(|t| now - t >= WINDOW_S) {
            rec.set("maxed_alerted", Json::Float(now));
            alerts.push(Alert {
                kind: "work_driver_maxed".to_owned(),
                fingerprint: format!("{session}@{}", (now / WINDOW_S).floor() as i64),
                detail: format!(
                    "{session}: work cue sent {MAX_CUES} times in 24 h; no more until the window clears"
                ),
                session: session.to_owned(),
            });
        }
        return Ok(note);
    }
    if dry_run {
        return Ok(skip(rec, format!("would_send ({why})")));
    }
    if !ports.idle_now(session) {
        return Ok(None); // box not empty right now: retry next cycle, no log
    }
    let (ok, msg) = ports.send(session, CUE);
    // A failed send counts toward the cap.
    rec.arr_or_insert("sent").push(Json::Float(now));
    rec.set("sent_ep", true);
    rec.set("cue_stamp", stamp.map_or(Json::Null, Json::Float));
    let result: String = msg.chars().take(120).collect();
    Ok(Some((
        if ok { "sent" } else { "failed" },
        why,
        vec![
            ("result", result.into()),
            ("idle_min", Json::Int((idle_s / 60.0).floor() as i64)),
        ],
    )))
}

/// Why: the step the poller will run, writing only the trial store.
/// What: reads `<shadow>/work-driver-state.json` (absent = `{}`), runs
/// [`plan`], then (unless dry) replaces the state and appends the log lines,
/// in that order, so a failed append never drops a counted send.
/// Test: `work_driver_matches_python`, `work_driver_write_failure_is_an_error`.
///
/// # Errors
/// An unreadable or corrupt state or a [`plan`] error (both before any
/// send), or a failed write (the script swallowed it).
#[allow(clippy::too_many_arguments)]
pub fn step(
    shadow: &ShadowRoot,
    now: f64,
    panes: &[(String, Option<f64>)],
    gates: &Gates,
    ports: &mut dyn DriverPorts,
    dry_run: bool,
    rig: &DriverRig,
) -> Result<StepOut, String> {
    // #12293: a corrupt state fails closed: reading it as {} would reset the cap.
    let prior = read_state(&shadow.work_driver_state())?.unwrap_or(Json::Obj(Vec::new()));
    let out = plan(now, panes, gates, ports, prior, dry_run, rig)?;
    if !dry_run {
        // #12293: the state first: it holds the sends the 24 h cap counts.
        atomic_write(&shadow.work_driver_state(), &dumps(&out.state))?;
        append_lines(&shadow.work_driver_log(), &out.log)?;
    }
    Ok(out)
}
