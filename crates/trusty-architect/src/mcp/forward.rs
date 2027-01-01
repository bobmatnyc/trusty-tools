//! `forward`: the text of a PM message as the reply to a Codex message (#14516).
//!
//! Why: the automatic path forwarded a PM's outcome to the Codex thread that
//! asked through a Python helper that wrote its own message: a title line, a
//! fixed evidence sentence and the PM's prose in `done:`. Two formatters gave
//! two forms, and most forwards went out as a reference. This verb replaces that
//! helper, so `reply` and `forward` are two entry points over one formatter.
//! What: [`forward_verb`] reads the text of the PM message `pm` from the queue;
//! `pm` must be a PM's own message, never one that came through the server and
//! never `mid` itself. It then runs [`reply_and_send`] with it as the reply to
//! `mid` and `--task task`, byte for byte, which refuses a text that is no IL
//! body of `task` before it is stored and otherwise stores it and wakes the
//! thread as `reply` does. After a stored reply it acks `pm` as `ack` does; a
//! refusal acks nothing.
//! Test: `the_same_body_by_reply_and_by_forward_is_one_inline_message`,
//! `forward_refuses_a_source_that_is_no_pm_message`,
//! `a_titled_or_prose_reply_is_refused_before_it_is_stored_on_both_entry_points`,
//! `forward_after_a_failed_try_sends_once_and_its_ack_is_recorded_once`,
//! `forward_to_an_unpinned_thread_is_held_and_sends_nothing`.

use super::verbs::ack;
use super::wake::{Options, reply_and_send};
use super::{Deps, id_ok};
use crate::inbox::cursor::Inbox;
use crate::profiles::odict::as_str;
use crate::writers::{Outcome, outcome};

/// `forward --task <task> <mid> <pm>`: see the module doc.
/// Test: `the_same_body_by_reply_and_by_forward_is_one_inline_message`,
/// `forward_refuses_a_source_that_is_no_pm_message`.
pub(super) fn forward_verb(
    mid: &str,
    pm: &str,
    task: &str,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    let refused = |why: String| {
        outcome(
            String::new(),
            format!("architect-mcp: {why}; no reply written\n"),
            1,
        )
    };
    if !id_ok(pm) {
        return refused("message must be the 12-hex message id".to_owned());
    }
    if pm == mid {
        return refused(format!("{pm} is the message answered, not a PM message"));
    }
    let messages = inbox.messages();
    let Some(source) = messages.iter().find(|m| m.id == pm) else {
        return refused(format!("unknown message id {pm}"));
    };
    // #14516: only a PM's own message goes out under the Architect's header.
    if source.is_mcp() {
        return refused(format!(
            "{pm} came through the server from an outside agent, not from a PM"
        ));
    }
    let Some(text) = as_str(source.field("text")) else {
        return refused(format!("the message {pm} has no text"));
    };
    let opts = Options {
        task: Some(task),
        ..Options::default()
    };
    let mut o = reply_and_send(mid, text, opts, d, inbox);
    if o.code != 0 {
        return o;
    }
    // #14516: the PM message is answered by the forward; it needs no reply of its own.
    let acked = ack(&[pm.to_owned()], &format!("forwarded to {mid}"), d, inbox);
    o.stdout.push_str(&acked.stdout);
    o.stderr.push_str(&acked.stderr);
    if acked.code != 0 {
        o.code = acked.code;
    }
    o
}
