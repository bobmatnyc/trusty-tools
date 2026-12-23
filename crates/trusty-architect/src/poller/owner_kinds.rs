//! The owner steps that read the other dashboard collections: `fleet-poll.py`'s
//! `owner_feedback_alerts`, `owner_unpark_alerts`, `owner_command_alerts`,
//! `owner_interactive_alerts`, `owner_effort_alerts` and `owner_steer_alerts`
//! (#11881).
//!
//! Why: each is an owner turn (a Feedback button, a park that came due, a
//! session command, Respond interactively, an effort tune, a steer or a page
//! ask) that must wake the Architect. Until #11881 only the live poller
//! raised them, so parity counted them apart (#11826 window 8).
//! What: [`owner_kind_alerts`] snapshots [`COLLECTIONS`] of the owner-queue
//! store, a read apart from the answers' `items` read so a bad document here
//! never blocks `owner_answer` (#10670). It takes the pending events of the
//! `owner_answers` port with the cycle's `now` and the ILIO split, then
//! builds the six kinds in `fleet-poll.py`'s order, kind, fingerprint
//! (`<id>@<at>`), detail and display as the script has them. Session and
//! pane are empty. A missing store root is no events.
//! Test: `tests/owner_kinds_11881.rs` (`owner_kinds_raise_with_the_poller_fingerprints`,
//! `owner_command_types_build_the_poller_displays`,
//! `failed_kinds_read_keeps_their_keys_and_spares_owner_answer`).

use crate::classify::{Alert, alert};
use crate::dashboard::pyanswers::{field, pending_of};
use crate::dashboard::{DashError, Store};
use crate::pyjson_load::PyValue;

use super::owner_answers::{AnswerStore, short};

/// The collections whose pending events carry the six kinds; `goals` holds
/// the goal steers `owner_steer_alerts` relays too.
pub const COLLECTIONS: [&str; 5] = ["items", "sessions", "effort_tunes", "il_steers", "goals"];

/// Dedup's key prefixes of the six kinds (session and pane are empty), kept
/// through a cycle whose read failed.
pub const KEYS: [&str; 6] = [
    "||owner_feedback|",
    "||owner_unpark_due|",
    "||owner_command|",
    "||owner_interactive|",
    "||owner_effort|",
    "||steer|",
];

/// `FEEDBACK_KIND`: the feedback `to` and what the item should have been.
const FEEDBACK_KIND: [(&str, &str); 3] = [
    ("question", "decision"),
    ("action", "ask"),
    ("task", "Architect task"),
];

/// Why: the cycle raises the six kinds, or keeps their keys when it cannot
/// read them.
/// What: adds [`owner_kind_alerts`] to `candidates`; on a failed read it logs
/// `owner kinds ERROR ...` (no alert, as the script logs only) and returns
/// `false`, so the caller keeps the [`KEYS`] through dedup.
/// Test: `failed_kinds_read_keeps_their_keys_and_spares_owner_answer`.
pub(crate) fn owner_kinds_step(
    config: &super::Config,
    now: f64,
    candidates: &mut Vec<Alert>,
    log: &mut Vec<String>,
) -> bool {
    let store = AnswerStore::from_env(&config.root, &|k| std::env::var(k).ok());
    match owner_kind_alerts(&store, now) {
        Ok(found) => {
            candidates.extend(found);
            true
        }
        Err(e) => {
            log.push(format!(
                "owner kinds ERROR {e}: {}; retrying next cycle",
                store.root.display()
            ));
            false
        }
    }
}

/// Python's `at[11:16] + "Z" if len(at) >= 16 else "?"`, in characters.
fn hhmm(at: &str) -> String {
    if at.chars().count() >= 16 {
        format!("{}Z", at.chars().skip(11).take(5).collect::<String>())
    } else {
        "?".to_owned()
    }
}

/// One pending event, read by key (`""` for a key it lacks).
struct Ev<'a>(&'a PyValue);

impl Ev<'_> {
    fn get(&self, k: &str) -> String {
        field(self.0, k).unwrap_or_default()
    }

    fn fp(&self) -> String {
        format!("{}@{}", self.get("id"), self.get("at"))
    }
}

/// An alert of `kind` for `e` with the script's `display`.
fn raise(kind: &str, e: &Ev<'_>, detail: &str, display: String, now: f64) -> Alert {
    let mut a = alert(kind, &e.fp(), detail, "", "", now);
    a.display = display;
    a
}

/// `owner_feedback_alerts`.
fn feedback(e: &Ev<'_>, now: f64) -> Alert {
    let (id, note) = (e.get("id"), short(&e.get("text")));
    let to = e.get("to");
    let should = FEEDBACK_KIND
        .iter()
        .find(|(k, _)| *k == to)
        .map_or("", |(_, v)| v);
    let mut display = format!("[owner] feedback on {id}");
    if !should.is_empty() {
        display += &format!(": should be {should}");
    }
    if !note.is_empty() {
        display += &format!(" \u{2014} {note}");
    }
    raise(
        "owner_feedback",
        e,
        &format!("feedback on {id}"),
        display,
        now,
    )
}

/// `owner_unpark_alerts`.
fn unpark(e: &Ev<'_>, now: f64) -> Alert {
    let id = e.get("id");
    let display = format!(
        "[owner] parked {id} is due: {} updates since parked",
        e.get("updates")
    );
    raise(
        "owner_unpark_due",
        e,
        &format!("parked {id} is due"),
        display,
        now,
    )
}

/// `owner_command_alerts`.
fn command(e: &Ev<'_>, now: f64) -> Alert {
    let (id, ctype) = (e.get("id"), e.get("type"));
    let who = Some(e.get("session"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let what = match ctype.as_str() {
        "prioritize" => format!("prioritize {}", e.get("goal")),
        "park" | "restart" => ctype.clone(),
        _ => "activate".to_owned(),
    };
    let note = short(&e.get("text"));
    let ident = if matches!(ctype.as_str(), "park" | "restart") {
        String::new()
    } else {
        format!(" ({id})")
    };
    let mut display = format!("[owner] {what} {who}{ident}");
    if !note.is_empty() {
        display += &format!(": {note}");
    }
    raise("owner_command", e, &format!("{what} {who}"), display, now)
}

/// `owner_interactive_alerts`.
fn interactive(e: &Ev<'_>, now: f64) -> Alert {
    let id = e.get("id");
    let display = format!("[owner] INTERACTIVE: {id} {}", short(&e.get("text")));
    raise(
        "owner_interactive",
        e,
        &format!("{id} interactive"),
        display,
        now,
    )
}

/// `owner_effort_alerts`: the detail is the event text, unshortened.
fn effort(e: &Ev<'_>, now: f64) -> Alert {
    let text = e.get("text");
    let display = format!("[owner] {text} {}", hhmm(&e.get("at")));
    raise("owner_effort", e, &text, display, now)
}

/// `owner_steer_alerts`, for a `steer` or an `ask` event.
fn steer(e: &Ev<'_>, kind: &str, now: f64) -> Alert {
    let (id, text) = (e.get("id"), short(&e.get("text")));
    if kind == "ask" {
        let (t, filed) = (e.get("type"), e.get("filed_as"));
        let by = Some(e.get("by"))
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "owner".to_owned());
        let display = format!(
            "[dashboard]: {by} added {t} {filed} (dashboard {}): {text}; already filed, do not re-file; set il_steers {id} status filed",
            e.get("dash")
        );
        return raise(
            "steer",
            e,
            &format!("{t} {filed} added from the dashboard"),
            display,
            now,
        );
    }
    let task = e.get("task");
    let label = if task.is_empty() {
        id
    } else {
        format!("{task} ({})", e.get("session"))
    };
    let display = format!("[dashboard]: steer for {label}: {text}");
    raise("steer", e, &format!("steer for {label}"), display, now)
}

/// Why: the six owner kinds the live poller raises from one store read.
/// What: see the module doc. Every shortened text is `clean`ed first, as
/// the script's `text[:77] + "..."` follows `clean`.
/// Test: `owner_kinds_raise_with_the_poller_fingerprints`.
///
/// # Errors
/// The store's read error: a corrupt document, the lock, an I/O failure.
pub fn owner_kind_alerts(store: &AnswerStore, now: f64) -> Result<Vec<Alert>, DashError> {
    if !store.root.is_dir() {
        return Ok(Vec::new());
    }
    let snap = Store::new(&store.root, store.format).snapshot(&COLLECTIONS)?;
    let py = snap
        .iter()
        .map(|(c, docs)| {
            let docs = docs.iter().map(crate::dashboard::ids::py_doc).collect();
            (c.clone(), docs)
        })
        .collect();
    let events = pending_of(&py, now, store.ilio_trial);
    let of = |kind: &str| {
        events
            .iter()
            .map(Ev)
            .filter(move |e| e.get("kind") == kind)
            .collect::<Vec<_>>()
    };
    let mut out: Vec<Alert> = Vec::new();
    out.extend(of("feedback").iter().map(|e| feedback(e, now)));
    out.extend(of("owner_unpark_due").iter().map(|e| unpark(e, now)));
    out.extend(of("owner_command").iter().map(|e| command(e, now)));
    out.extend(of("interactive").iter().map(|e| interactive(e, now)));
    out.extend(of("effort").iter().map(|e| effort(e, now)));
    for e in events.iter().map(Ev) {
        let kind = e.get("kind");
        if kind == "steer" || kind == "ask" {
            out.push(steer(&e, &kind, now));
        }
    }
    Ok(out)
}
