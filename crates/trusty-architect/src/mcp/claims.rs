//! The claims in `codex-outbox.json` that keep a reply from being sent twice (#14516).
//!
//! Why: the queue command has no idempotency key, so the claims alone say what
//! may have arrived where.
//! What: reads the outbox and says what a claim still allows; the states are
//! those of [`super::wake`], which writes the claims under its lock. The key is
//! the event id `<mid>-<n>`.
//! Test: `tests/codex_wake.rs`, `tests/codex_owner.rs`.

use crate::inbox::cursor::Inbox;
use crate::profiles::odict::{as_str, dict, pairs};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::get;

/// The first attempt and the one retry after a command that could not start.
pub(super) const MAX_TRIES: i64 = 2;

/// The outbox, `{}` only when the file does not exist. Anything but an object
/// of objects is an error: read as empty, it would wake every thread again.
pub(super) fn load_outbox(inbox: &Inbox) -> Result<PyValue, String> {
    let bad = |why: String| format!("codex-outbox.json {why}; repair it, then run this again");
    let bytes = match std::fs::read(inbox.path("codex-outbox.json")) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(dict(Vec::new())),
        Err(e) => return Err(bad(format!("cannot be read: {e}"))),
    };
    let raw = String::from_utf8(bytes).map_err(|_| bad("is not UTF-8".to_owned()))?;
    let outbox = loads(&raw).map_err(|e| bad(format!("is malformed: {}", e.py_str())))?;
    match pairs(&outbox) {
        Some(rows) if rows.iter().all(|(_, r)| matches!(r, PyValue::Dict(_))) => Ok(outbox),
        _ => Err(bad("is malformed: not an object of objects".to_owned())),
    }
}

/// Whether a claim is for `thread`; one without a thread could be.
pub(super) fn may_name(row: &PyValue, thread: &str) -> bool {
    as_str(get(row, "thread")).is_none_or(|t| t == thread)
}

/// Whether a reply waits for `--send-held`: held because its thread was not known
/// to be pinned, or refused by the hook at the delivery (#14516).
pub(super) fn is_held(row: &PyValue) -> bool {
    matches!(as_str(get(row, "state")), Some("held" | "refused"))
}

/// Whether the command of a claim never started: only then did nothing arrive.
pub(super) fn never_started(row: &PyValue) -> bool {
    as_str(get(row, "state")) == Some("failed") && get(row, "form").is_some()
}

/// The proof a retry needs, as the failed try left it: when Codex was asked about
/// the pin, and the time it gave for it.
pub(super) fn first_question(row: &PyValue) -> Option<(f64, Option<i64>)> {
    let asked = match get(row, "asked") {
        Some(PyValue::Float(f)) => *f,
        Some(PyValue::Int(PyInt::Small(n))) => *n as f64,
        _ => return None,
    };
    let entered = match get(row, "entered") {
        Some(PyValue::Int(PyInt::Small(n))) => Some(*n),
        _ => None,
    };
    Some((asked, entered))
}

/// Why: the one decision that keeps a reply from being sent twice.
/// What: reads the claim of `event`, now to be sent to `to`. `Ok` is the number of
/// tries already used, all of them commands that never started, `held` or not (none
/// for a `refused` one, which reached nobody); `Err` says why
/// nothing may be queued, whichever thread it went to. A claim with an unknown
/// state or a bad `tries` is an error, not a free slot.
/// Test: `a_command_that_cannot_start_allows_one_retry`,
/// `an_event_sent_before_a_redirect_is_not_sent_again`,
/// `a_claim_never_expires`, `a_claim_of_the_python_sender_stops_its_reply`,
/// `a_malformed_outbox_refuses_and_is_left_alone`.
pub(super) fn tries_used(outbox: &PyValue, event: &str, to: &str) -> Result<i64, String> {
    let Some(row) = get(outbox, event) else {
        return Ok(0);
    };
    match (as_str(get(row, "state")), get(row, "tries")) {
        (Some("queued" | "acked"), _) if !may_name(row, to) => {
            Err(format!("{event} was already sent, to another thread"))
        }
        (Some("queued" | "acked"), _) => Err(format!("{event} was already sent to this thread")),
        (Some("queuing" | "unknown"), _) => Err(format!(
            "an earlier wake for {event} ended without a known result; it may have arrived, so it is never repeated"
        )),
        // #14516: the Python sender calls a non-zero exit `failed`; its rows have no `form`.
        (Some("failed"), _) if get(row, "form").is_none() => Err(format!(
            "an earlier wake for {event} by the Python sender failed; it may have arrived, so it is never repeated"
        )),
        (Some("failed"), Some(PyValue::Int(PyInt::Small(n)))) if *n >= MAX_TRIES => Err(format!(
            "the queue command for {event} could not be started {n} times; there is no further attempt"
        )),
        (Some("failed"), Some(PyValue::Int(PyInt::Small(n)))) if *n >= 1 => Ok(*n),
        (Some("held"), Some(PyValue::Int(PyInt::Small(n)))) if (0..MAX_TRIES).contains(n) => Ok(*n),
        // #14516: the hook refused it, so it reached nobody: a new event, no try used.
        (Some("refused"), Some(PyValue::Int(PyInt::Small(n)))) if (1..=MAX_TRIES).contains(n) => {
            Ok(0)
        }
        _ => Err(format!(
            "the claim for {event} in codex-outbox.json is malformed"
        )),
    }
}

/// Why: a `done:<task>:<thread>` claim stands for a pointer that told the
/// thread to fetch every reply to the message, and names no reply.
/// What: refuses a reply to the same message that was stored (`at`) no later
/// than the claim was made: the pointer covered it. A later reply is free, and
/// so is every reply when the old command never started (`failed`). A claim
/// that cannot be read refuses.
/// Test: `an_old_done_claim_covers_the_replies_stored_before_it_and_no_later_one`,
/// `an_old_done_claim_that_never_started_covers_nothing`,
/// `a_malformed_outbox_refuses_and_is_left_alone`.
pub(super) fn covered_by_done_claim(
    outbox: &PyValue,
    mid: &str,
    thread: &str,
    at: Option<f64>,
) -> Result<(), String> {
    for (key, row) in pairs(outbox).unwrap_or_default() {
        if !key.starts_with("done:") {
            continue;
        }
        let bad = || format!("the claim {key} in codex-outbox.json is malformed");
        match as_str(get(row, "id")) {
            Some(id) if id == mid => {}
            // Without an id, only the thread in the key can tell whose it is.
            None if key.ends_with(thread) => return Err(bad()),
            _ => continue,
        }
        let claimed = match get(row, "last") {
            Some(PyValue::Float(f)) => *f,
            Some(PyValue::Int(PyInt::Small(n))) => *n as f64,
            _ => return Err(bad()),
        };
        // `at` is cut to whole seconds, so a reply stored before the claim is never later.
        if at.is_some_and(|at| at > claimed) {
            continue;
        }
        match as_str(get(row, "state")) {
            Some("failed") => {}
            Some("queued" | "queuing" | "unknown") => {
                return Err("an earlier notice already covers this reply".to_owned());
            }
            _ => return Err(bad()),
        }
    }
    Ok(())
}
