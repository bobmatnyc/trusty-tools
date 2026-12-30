//! The two Codex records of the message server (#14516).
//!
//! Why: `reply` sends its text to the Codex thread that asked ([`super::wake`]),
//! so it needs to know which thread that was; only this server sees it, and only
//! it sees that a reply was read. The server itself never queues anything
//! into a thread, and no wake depends on a read reply.
//! What: [`record_thread`] appends `{id, thread}` to `codex-threads.jsonl`;
//! [`record_ack`] appends `{id, replies}` to `codex-acks.jsonl`. Neither
//! returns an error, so neither can refuse a message or lose a reply: a
//! record that was due and not written is one line on the server's stderr.
//! [`record_event_ack`] appends `{id, event}` there for a thread that already
//! has the text; that call has nothing else to deliver, so it does fail.
//! Test: `mcp/codex_tests.rs`.

use std::io::Write;

use super::tools::append;
use crate::inbox::cursor::Inbox;
use crate::inbox::receipt::py_os_error;
use crate::profiles::odict::{dict, text};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::strip;
use crate::pyval::{get, truthy};

/// Replies a get-reply call returned, to be recorded once the client has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    /// The message id the replies answer.
    pub id: String,
    /// How many replies the call returned.
    pub replies: usize,
}

/// Whether a sender is Codex: the name starts with `codex`, in any case.
fn is_codex(sender: &str) -> bool {
    sender
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("codex"))
}

/// Whether `v` holds no thread id: null, empty or blank.
pub(super) fn is_blank(v: &PyValue) -> bool {
    !truthy(v) || matches!(v, PyValue::Str(s) if strip(s).is_empty())
}

/// Whether `s` is a lowercase uuid, the only shape a wake accepts.
pub(super) fn is_thread_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// Why: a reply can wake the thread that asked only if the thread is on record.
/// What: appends `{id, thread}` when `codex-push.on` exists, `sender` is
/// Codex and `meta` (the call's `_meta`) carries a `threadId`. A thread id
/// that is no uuid, a switch file that cannot be checked and a failed write
/// are reported on `err` by message id.
/// Test: `codex_send_records_the_asking_thread`,
/// `send_records_no_thread_without_switch_thread_id_or_codex_sender`,
/// `a_message_without_a_thread_is_not_listed_and_its_reply_is_delivered`,
/// `a_malformed_thread_id_is_reported_and_not_recorded`,
/// `a_failed_thread_write_keeps_the_message_and_is_reported`,
/// `an_unreadable_switch_is_reported_and_the_message_is_queued`.
pub fn record_thread(
    inbox: &Inbox,
    id: &str,
    sender: &str,
    meta: Option<&PyValue>,
    err: &mut dyn Write,
) {
    // #14516: every listed id is a send target, so no thread means no row, and no error.
    let Some(thread) = meta
        .and_then(|m| get(m, "threadId"))
        .filter(|t| !is_blank(t) && is_codex(sender))
    else {
        return;
    };
    let switch = inbox.path("codex-push.on");
    let wrote = match (switch.try_exists(), thread) {
        (Ok(false), _) => return,
        (Err(e), _) => Err(py_os_error(&e, Some(&switch))),
        (Ok(true), PyValue::Str(t)) if is_thread_id(t) => {
            let row = dict(vec![("id", text(id)), ("thread", text(t))]);
            append(&inbox.path("codex-threads.jsonl"), &row).map(drop)
        }
        (Ok(true), _) => Err("_meta.threadId is not a thread uuid".to_owned()),
    };
    if let Err(e) = wrote {
        let _ = writeln!(
            err,
            "architect-mcp: codex thread not recorded for {id}: {e}"
        );
    }
}

/// Why: the only record that the thread fetched its replies; it causes no wake and stops none.
/// What: appends `{id, replies}`; a failed write is reported on `err`.
/// Test: `get_reply_records_how_many_replies_it_returned`,
/// `a_failed_ack_write_keeps_the_reply_and_is_reported`,
/// `a_reply_that_never_reached_the_client_is_not_recorded_as_read`.
pub fn record_ack(inbox: &Inbox, ack: &Ack, err: &mut dyn Write) {
    let replies = i64::try_from(ack.replies).unwrap_or(i64::MAX);
    let row = dict(vec![
        ("id", text(&ack.id)),
        ("replies", PyValue::Int(PyInt::Small(replies))),
    ]);
    if let Err(e) = append(&inbox.path("codex-acks.jsonl"), &row) {
        let _ = writeln!(
            err,
            "architect-mcp: codex ack not recorded for {}: {e}",
            ack.id
        );
    }
}

/// Why: a thread that got a reply in full can confirm it without fetching it again.
/// What: appends `{id, event}` to `codex-acks.jsonl`; `Err` is the `OSError` text.
/// Test: `an_ack_is_recorded_and_answered_without_the_body`,
/// `an_ack_that_cannot_be_written_is_reported`.
pub fn record_event_ack(inbox: &Inbox, id: &str, event: &str) -> Result<(), String> {
    let row = dict(vec![("id", text(id)), ("event", text(event))]);
    append(&inbox.path("codex-acks.jsonl"), &row).map(drop)
}
