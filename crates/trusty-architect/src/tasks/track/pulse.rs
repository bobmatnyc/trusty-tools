//! `task_pulse.py`'s rules: the time readers, `resolve`, the distrust
//! flags, the `reported` record and the dashboard plan.
//!
//! Why: a hand-back's strict tag reports a task's progress; the pulse labels
//! the PM's figures "reported, unverified" and flags the suspicious ones,
//! and never touches `progress`, status or closing.
//! What: [`epoch`] (`task_pulse_io.epoch`), [`iso_m`], [`sender_of`],
//! [`resolve`] (a tag to its live dashboard item and IL task, over the
//! items and a ledger lookup the caller supplies), [`flags_for`],
//! [`build_reported`], [`note_of`] and [`plan_dash`] (`write_dash` without
//! the store: the update is returned, pinned to the item's version).
//! Source: the bundled `task_pulse.py` and `task_pulse_io.py`.
//! Departure: [`epoch`] reads the forms `datetime.fromisoformat` takes
//! that the tracking files carry (date, `T` or space, `HH[:MM[:SS[.f]]]`,
//! an offset that is ignored as `.replace(tzinfo=utc)` ignores it); a
//! basic-format date (`20261120`) reads as `None`.
//! Departure (fail closed, #12471 item f): a per-ledger `state.json` that
//! cannot be read or parsed is [`Unresolved::Error`], for an IL tag and for
//! a dashboard tag whose item names an IL task. The script made the first
//! an orphan and silently dropped the IL note of the second, and in both
//! cases moved the cursor past the line; here the pass stops before it.
//! Test: `pulse_rules_match_python`,
//! `pulse_unreadable_il_ledger_holds_the_cursor`,
//! `pulse_unreadable_ledger_of_a_dashboard_task_holds_the_cursor`.
// #12293: W3d2, the task_pulse port.

use super::drive_io::gm_iso;
use super::iso::{clock, two};
use super::steer::Item;
use super::tag_pulse::Pulse;
use crate::il::json::{Json, obj};
use crate::pystr::is_digit;

/// One accepted pulse per task per this many seconds.
pub const RATE_S: f64 = 2.0 * 3600.0;

/// `epoch(s)`: `fromisoformat(str(s).replace("Z", ""))` read as UTC.
pub fn epoch(s: &str) -> Option<f64> {
    let s = s.replace('Z', "");
    let b = s.as_bytes();
    if b.len() < 10
        || !s.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || !b[..4].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let y = s[..4].parse::<i32>().ok()?;
    let date = chrono::NaiveDate::from_ymd_opt(
        y,
        u32::try_from(two(b, 5)?).ok()?,
        u32::try_from(two(b, 8)?).ok()?,
    )?;
    let days = date
        .signed_duration_since(chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?)
        .num_days();
    let mut secs = days as f64 * 86400.0;
    if b.len() > 10 {
        if !(b[10] == b'T' || b[10] == b' ') {
            return None;
        }
        let rest = &b[11..];
        let time = rest
            .iter()
            .position(|c| *c == b'+' || *c == b'-')
            .map_or(rest, |k| &rest[..k]);
        let (day, frac) = clock(time)?;
        secs += day as f64 + frac;
    }
    Some(secs)
}

/// `epoch` of an optional JSON value (`str(None)` reads as `None`).
pub fn epoch_of(v: Option<&Json>) -> Option<f64> {
    v.and_then(|v| epoch(&v.py_str()))
}

/// `iso_m(t)`: `%Y-%m-%dT%H:%MZ`.
pub fn iso_m(t: f64) -> String {
    chrono::DateTime::from_timestamp(t.floor() as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%MZ").to_string())
        .unwrap_or_default()
}

/// `sender_of(msg)`: `sender`, else `session`, else `?`, without `mcp:`.
pub fn sender_of(msg: &Json) -> String {
    let s = ["sender", "session"]
        .iter()
        .find_map(|k| msg.get(k).filter(|v| v.truthy()))
        .map_or_else(|| "?".to_owned(), Json::py_str);
    s.strip_prefix("mcp:").map_or(s.clone(), str::to_owned)
}

/// `datg.task_mmdd({"created": created})`.
fn task_mmdd(created: Option<&Json>) -> Option<String> {
    let c: Vec<char> = created
        .filter(|v| v.truthy())
        .map_or_else(String::new, Json::py_str)
        .chars()
        .collect();
    let digits = |r: std::ops::Range<usize>| {
        r.into_iter()
            .all(|i| c.get(i).is_some_and(|x| is_digit(*x)))
    };
    (digits(0..4)
        && c.get(4) == Some(&'-')
        && digits(5..7)
        && c.get(7) == Some(&'-')
        && digits(8..10))
    .then(|| c[5..7].iter().chain(&c[8..10]).collect())
}

/// A tag resolved to its live task.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The live IL task id, when one is open.
    pub il: Option<String>,
    /// The live IL task.
    pub il_task: Option<Json>,
    /// The open dashboard item.
    pub dash: Option<Item>,
}

/// A ledger lookup by code: `None` no ledger, `Some(Err)` unreadable.
pub type Ledger<'a> = dyn FnMut(&str) -> Option<Result<Json, String>> + 'a;

/// Why `resolve` found no live task to apply a tag to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// The tag names no live task: the line is an orphan.
    Orphan(String),
    /// A ledger could not be read: the line is retried, never skipped (#12471).
    Error(String),
}

fn il_task_of(state: &Json, id: &str) -> Option<Json> {
    state.arr("tasks").iter().find(|t| t.s("id") == id).cloned()
}

fn closed(t: &Json) -> bool {
    matches!(
        t.get("status").and_then(Json::as_str),
        Some("done" | "parked")
    )
}

/// Why: a tag applies only to a live task created on the day it names.
/// What: `resolve(cfg, store, tag, ts)` over `items`: an IL id needs its
/// ledger, an open task and a matching `@MMDD`; a dashboard id needs an
/// open, unparked task. A message older than the task is refused.
/// Test: `pulse_rules_match_python`.
///
/// # Errors
/// [`Unresolved::Orphan`] with the orphan reason, or
/// [`Unresolved::Error`] when a ledger lookup answered `Some(Err)`.
pub fn resolve(
    items: &[Item],
    ledger: &mut Ledger<'_>,
    tag: &Pulse,
    ts: f64,
) -> Result<Resolved, Unresolved> {
    let orphan = |s: String| Err(Unresolved::Orphan(s));
    let (dash, il, il_task, created) = if tag.kind == "il" {
        let code = tag.id.split('-').next().unwrap_or_default();
        let state = match ledger(code) {
            None => return orphan(format!("no ledger for code {code}")),
            // #12471: an unreadable ledger is an error that holds the cursor.
            Some(Err(e)) => return Err(Unresolved::Error(format!("ledger unreadable: {e}"))),
            Some(Ok(s)) => s,
        };
        let task = il_task_of(&state, &tag.id).filter(|t| !closed(t));
        let Some(task) = task else {
            return orphan(format!("unknown, closed or parked task {}", tag.id));
        };
        let dash = items
            .iter()
            .find(|d| {
                d.data.s("kind") == "task"
                    && d.data.get("il").and_then(Json::as_str) == Some(tag.id.as_str())
                    && d.data.get("status").and_then(Json::as_str) == Some("open")
            })
            .cloned();
        let created = task
            .get("created")
            .filter(|v| v.truthy())
            .or_else(|| dash.as_ref().and_then(|d| d.data.get("created")))
            .cloned();
        let stamp = tag.stamp.clone().unwrap_or_default();
        let Some(mmdd) = task_mmdd(created.as_ref()) else {
            return orphan(format!(
                "{} has no created stamp to check @{stamp} against",
                tag.id
            ));
        };
        if mmdd != stamp {
            return orphan(format!(
                "{0}@{stamp} but the live {0} was created @{mmdd} (reused id)",
                tag.id
            ));
        }
        (dash, Some(tag.id.clone()), Some(task), created)
    } else {
        let Some(d) = items.iter().find(|d| d.id == tag.id) else {
            return orphan(format!("no dashboard task {}", tag.id));
        };
        let x = &d.data;
        if x.s("kind") != "task"
            || x.get("status").and_then(Json::as_str) != Some("open")
            || x.get("parked").is_some_and(Json::truthy)
        {
            return orphan(format!("dashboard {} is not an open task", tag.id));
        }
        let il_id = x.get("il").filter(|v| v.truthy()).map(Json::py_str);
        let mut task = None;
        if let Some(id) = &il_id {
            let code = id.split('-').next().unwrap_or_default();
            match ledger(code) {
                Some(Ok(s)) => task = il_task_of(&s, id).filter(|t| !closed(t)),
                // #12471: the script read this as "no IL task" and dropped the note.
                Some(Err(e)) => return Err(Unresolved::Error(format!("ledger unreadable: {e}"))),
                None => {}
            }
        }
        (Some(d.clone()), il_id, task, x.get("created").cloned())
    };
    if let Some(c) = epoch_of(created.as_ref())
        && ts < c
    {
        let shown = created
            .as_ref()
            .map_or_else(|| "None".to_owned(), Json::py_str);
        return orphan(format!(
            "message {} is older than the task ({shown})",
            gm_iso(ts)
        ));
    }
    let live = il_task.as_ref().is_some_and(Json::truthy);
    Ok(Resolved {
        il: if live { il } else { None },
        il_task: if live { il_task } else { None },
        dash,
    })
}

/// Why: a PM's figure is distrusted when it rises without a signal, jumps,
/// or sits at 80-95 for a day.
/// What: `flags_for(old_rep, pct, last_signal, ts)`: `(flags, band_since)`.
/// Test: `pulse_rules_match_python`.
pub fn flags_for(
    old: &Json,
    pct: Option<i64>,
    last_signal: Option<&Json>,
    ts: f64,
) -> (Vec<String>, Option<String>) {
    let Some(pct) = pct else {
        let flags = old.arr("flags").iter().map(Json::py_str).collect();
        return (
            flags,
            old.get("band_since")
                .filter(|v| !matches!(v, Json::Null))
                .map(Json::py_str),
        );
    };
    let mut flags = Vec::new();
    let prev = old.get("pct").and_then(Json::as_i64);
    if prev.is_none_or(|p| pct > p) {
        let prev_at = prev.and_then(|_| epoch_of(old.get("at")));
        let sig = last_signal
            .filter(|v| v.truthy())
            .and_then(|v| epoch(&v.py_str()));
        if pct > 0 && (sig.is_none() || prev_at.is_some_and(|p| sig.is_some_and(|s| s <= p))) {
            flags.push("no_signal".to_owned());
        }
    }
    if prev.is_some_and(|p| pct - p >= 30) {
        flags.push("jump30".to_owned());
    }
    let mut since = None;
    if (80..=95).contains(&pct) {
        let keep = prev.is_some_and(|p| (80..=95).contains(&p))
            && old.get("band_since").is_some_and(Json::truthy);
        let s = if keep {
            old.get("band_since").map(Json::py_str).unwrap_or_default()
        } else {
            gm_iso(ts)
        };
        if epoch(&s).is_some_and(|e| ts - e >= 24.0 * 3600.0) {
            flags.push("stuck".to_owned());
        }
        since = Some(s);
    }
    (flags, since)
}

fn opt_str(v: &Option<String>) -> Option<Json> {
    v.as_ref().map(|s| Json::Str(s.clone()))
}

/// `build_reported(old, tag, sender, ts)`: the new `reported` object.
pub fn build_reported(old: &Json, tag: &Pulse, sender: &str, ts: f64) -> Json {
    let rep = old
        .get("reported")
        .filter(|v| v.truthy())
        .cloned()
        .unwrap_or(Json::Obj(Vec::new()));
    let (flags, since) = flags_for(&rep, tag.pct, old.get("last_signal_at"), ts);
    let keys = ["pct", "done", "est", "remaining"];
    let mut new = Json::Obj(
        rep.entries()
            .iter()
            .filter(|(k, _)| keys.contains(&k.as_str()))
            .cloned()
            .collect(),
    );
    let vals = [
        tag.pct.map(Json::Int),
        opt_str(&tag.done),
        opt_str(&tag.est),
        opt_str(&tag.remaining),
    ];
    for (k, v) in keys.iter().zip(vals) {
        if let Some(v) = v {
            new.set(k, v);
        }
    }
    new.set("by", sender);
    new.set("at", gm_iso(ts));
    new.set(
        "flags",
        Json::Arr(flags.into_iter().map(Json::Str).collect()),
    );
    new.set("label", format!("reported by {sender}, unverified"));
    if let Some(s) = since.filter(|s| !s.is_empty()) {
        new.set("band_since", s);
    }
    new
}

/// `note_of(sender, tag)`: the IL pulse note, 200 characters.
pub fn note_of(sender: &str, tag: &Pulse) -> String {
    let bits = [
        sender.to_owned(),
        tag.done
            .as_ref()
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |d| format!("done: {d}")),
        tag.remaining
            .as_ref()
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |d| format!("left: {d}")),
        tag.est
            .as_ref()
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |d| format!("est {d}")),
        tag.pct.map_or_else(String::new, |p| format!("{p}%")),
    ];
    let n = bits
        .into_iter()
        .filter(|b| !b.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if n.chars().count() <= 200 {
        return n;
    }
    format!("{}\u{2026}", n.chars().take(199).collect::<String>())
}

/// `write_dash`'s decision: the status, the record, and the patch to apply.
#[derive(Debug, Clone, PartialEq)]
pub struct DashPlan {
    /// `applied`, `unchanged`, `rate-limited`, `stale-msg` or `dry-run`.
    pub status: &'static str,
    /// The `reported` record (none for a refused message).
    pub rep: Option<Json>,
    /// The patch, pinned to the item's version (only for `applied`).
    pub patch: Option<Json>,
}

/// Why: a pulse is applied once per two hours, never from an older
/// message, and an unchanged figure is not rewritten.
/// What: `write_dash` over the item's current data; the store write is the
/// caller's (the trial store's dashboard log).
/// Test: `pulse_run_matches_python`.
pub fn plan_dash(old: &Json, tag: &Pulse, sender: &str, ts: f64, dry: bool) -> DashPlan {
    let refused = |status| DashPlan {
        status,
        rep: None,
        patch: None,
    };
    let rep_at = old.get("reported").and_then(|r| epoch_of(r.get("at")));
    let msg_at = epoch_of(old.get("last_msg_at"));
    if msg_at.is_some_and(|m| ts < m) {
        return refused("stale-msg");
    }
    if rep_at.is_some_and(|r| (0.0..RATE_S).contains(&(ts - r))) {
        return refused("rate-limited");
    }
    let rep = build_reported(old, tag, sender, ts);
    let no_at = |v: &Json| -> Vec<(String, Json)> {
        let mut e: Vec<_> = v
            .entries()
            .iter()
            .filter(|(k, _)| k != "at")
            .cloned()
            .collect();
        e.sort_by(|a, b| a.0.cmp(&b.0));
        e
    };
    let old_rep = old
        .get("reported")
        .filter(|v| v.truthy())
        .cloned()
        .unwrap_or(Json::Obj(Vec::new()));
    if no_at(&old_rep) == no_at(&rep) {
        return DashPlan {
            status: "unchanged",
            rep: Some(rep),
            patch: None,
        };
    }
    if dry {
        return DashPlan {
            status: "dry-run",
            rep: Some(rep),
            patch: None,
        };
    }
    let patch = obj([
        ("reported", rep.clone()),
        ("last_msg_at", gm_iso(ts).into()),
    ]);
    DashPlan {
        status: "applied",
        rep: Some(rep),
        patch: Some(patch),
    }
}
