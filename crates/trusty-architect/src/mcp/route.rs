//! Which Codex thread gets the replies to a message (#14516).
//!
//! Why: every reply belongs to the thread that asked. Who owns the task says
//! who does the work and nothing about replies.
//! What: the origin of a message is the one thread the message server recorded
//! for it in `codex-threads.jsonl`. A row with a `ts` was linked by hand and is
//! no origin. The owner's explicit redirect is the only exception: [`redirect_verb`],
//! a command of the Architect and no tool of the server, appends `{id, thread,
//! reference, ts}` to `codex-redirects.jsonl`, and the newest row of a message
//! names its target. The program checks that a reference is there and well
//! formed; whether it names the owner's words is for the Architect to check.
//! Every send, repeat, fetch and ack asks here again. No origin, two of them or
//! a record that cannot be read is an error that starts with `held`: the reply
//! stays stored and goes to nobody.
//! Test: `tests/codex_owner.rs`, `tests/codex_wake.rs`.

use super::codex::is_thread_id;
use super::owners::{check_recorded, check_thread_id, is_stamp, locked, verb};
use super::{Deps, id_ok};
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, text_lines};
use crate::ledger::store::write_atomic;
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get};
use crate::writers::Outcome;

const THREADS: &str = "codex-threads.jsonl";
const REDIRECTS: &str = "codex-redirects.jsonl";
/// The longest reference, in characters.
const MAX_REFERENCE: usize = 500;

/// Where the replies to one message go.
#[derive(Debug)]
pub(super) struct Route {
    /// The thread that asked.
    pub origin: String,
    /// The thread that gets the reply: `origin`, or the target of a redirect.
    pub to: String,
}

/// One row of `codex-redirects.jsonl`.
struct Redirect {
    id: String,
    thread: String,
    reference: String,
}

impl Redirect {
    /// `None` for anything [`redirect`] would not have written.
    fn parse(v: &PyValue) -> Option<Self> {
        let field = |k: &str| as_str(get(v, k)).map(str::to_owned);
        field("ts").filter(|t| is_stamp(t))?;
        Some(Self {
            id: field("id").filter(|id| is_message_id(id))?,
            thread: field("thread").filter(|t| is_thread_id(t))?,
            reference: field("reference").filter(|r| check_reference(r).is_ok())?,
        })
    }
}

/// The values of a JSONL record; empty only when the file does not exist. One
/// line that is no JSON is an error, for it could be about any message.
fn rows(inbox: &Inbox, name: &str) -> Result<Vec<PyValue>, String> {
    let bytes = match std::fs::read(inbox.path(name)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{name} cannot be read: {e}")),
    };
    text_lines(&bytes)
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| loads(l).map_err(|_| format!("{name} has a row that cannot be read; repair it")))
        .collect()
}

/// Why: a text must reach the thread that asked and no other.
/// What: the one thread the server recorded for `mid`; `Ok(None)` when there is
/// no row at all. An error, not a guess, for two threads, for a thread that is
/// no uuid, for a row that names no message and when every row was linked by hand.
/// Test: `two_threads_for_one_message_get_nothing`,
/// `a_message_linked_by_hand_has_no_origin`,
/// `an_unreadable_thread_record_holds_every_reply`.
pub(super) fn origin(inbox: &Inbox, mid: &str) -> Result<Option<String>, String> {
    let mut found: Option<(String, bool)> = None;
    for row in rows(inbox, THREADS)? {
        let Some(id) = as_str(get(&row, "id")) else {
            return Err(format!(
                "{THREADS} has a row that names no message; repair it"
            ));
        };
        if id != mid {
            continue;
        }
        let Some(thread) = as_str(get(&row, "thread")).filter(|t| is_thread_id(t)) else {
            return Err(format!(
                "the thread recorded for {mid} is not a thread uuid"
            ));
        };
        let by_server = get(&row, "ts").is_none();
        match &mut found {
            Some((t, _)) if t.as_str() != thread => {
                return Err(format!("two Codex threads are recorded for {mid}"));
            }
            Some((_, seen)) => *seen |= by_server,
            None => found = Some((thread.to_owned(), by_server)),
        }
    }
    match found {
        Some((_, false)) => Err(format!(
            "the thread of {mid} was linked by hand, so the server did not see who asked"
        )),
        found => Ok(found.map(|(thread, _)| thread)),
    }
}

/// Every redirect on record, oldest first. One bad or cut row is an error for all messages.
fn redirects(inbox: &Inbox) -> Result<Vec<Redirect>, String> {
    rows(inbox, REDIRECTS)?
        .iter()
        .map(|v| {
            Redirect::parse(v).ok_or_else(|| {
                format!("{REDIRECTS} has a row that cannot be understood; repair it")
            })
        })
        .collect()
}

/// What an error says when a reply goes to nobody.
fn held(why: String) -> String {
    format!("held, {why}")
}

/// Why: the one place that says who gets a reply.
/// What: the origin of `mid`, and the target of its newest redirect, else the origin.
/// Test: `a_redirect_sends_the_replies_of_its_message_to_the_target_only`,
/// `an_unreadable_redirect_record_holds_every_reply`,
/// `two_threads_with_one_task_each_get_only_their_own_replies`.
pub(super) fn route(inbox: &Inbox, mid: &str) -> Result<Route, String> {
    let origin = origin(inbox, mid)
        .map_err(held)?
        .ok_or_else(|| held(format!("no Codex thread is recorded for {mid}")))?;
    let newest = redirects(inbox)
        .map_err(held)?
        .into_iter()
        .rfind(|r| r.id == mid);
    let to = newest.map_or_else(|| origin.clone(), |r| r.thread);
    Ok(Route { origin, to })
}

/// Why: a message id is no secret, so it must not open another thread's reply.
/// What: an error unless `caller`, the thread a server call names, is the one
/// that gets the replies to `mid`. A message without a recorded thread is
/// answered to a call that names none, as other clients are.
/// Test: `only_the_origin_or_the_target_can_fetch_and_ack`,
/// `an_origin_acks_its_own_reply_whatever_happened_to_the_task`,
/// `get_reply_records_how_many_replies_it_returned`.
pub(super) fn check_caller(inbox: &Inbox, mid: &str, caller: Option<&str>) -> Result<(), String> {
    if caller.is_none() && origin(inbox, mid).map_err(held)?.is_none() {
        return Ok(());
    }
    if caller == Some(route(inbox, mid)?.to.as_str()) {
        return Ok(());
    }
    Err(format!(
        "the replies to {mid} go to one Codex thread only, and this call does not name it in _meta.threadId"
    ))
}

/// Whether `s` is a message id, without the trailing newline [`id_ok`] lets pass.
fn is_message_id(s: &str) -> bool {
    s.len() == 12 && id_ok(s)
}

/// `Err` unless `s` is one line of visible text.
fn check_reference(s: &str) -> Result<(), String> {
    let ok = !s.trim().is_empty()
        && s.chars().count() <= MAX_REFERENCE
        && !s.chars().any(char::is_control);
    if ok {
        return Ok(());
    }
    Err(format!(
        "--reference must say in one line of at most {MAX_REFERENCE} characters where the owner's explicit redirect is on record"
    ))
}

/// Why: only the owner may send a reply to another thread than the one that asked.
/// What: adds one row for `mid`, under the lock [`super::wake`] sends under. The
/// file is replaced as a whole, with every earlier row, so no cut row can come of it.
/// Refused: a missing reference, a message without one recorded origin and a
/// thread the server has not recorded. Nothing is written when the replies go to
/// `thread` already. A row that a later one replaced is refused, so a repeated
/// old command never undoes a later redirect.
/// Test: `a_redirect_is_refused_without_a_reference_a_known_message_and_a_known_target`,
/// `a_repeated_redirect_writes_nothing_and_undoes_nothing`,
/// `a_redirect_after_a_cut_line_end_holds_no_reply`.
fn redirect(
    inbox: &Inbox,
    mid: &str,
    thread: &str,
    reference: &str,
    now: f64,
) -> Result<String, String> {
    if !is_message_id(mid) {
        return Err("id must be the 12-hex message id".to_owned());
    }
    check_thread_id(thread)?;
    check_reference(reference)?;
    check_recorded(inbox, thread)?;
    let _held = locked(inbox)?;
    let now_to = route(inbox, mid).map_err(|e| format!("{e}; nothing was written"))?;
    if now_to.to == thread {
        return Ok(format!(
            "{mid}: its replies go to {thread} already; nothing was written"
        ));
    }
    let known = redirects(inbox)?;
    if known
        .iter()
        .any(|r| r.id == mid && r.thread == thread && r.reference == reference)
    {
        return Err(format!(
            "a later redirect of {mid} replaced this one; a new one needs its own reference; nothing was written"
        ));
    }
    let row = dict(vec![
        ("id", text(mid)),
        ("thread", text(thread)),
        ("reference", text(reference)),
        ("ts", text(&iso(now))),
    ]);
    let path = inbox.path(REDIRECTS);
    let mut all = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{REDIRECTS} cannot be read: {e}")),
    };
    if !all.is_empty() && !all.ends_with('\n') {
        all.push('\n');
    }
    all.push_str(&dumps(&row, None, false));
    all.push('\n');
    write_atomic(&path, all).map_err(|e| {
        format!("the redirect of {mid} may not be recorded ({e}); check {REDIRECTS}")
    })?;
    Ok(format!(
        "{mid}: its replies go to {thread} from now on; what was sent before is not sent again"
    ))
}

/// `redirect <id> <thread> --reference <text>`: see [`redirect`].
/// Test: `a_redirect_sends_the_replies_of_its_message_to_the_target_only`.
pub(super) fn redirect_verb(
    mid: &str,
    thread: &str,
    reference: &str,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    verb(redirect(inbox, mid, thread, reference, d.clock.now_unix()))
}
