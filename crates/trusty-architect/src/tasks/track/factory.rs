//! `factory_tasks.py`: one recurring dashboard task per factory session.
//!
//! Why: each factory session carries a task of its standing actions, and
//! the Architect checks it runs on its cadence (IN0035).
//! What: the rules ([`parse_cadence`], [`summarize`], [`is_factory_report`],
//! [`run_state`], [`window_pct`], [`run_progress`], [`session_active`]), the run detection
//! [`last_done_msg`], [`check`] (advance each factory item from its newest
//! `done` report, list the overdue ones) and [`seed`] (one task per factory
//! session that has none). Both return the store writes they would make as
//! [`DashWrite`]s; [`record_dash_writes`] appends them to
//! `<shadow>/dashboard-writes.jsonl` only (#12293), so no dashboard store is
//! written until the poller flip. The cue sender is in `factory_send`.
//! Rig values (extra factory sessions, sender aliases, per-session actions,
//! the owner label) come from [`FactoryRig`].
//! Departure: a factory item missing `session` or `cadence`, or a
//! `pm-messages.jsonl` line naming the session that is JSON but not an
//! object, is an error (the script raised).
//! Test: `factory_rules_match_python`, `factory_check_matches_python`,
//! `factory_seed_matches_python`.
// #12293: W3d2 tasks part 2.

use std::path::Path;

pub use super::drive_io::{DashWrite, record_dash_writes};
use super::drive_io::{gm_iso, num};
use super::steer::Item;
use crate::il::json::{Json, obj};
use crate::pystr::{is_space, is_word, splitlines, strip};
use crate::pystrptime::strptime;

/// One factory cycle (seconds).
pub const CYCLE_S: f64 = 3600.0;
/// Overdue after two cycles past the due time.
pub const GRACE_S: f64 = 2.0 * CYCLE_S;
/// The tail of `pm-messages.jsonl` a run is looked for in.
pub const TAIL_BYTES: u64 = 2_000_000;
/// The longest run summary.
pub const SUMMARY_MAX: usize = 90;
/// `COMMON_ACTIONS`.
pub const COMMON_ACTIONS: [&str; 6] = [
    "Review every open issue and open PR on its boards and repos; drive each to Done or raise it to the Architect",
    "Adversarially review issues it did not file before working them (confirmed: work it; uncertain: raise it)",
    "Check issue milestone, relationships and status on each item it touches",
    "Review open GitHub Discussions and raise new ones in its IL",
    "Post the daily GitHub Project status update on each board it works (or report it has none)",
    "Send the Architect one `done` line with the counts",
];
const FACTORY_DONE: [&str; 4] = ["done", "closed", "parked", "archived"];

/// The rig values the script hard-codes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactoryRig {
    /// The owner's label in the cue and the seeded detail.
    pub owner_label: String,
    /// `FACTORY_EXTRA`: factory sessions that are not yet a factory goal.
    pub extra: Vec<String>,
    /// `SENDER_ALIASES`: other sender names a session's runs report under.
    pub aliases: Vec<(String, Vec<String>)>,
    /// `ACTIONS`: per-session standing actions ([`COMMON_ACTIONS`] otherwise).
    pub actions: Vec<(String, Vec<String>)>,
}

impl FactoryRig {
    fn names(&self, session: &str) -> Vec<String> {
        let mut out = vec![session.to_owned()];
        if let Some((_, a)) = self.aliases.iter().find(|(s, _)| s == session) {
            out.extend(a.iter().cloned());
        }
        out
    }

    /// The standing actions of `session`.
    pub fn actions_of(&self, session: &str) -> Vec<String> {
        self.actions.iter().find(|(s, _)| s == session).map_or_else(
            || COMMON_ACTIONS.map(str::to_owned).to_vec(),
            |(_, a)| a.clone(),
        )
    }
}

/// `parse_cadence(c)`: hours for `daily`, `2x-daily` or `<N>h` (N > 0).
///
/// # Errors
/// `bad factory cadence <repr>` (the script's `ValueError`).
pub fn parse_cadence(c: &Json) -> Result<i64, String> {
    let bad = || {
        let r = match c {
            Json::Str(s) => crate::pystr::py_repr(s),
            other => other.py_str(),
        };
        format!("bad factory cadence {r}")
    };
    let Json::Str(s) = c else { return Err(bad()) };
    match s.as_str() {
        "daily" => return Ok(24),
        "2x-daily" => return Ok(12),
        _ => {}
    }
    let n = s
        .strip_suffix('h')
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        .and_then(|d| d.parse::<i64>().ok())
        .filter(|n| *n > 0);
    n.ok_or_else(bad)
}

/// `epoch(s)`: `%Y-%m-%dT%H:%M:%SZ`, else with `.%f`; `None` otherwise.
pub fn epoch(s: Option<&Json>) -> Option<f64> {
    let s = s?.as_str()?;
    strptime(s, "%Y-%m-%dT%H:%M:%SZ")
        .or_else(|| strptime(s, "%Y-%m-%dT%H:%M:%S.%fZ"))
        .map(|(us, _)| us as f64 / 1e6)
}

/// `(?i)\bfactory\b` over `str(text or "")`.
pub fn is_factory_report(text: Option<&Json>) -> bool {
    let t = text
        .filter(|v| v.truthy())
        .map_or_else(String::new, Json::py_str);
    let cs: Vec<char> = t.chars().collect();
    let pat: Vec<char> = "factory".chars().collect();
    (0..cs.len()).any(|i| {
        i + pat.len() <= cs.len()
            && (i == 0 || !is_word(cs[i - 1]))
            && cs.get(i + pat.len()).is_none_or(|c| !is_word(*c))
            && pat
                .iter()
                .zip(&cs[i..])
                .all(|(p, c)| c.is_ascii() && c.to_ascii_lowercase() == *p)
    })
}

/// One pattern letter of `summary` under `re.IGNORECASE` (U+017F folds to `s`).
fn ci_eq(c: char, p: char) -> bool {
    c.to_lowercase().eq(p.to_lowercase()) || (p == 's' && c == '\u{17f}')
}

/// `re.match(r"(?i)summary\s*:\s*(.+)$", line).group(1).strip()`.
fn summary_line(line: &str) -> Option<String> {
    let cs: Vec<char> = line.chars().collect();
    let pat: Vec<char> = "summary".chars().collect();
    if cs.len() < pat.len() || !pat.iter().zip(&cs).all(|(p, c)| ci_eq(*c, *p)) {
        return None;
    }
    let mut i = pat.len();
    while cs.get(i).is_some_and(|c| is_space(*c)) {
        i += 1;
    }
    if cs.get(i) != Some(&':') || i + 1 >= cs.len() {
        return None;
    }
    let rest: String = cs[i + 1..].iter().collect();
    Some(strip(&rest).to_owned())
}

/// Why: a factory task's title is the current state of its newest run.
/// What: `summarize(text)`: a leading `summary: <line>`, else the first
/// sentence of the first non-blank line, cut to [`SUMMARY_MAX`] at a word.
/// Test: `factory_rules_match_python`.
pub fn summarize(text: &str) -> String {
    let lines: Vec<&str> = splitlines(text)
        .into_iter()
        .map(strip)
        .filter(|l| !l.is_empty())
        .collect();
    let Some(first) = lines.first() else {
        return String::new();
    };
    let one = summary_line(first).unwrap_or_else(|| {
        let cs: Vec<char> = first.chars().collect();
        let cut = (1..cs.len())
            .find(|&k| is_space(cs[k]) && matches!(cs[k - 1], '.' | '!' | '?'))
            .unwrap_or(cs.len());
        let head: String = cs[..cut].iter().collect();
        strip(&head).trim_end_matches('.').to_owned()
    });
    if one.chars().count() <= SUMMARY_MAX {
        return one;
    }
    let head: String = one.chars().take(SUMMARY_MAX - 1).collect();
    let word = head.rsplit_once(' ').map_or(head.as_str(), |(a, _)| a);
    format!(
        "{}\u{2026}",
        word.trim_end_matches([',', ';', ':', '-', ' '])
    )
}

/// `run_state(f, now)`: `waiting`, `overdue` or `moving`.
pub fn run_state(f: &Json, now: f64) -> &'static str {
    if !f.get("last_run_at").is_some_and(Json::truthy) {
        return "waiting";
    }
    match epoch(f.get("next_due")) {
        Some(due) if now > due => "overdue",
        _ => "moving",
    }
}

/// Why: `window_pct(f, now)`, the Tasks view's bar for a factory task's
/// current cadence window (#12299).
/// What: 100 while [`run_state`] is `moving`, else 0.
/// Test: `window_pct_matches_python` (tests/views_parity.rs).
pub fn window_pct(f: &Json, now: f64) -> i64 {
    if run_state(f, now) == "moving" {
        100
    } else {
        0
    }
}

/// `run_progress(state, now)`.
pub fn run_progress(state: &str, now: f64) -> Json {
    let done = state == "moving";
    let basis = if done {
        "this cadence's factory run reported"
    } else if state == "waiting" {
        "no factory run reported yet"
    } else {
        "run overdue"
    };
    obj([
        ("pct", Json::Int(if done { 100 } else { 0 })),
        ("estimated_at", gm_iso(now).into()),
        ("confidence", "high".into()),
        ("basis", basis.into()),
    ])
}

/// `is_factory(doc)`: an open task with a `factory` object.
pub fn is_factory(d: &Json) -> bool {
    d.s("kind") == "task"
        && d.get("status").and_then(Json::as_str) == Some("open")
        && matches!(d.get("factory"), Some(Json::Obj(_)))
}

/// `session_active(store, name)`: the first session document named `name`
/// is not Parked or Exited; no document means active.
pub fn session_active(sessions: &[Item], name: &str) -> bool {
    sessions
        .iter()
        .find(|d| d.data.get("name").and_then(Json::as_str) == Some(name))
        .is_none_or(|d| {
            let st = d
                .data
                .get("status")
                .filter(|s| s.truthy())
                .map_or_else(String::new, Json::py_str);
            !(st.starts_with("Parked") || st.starts_with("Exited"))
        })
}

/// Why: a run is the newest `done` report from the session that names the
/// factory run, timestamped by the MCP server.
/// What: `last_done_msg(session, inbox)` over the last [`TAIL_BYTES`] of
/// `pm-messages.jsonl`: `(epoch, text)` or `None` (also for an unreadable file).
/// Test: `factory_rules_match_python`.
///
/// # Errors
/// A line naming the session that is JSON but not an object.
pub fn last_done_msg(
    session: &str,
    inbox: &Path,
    rig: &FactoryRig,
) -> Result<Option<(f64, String)>, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let path = inbox.join("pm-messages.jsonl");
    let Ok(mut f) = std::fs::File::open(&path) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let read = f
        .seek(SeekFrom::End(0))
        .and_then(|size| f.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES))))
        .and_then(|_| f.read_to_end(&mut bytes));
    if read.is_err() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&bytes);
    let names = rig.names(session);
    let mcp: Vec<String> = names.iter().map(|n| format!("mcp:{n}")).collect();
    let mut best: Option<(f64, String)> = None;
    for ln in splitlines(&text) {
        if !names.iter().any(|n| ln.contains(n.as_str())) {
            continue;
        }
        let Ok(r) = Json::parse(ln) else { continue };
        if !matches!(r, Json::Obj(_)) {
            return Err(format!(
                "AttributeError: a {} line in {}",
                r.dump(),
                path.display()
            ));
        }
        let ses = r.get("session").and_then(Json::as_str);
        let snd = r.get("sender").and_then(Json::as_str);
        let by_session = ses.is_some_and(|s| names.iter().chain(&mcp).any(|n| n == s));
        let by_sender = snd.is_some_and(|s| names.iter().any(|n| n == s));
        if r.get("kind").and_then(Json::as_str) != Some("done") || !(by_session || by_sender) {
            continue;
        }
        if !is_factory_report(r.get("text")) {
            continue;
        }
        if let Some(t) = epoch(r.get("ts"))
            && best.as_ref().is_none_or(|b| t > b.0)
        {
            let body = r
                .get("text")
                .filter(|v| v.truthy())
                .map_or_else(String::new, Json::py_str);
            best = Some((t, body));
        }
    }
    Ok(best)
}

fn placeholder(title: Option<&Json>, session: &str) -> bool {
    let t = title
        .filter(|v| v.truthy())
        .map_or_else(String::new, Json::py_str);
    t.is_empty() || t == format!("{session}: no run reported yet") || t.starts_with("Factory run (")
}

fn titled(m: &(f64, String), session: &str) -> String {
    let s = summarize(&m.1);
    if s.is_empty() {
        format!("{session}: run reported, no summary")
    } else {
        s
    }
}

fn field<'a>(f: &'a Json, key: &str, id: &str) -> Result<&'a Json, String> {
    f.get(key)
        .ok_or_else(|| format!("KeyError: {id} factory has no {key:?}"))
}

/// What [`check`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Check {
    /// `(item id, session, next_due)`, sorted.
    pub overdue: Vec<(String, String, String)>,
    /// The item updates (empty when not writing).
    pub writes: Vec<DashWrite>,
}

/// Why: the deterministic per-cycle check the poller runs.
/// What: `check(now, root, inbox, write)` with the store replaced by
/// `items` and `sessions`: a newer run moves `last_run_at` / `next_due`
/// and the title, a placeholder title takes the newest run's summary, the
/// state and progress follow, and an item past `next_due + GRACE_S` whose
/// session is active is overdue.
/// Test: `factory_check_matches_python`.
///
/// # Errors
/// A factory item without `session` or `cadence`, or [`last_done_msg`].
pub fn check(
    now: f64,
    items: &[Item],
    sessions: &[Item],
    inbox: &Path,
    rig: &FactoryRig,
    write: bool,
) -> Result<Check, String> {
    let mut out = Check::default();
    for doc in items.iter().filter(|d| is_factory(&d.data)) {
        let d = &doc.data;
        let orig = d.get("factory").cloned().unwrap_or(Json::Null);
        let mut f = orig.clone();
        let Ok(hours) = parse_cadence(field(&f, "cadence", &doc.id)?) else {
            continue;
        };
        let session = field(&f, "session", &doc.id)?.py_str();
        let seen = last_done_msg(&session, inbox, rig)?;
        let prev = f
            .get("last_run_at")
            .filter(|v| v.truthy())
            .and_then(|v| epoch(Some(v)));
        let mut patch = Json::Obj(Vec::new());
        if let Some(m) = &seen
            && prev.is_none_or(|p| m.0 > p)
            && m.0 <= now
        {
            f.set("last_run_at", gm_iso(m.0));
            f.set("next_due", gm_iso(m.0 + hours as f64 * 3600.0));
            patch.set("progress_at", gm_iso(now));
            patch.set("title", titled(m, &session));
        }
        if let Some(m) = &seen
            && m.0 <= now
            && patch.get("title").is_none()
            && placeholder(d.get("title"), &session)
        {
            patch.set("title", titled(m, &session));
        }
        let state = run_state(&f, now);
        if f.get("state").and_then(Json::as_str) != Some(state) {
            f.set("state", state);
        }
        let prog = run_progress(state, now);
        let pct_same = match d.get("progress") {
            Some(p @ Json::Obj(_)) => p.get("pct").and_then(num) == prog.get("pct").and_then(num),
            _ => false,
        };
        if !pct_same {
            patch.set("progress", prog);
        }
        if write && (patch.truthy() || f != orig) {
            patch.set("factory", f.clone());
            patch.set("updated", gm_iso(now));
            out.writes.push(DashWrite {
                op: "update",
                coll: "items",
                id: doc.id.clone(),
                version: doc.version,
                data: patch,
            });
        }
        if let Some(due) = epoch(f.get("next_due"))
            && now > due + GRACE_S
            && session_active(sessions, &session)
        {
            out.overdue
                .push((doc.id.clone(), session, f.s("next_due").to_owned()));
        }
    }
    out.overdue.sort();
    Ok(out)
}

/// `factory_sessions(store)`: sessions of live factory goals, then the
/// rig's extra ones; duplicates dropped.
pub fn factory_sessions(goals: &[Item], rig: &FactoryRig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let live = goals.iter().filter(|g| {
        g.data.s("kind") == "factory"
            && !g
                .data
                .get("lifecycle")
                .and_then(Json::as_str)
                .is_some_and(|l| FACTORY_DONE.contains(&l))
    });
    let names = live
        .flat_map(|g| {
            g.data
                .arr("sessions")
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
        })
        .chain(rig.extra.iter().cloned());
    for n in names {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// `session_goal(store, name)`: the session document's `G..` goal, else the
/// live goal whose sessions name it.
pub fn session_goal(sessions: &[Item], goals: &[Item], name: &str) -> Option<String> {
    for d in sessions
        .iter()
        .filter(|d| d.data.get("name").and_then(Json::as_str) == Some(name))
    {
        let g = d
            .data
            .get("goal")
            .filter(|v| v.truthy())
            .map_or_else(String::new, Json::py_str);
        let gid = g.split(' ').next().unwrap_or_default();
        if gid.chars().count() == 3 && gid.starts_with('G') {
            return Some(gid.to_owned());
        }
    }
    goals
        .iter()
        .find(|g| {
            g.data
                .arr("sessions")
                .iter()
                .any(|s| s.as_str() == Some(name))
                && !g
                    .data
                    .get("lifecycle")
                    .and_then(Json::as_str)
                    .is_some_and(|l| FACTORY_DONE.contains(&l))
        })
        .map(|g| g.id.clone())
}

/// What [`seed`] made: `(id, session)` pairs and the planned writes.
pub type Seeded = (Vec<(String, String)>, Vec<DashWrite>);

/// The store as `seed` reads it.
pub struct Store<'a> {
    /// `items`.
    pub items: &'a [Item],
    /// `sessions`.
    pub sessions: &'a [Item],
    /// `goals`.
    pub goals: &'a [Item],
}

/// Why: every factory session carries exactly one standing task.
/// What: `seed(now, root, cadence, dry_run)`: for each factory session with
/// no factory item and an active session, a new open task (title from its
/// newest run, `next_due` one cadence after it or after now); ids come from
/// `next_id` in order. Returns `(created, writes)`; a dry run plans no write.
/// Test: `factory_seed_matches_python`.
///
/// # Errors
/// A bad cadence, [`last_done_msg`], or no free id.
pub fn seed(
    now: f64,
    store: &Store<'_>,
    cadence: &str,
    dry_run: bool,
    inbox: &Path,
    rig: &FactoryRig,
    next_id: &mut dyn FnMut() -> Option<String>,
) -> Result<Seeded, String> {
    let hours = parse_cadence(&Json::Str(cadence.to_owned()))?;
    let have: Vec<String> = store
        .items
        .iter()
        .filter(|d| is_factory(&d.data))
        .filter_map(|d| {
            d.data
                .get("factory")
                .and_then(|f| f.get("session"))
                .map(Json::py_str)
        })
        .collect();
    let (mut made, mut writes) = (Vec::new(), Vec::new());
    for name in factory_sessions(store.goals, rig) {
        if have.contains(&name) || !session_active(store.sessions, &name) {
            continue;
        }
        let seen = last_done_msg(&name, inbox, rig)?;
        let title = match &seen {
            Some(m) => titled(m, &name),
            None => format!("{name}: no run reported yet"),
        };
        let mut f = obj([
            ("session", name.as_str().into()),
            (
                "actions",
                Json::Arr(rig.actions_of(&name).into_iter().map(Json::Str).collect()),
            ),
            ("cadence", cadence.into()),
            (
                "last_run_at",
                seen.as_ref().map_or(Json::Null, |m| gm_iso(m.0).into()),
            ),
            (
                "next_due",
                gm_iso(seen.as_ref().map_or(now, |m| m.0) + hours as f64 * 3600.0).into(),
            ),
        ]);
        let mut data = obj([
            ("kind", "task".into()),
            ("status", "open".into()),
            ("session", name.as_str().into()),
            ("goal", session_goal(store.sessions, store.goals, &name).map_or(Json::Null, Json::Str)),
            ("projects", Json::Arr(vec!["architect".into()])),
            ("rank", Json::Int(0)),
            ("title", title.into()),
            ("created", gm_iso(now).into()),
            ("updated", gm_iso(now).into()),
            (
                "detail",
                format!(
                    "Standing factory task ({} IN0035). The Architect checks it runs on its cadence; it never closes.",
                    rig.owner_label
                )
                .into(),
            ),
            // The script's literal holds `factory` here; `progress_at` follows it.
            ("factory", Json::Null),
        ]);
        if seen.is_some() {
            data.set("progress_at", gm_iso(now));
        }
        let state = run_state(&f, now);
        f.set("state", state);
        data.set("factory", f);
        data.set("progress", run_progress(state, now));
        let nid = next_id().ok_or_else(|| "StoreError: no free T ids".to_owned())?;
        made.push((nid.clone(), name.clone()));
        if !dry_run {
            writes.push(DashWrite {
                op: "set",
                coll: "items",
                id: nid,
                version: 0,
                data,
            });
        }
    }
    Ok((made, writes))
}
