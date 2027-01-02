//! The two Codex records of the message server (#14516).
//!
//! Why: `reply` sends its text to the Codex thread that asked ([`super::wake`]),
//! so it needs to know which thread that was; only this server sees it, and only
//! it sees that a reply was read. The server itself never queues anything
//! into a thread, and no wake depends on a read reply.
//! What: [`record_thread`] appends `{id, thread}` to `codex-threads.jsonl`;
//! [`record_ack`] appends `{id, replies}` to `codex-acks.jsonl`. Neither
//! refuses a message or loses a reply: a record that was due and not written
//! is one line on the server's stderr, and for a thread also in the answer to
//! the send. [`append_row`] gives each row a line of its own.
//! [`record_event_ack`] appends `{id, event}` there for a thread that already
//! has the text, once per event; that call has nothing else to deliver, so it does fail.
//! Test: `mcp/codex_tests.rs`.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

use crate::inbox::cursor::Inbox;
use crate::inbox::lines::scan_text_lines;
use crate::inbox::receipt::{append_read_back, py_os_error};
use crate::ledger::store::lock;
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{dumps, get, truthy};

/// How long an ack waits for another ack of the same record.
const ACK_WAIT: Duration = Duration::from_secs(5);

/// Replies a get-reply call returned, to be recorded once the client has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    /// The message id the replies answer.
    pub id: String,
    /// How many replies the call returned.
    pub replies: usize,
}

/// Whether a sender is Codex: the name starts with `codex`, in any case.
pub(super) fn is_codex(sender: &str) -> bool {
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

/// Why: a cut last line would swallow the next row, and a row that cannot be
/// read holds every reply.
/// What: appends `row` as a line of its own, ending a last line that has no
/// line end first, and reads it back; `Err` is the `OSError` text.
/// Test: `a_thread_row_after_a_cut_line_end_holds_no_reply`,
/// `an_ack_after_a_cut_line_end_stands_on_its_own_line`.
fn append_row(path: &Path, row: &PyValue) -> Result<(), String> {
    let os = |e: std::io::Error| py_os_error(&e, Some(path));
    let mut last = *b"\n";
    match File::open(path) {
        Ok(f) => {
            let len = f.metadata().map_err(os)?.len();
            if len > 0 {
                f.read_exact_at(&mut last, len - 1).map_err(os)?;
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(os(e)),
    }
    let start = if last == *b"\n" { "" } else { "\n" };
    let line = format!("{start}{}\n", dumps(row, None, false));
    append_read_back(path, line.as_bytes())
}

/// Why: only the thread on record can get or fetch the reply, so it is recorded
/// whatever `codex-push.on` says: the switch decides about pushing alone.
/// What: appends `{id, thread}` when `meta` (the call's `_meta`) carries a
/// `threadId`, whatever the sender calls itself. `Err` says why a given thread
/// is not on record; it is reported on `err` by message id too.
/// Test: `a_send_records_the_asking_thread_whatever_the_switch_says`,
/// `a_send_without_a_thread_id_records_none`,
/// `a_message_without_a_thread_is_not_listed_and_its_reply_is_delivered`,
/// `a_malformed_thread_id_is_reported_and_not_recorded`,
/// `a_failed_thread_write_keeps_the_message_and_is_reported`,
/// `a_thread_that_is_not_recorded_is_told_so_at_once`.
pub fn record_thread(
    inbox: &Inbox,
    id: &str,
    meta: Option<&PyValue>,
    err: &mut dyn Write,
) -> Result<(), String> {
    // #14516: every listed id is a send target, so no thread means no row, and no error.
    let Some(thread) = meta
        .and_then(|m| get(m, "threadId"))
        .filter(|t| !is_blank(t))
    else {
        return Ok(());
    };
    let wrote = match thread {
        PyValue::Str(t) if is_thread_id(t) => {
            let row = dict(vec![("id", text(id)), ("thread", text(t))]);
            append_row(&inbox.path("codex-threads.jsonl"), &row)
        }
        _ => Err("_meta.threadId is not a thread uuid".to_owned()),
    };
    if let Err(e) = &wrote {
        let _ = writeln!(
            err,
            "architect-mcp: codex thread not recorded for {id}: {e}"
        );
    }
    wrote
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
    if let Err(e) = append_row(&inbox.path("codex-acks.jsonl"), &row) {
        let _ = writeln!(
            err,
            "architect-mcp: codex ack not recorded for {}: {e}",
            ack.id
        );
    }
}

/// Why: a thread that got a reply in full can confirm it without fetching it
/// again, and one event has one ack, however often a client retries (#14516).
/// What: under an exclusive `flock` on `codex-acks.jsonl`, appends `{id, event}`
/// unless a row of `id` and `event` is there already. `Ok(true)` when it wrote
/// the row, `Ok(false)` when the event was acknowledged before; `Err` is the
/// `OSError` text, or a lock not taken in time.
/// Test: `an_ack_is_recorded_and_answered_without_the_body`,
/// `an_ack_that_cannot_be_written_is_reported`,
/// `a_second_ack_of_one_event_writes_nothing`.
pub fn record_event_ack(inbox: &Inbox, id: &str, event: &str) -> Result<bool, String> {
    let path = inbox.path("codex-acks.jsonl");
    // #14516: the record, not the client, keeps one ack per event.
    let _held = lock(&path, Some(ACK_WAIT)).map_err(|e| e.to_string())?;
    // #14795: the record only grows, so it is read one line at a time.
    let seen = scan_text_lines(&path, |l| {
        let hit = loads(l).is_ok_and(|row| {
            as_str(get(&row, "id")) == Some(id) && as_str(get(&row, "event")) == Some(event)
        });
        if hit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .map_err(|e| py_os_error(&e, Some(&path)))?
    .is_some();
    if seen {
        return Ok(false);
    }
    let row = dict(vec![("id", text(id)), ("event", text(event))]);
    append_row(&path, &row).map(|()| true)
}
