//! `reply`: the text of each reply goes into the Codex thread that asked (#14516).
//!
//! Why: a reply in `mcp-replies.jsonl` reaches nobody by itself. The thread
//! that asked must get it, and must never get it twice. The `codex queue`
//! command has no idempotency key, so the claim is made here, before the
//! command runs: a message can be lost, never doubled.
//! What: [`reply_and_send`] stores the reply as [`reply`] does, then [`wake`]
//! claims and queues one message under the exclusive `flock` on
//! `codex-push.lock`. [`super::frame`] writes the message: the header and one
//! IL body, the reply's own or a reference to it. A reply for a Codex thread
//! that is no IL body of its task is refused before it is stored (#14516); a
//! receipt is stored and never queued. `forward` ([`super::forward`]) stores a
//! PM message's text through the same [`reply_and_send`], so both entry points
//! write the same bytes. The claim is the row `<mid>-<n>` of `codex-outbox.json`, `n`
//! being the reply's position among the stored replies to `mid`. File, lock
//! and key are those of the Python sender, so its rows stay valid claims. That
//! sender's `tick` must stay off: it claims by row and knows no text, so it
//! would send a pointer for a repeated text, or claim an event before it goes
//! out in full.
//! One text to one message is one event, `--force` or not. A repeat is stored
//! and gets a number, but its claim is the one an equal text already has.
//! [`super::route`] names the receiver, under the lock: the thread the server
//! recorded for the message, or the target of the owner's explicit redirect. What
//! happened to the task changes nothing about it.
//! A text is sent only when Codex says that this thread is pinned
//! ([`super::pinned`]), asked when the reply is made and again right before the
//! claim, and only while the hook is ready that lets Codex ask again at the moment
//! of delivery ([`super::hook`]). Otherwise the reply is held: it stays stored and its claim says `held`. A
//! later pin sends nothing by itself; only `--send-held` for this one reply does, and
//! only if Codex says yes again. No option, setting or other command goes past that:
//! [`super::pinned::queue_for_pinned`] is the one sender and takes a yes for each send.
//! A retry also needs the proof that the thread was never unpinned since the first
//! question ([`super::pinned::Pin::unbroken_since`]); without it the reply is held.
//! Every send, `--send-held` too, needs the pin time of the last question, known and
//! in an earlier second ([`super::pinned::Pin::proven`]). The header carries it, and
//! the hook lets the message pass only while the thread still has that time.
//! When the hook refuses a message at the delivery it says so in its log, and the
//! next run marks the claim `refused` ([`super::refused`]).
//! `queued` says that the Codex queue accepted the message, and no more: not that
//! the thread was woken, nor that it handled the event, which only its ack says.
//! Two messages of one thread and one task are linked ([`super::owed`]). A text
//! that may have reached the thread under one of them is not queued for another:
//! that reply is stored, which closes its message, and has no claim of its own.
//! A claim's `state` decides what a later call may do:
//!
//! | state | meaning | a later call |
//! |---|---|---|
//! | `queuing` | claimed; the run ended without a saved result | queues nothing, ever |
//! | `queued`, `acked` | the Codex queue accepted it (exit 0); the Python sender saw it read | queues nothing, ever |
//! | `unknown` | non-zero exit, timeout, killed by a signal, or not waited on | queues nothing, ever |
//! | `failed`, 1 try | the command could not be started | may try once more, if the pin is proven unbroken |
//! | `failed`, 2 tries | the same, twice | queues nothing, ever |
//! | `held` | not known to be pinned; nothing was queued | needs `--send-held` |
//! | `refused` | queued, and refused by the hook at the delivery; it reached nobody | needs `--send-held` |
//! | `failed`, no `form` | a row of the Python sender, for which a non-zero exit is `failed` too | queues nothing, ever |
//!
//! A non-zero exit does not prove that nothing was queued, so only a command
//! that never started is tried again. No state expires and no ack is read.
//! Rows `done:<task>:<thread>` are claims of the version that sent one pointer
//! per task; [`super::claims`] says what they still stop. An outbox
//! that cannot be read or understood refuses the wake. Every result is one
//! `codex wake:` line on stdout; the reply is stored whatever the wake does, so
//! the exit code is the reply's.
//! Test: `tests/codex_wake.rs`,
//! `a_lock_not_taken_in_time_queues_nothing_and_keeps_the_reply`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::Deps;
use super::claims::{
    MAX_TRIES, covered_by_done_claim, first_question, is_held, load_outbox, may_name,
    never_started, tries_used,
};
use super::codex::is_codex;
use super::frame::{Event, Form, bound_task, check_body, compose, render_message};
use super::hook::folder;
use super::owed::{Sent, linked, record_task};
use super::pinned::{Pin, check_pinned, queue_for_pinned};
use super::refused::{REFUSED, settle};
use super::route::{Route, held, origin, route};
use super::verbs::{reply, stored_replies, stored_replies_where};
use crate::inbox::cursor::Inbox;
use crate::ledger::store::{lock, write_atomic};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::{py_repr, strip};
use crate::pyval::{dumps, get};
use crate::tasks::track::tag::{is_dash_id, is_il_id};
use crate::writers::{Outcome, outcome};

/// How long to wait for another writer: longer than two holders' questions and queue runs.
#[cfg(not(test))]
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(75);
/// The unit test of an expired wait must not take a minute.
#[cfg(test)]
pub(super) const LOCK_WAIT: Duration = Duration::from_millis(200);

/// The options of one `reply`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Options<'a> {
    /// `--force`: store a short text, or the same text again, which is not sent again.
    pub force: bool,
    /// `--done`: the task this reply completes.
    pub done: Option<&'a str>,
    /// `--task`: the task this reply is about.
    pub task: Option<&'a str>,
    /// `--pointer`: send no text.
    pub pointer: bool,
    /// `--send-held`: send this reply although it was held before.
    pub send_held: bool,
}

/// Why: ledger ids are reused, so `zz-T0x` alone can name two tasks; and the
/// id stands in the frame, which nothing in it may break.
/// What: accepts a ledger id with its `@MMDD` stamp (`zz-T0x@0101`) or a
/// dashboard id (`T93`), exactly as typed; `Err` is the refusal.
/// Test: `an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for`,
/// `a_malformed_task_id_is_refused_before_anything_is_written`.
pub(super) fn check_task_id(flag: &str, s: &str) -> Result<(), String> {
    // The two matchers tolerate one trailing newline, as Python's `$` does.
    let one_line = !s.contains('\n');
    if one_line && is_il_id(s) {
        return Err(format!(
            "{flag} {s} has no date stamp and ledger ids are reused; give the stamped form, such as {s}@0101"
        ));
    }
    let ok = match s.split_once('@') {
        Some((id, stamp)) => {
            is_il_id(id) && stamp.len() == 4 && stamp.bytes().all(|b| b.is_ascii_digit())
        }
        None => is_dash_id(s),
    };
    if one_line && ok {
        return Ok(());
    }
    Err(format!(
        "{flag} needs a task id such as zz-T0x@0101 or T93, not {}",
        py_repr(s)
    ))
}

/// Why: `reply <id> <text>`; the Architect's answer, delivered to who asked.
/// What: a task id that is malformed or has no stamp, or two different ones,
/// are refused before anything is written, exit 1, and so is a reply for a Codex
/// thread that is no IL body of its task ([`check_for_codex`]). A stored reply, new or
/// already there with the same text, is followed by [`wake`], so the same
/// command run again recovers a wake a crash left unclaimed. A task goes on
/// record between the two; a failure is one `codex task:` line and stops nothing.
/// Test: `a_first_reply_with_done_wakes_the_asking_thread`,
/// `a_reply_without_done_is_sent_in_full_too`,
/// `a_malformed_task_id_is_refused_before_anything_is_written`,
/// `an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for`,
/// `task_and_done_name_one_task`,
/// `a_crash_before_the_claim_is_recovered_by_the_same_command`,
/// `a_titled_or_prose_reply_is_refused_before_it_is_stored_on_both_entry_points`.
pub fn reply_and_send(
    mid: &str,
    body: &str,
    opts: Options<'_>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    let checked = [("--done", opts.done), ("--task", opts.task)]
        .into_iter()
        .filter_map(|(flag, id)| id.map(|id| check_task_id(flag, id)))
        .collect::<Result<Vec<()>, String>>();
    let refusal = match (checked, opts.done, opts.task) {
        (Err(why), _, _) => Some(why),
        (Ok(_), Some(a), Some(b)) if a != b => Some("--done and --task name two tasks".to_owned()),
        _ => None,
    };
    // #14516: a reply for a Codex thread is one IL body of its task, or nothing is stored.
    let refusal = refusal.or_else(|| check_for_codex(mid, body, opts, inbox).err());
    if let Some(why) = refusal {
        let e = format!("architect-mcp: {why}; no reply written\n");
        return outcome(String::new(), e, 1);
    }
    let mut o = reply(mid, body, opts.force, d, inbox);
    // Exit 0 means the reply is stored, "already replied" included.
    if o.code != 0 {
        return o;
    }
    // #14516: before the claim, so a concurrent call for a linked message sees the link.
    if let Some(task) = opts.done.or(opts.task) {
        let recorded = origin(inbox, mid).and_then(|asked| match asked {
            Some(asker) => record_task(inbox, mid, &asker, task, d.clock.now_unix()),
            None => Ok(()),
        });
        if let Err(why) = recorded {
            o.stdout.push_str(&format!(
                "codex task: {task} is not recorded for {mid}: {why}; repair it, then run the same command again\n"
            ));
        }
    }
    let line = match wake(mid, body, opts, d, inbox) {
        Ok(None) => return o,
        Ok(Some(line)) => line,
        Err(why) => format!("not sent: {why}"),
    };
    o.stdout.push_str(&format!("codex wake: {line}\n"));
    o
}

/// The text of the message `mid`, when it is in the queue and has one.
fn asked_text(inbox: &Inbox, mid: &str) -> Option<String> {
    let messages = inbox.messages();
    let asked = messages.iter().find(|m| m.id == mid)?;
    as_str(asked.field("text")).map(str::to_owned)
}

/// The refusal of a reply whose envelope names no task.
const NO_TASK: &str =
    "the reply names no task, and an IL body is bound to one (field 'task'); give --task or --done";

/// Why: #14516: no reference fallback, and nothing is stored for a Codex
/// thread that it cannot be sent.
/// What: for a message with a thread on record, a thread record that cannot be
/// read, or a reply with `--done`, `--task` or `--pointer`: `Err` unless the
/// reply is one IL body of the task its envelope names ([`bound_task`]); the
/// refusal names the code, field and line, and why the record could not be read.
/// Only a message with no thread on record and a reply without those flags passes
/// unchecked.
/// Test: `a_titled_or_prose_reply_is_refused_before_it_is_stored_on_both_entry_points`,
/// `a_body_of_another_task_is_refused_on_both_entry_points`,
/// `a_body_that_names_its_own_task_binds_nothing`,
/// `an_unreadable_thread_record_refuses_a_prose_reply_before_it_is_stored`.
fn check_for_codex(mid: &str, body: &str, opts: Options<'_>, inbox: &Inbox) -> Result<(), String> {
    let flagged = opts.done.is_some() || opts.task.is_some() || opts.pointer;
    // #14516: fail closed; a record that cannot be read may hold a thread for `mid`.
    let unread = match origin(inbox, mid) {
        Ok(None) if !flagged => return Ok(()),
        Ok(_) => None,
        Err(e) => Some(e),
    };
    let given = opts.done.or(opts.task);
    let checked = bound_task(given, asked_text(inbox, mid).as_deref())
        .and_then(|task| task.ok_or_else(|| NO_TASK.to_owned()))
        .and_then(|task| check_body(body, &task).map(|_| ()));
    checked.map_err(|why| match unread {
        Some(e) => format!("{e}, so the reply is checked as one for a Codex thread: {why}"),
        None => why,
    })
}

/// Why: one text for two linked messages must enter the thread once.
/// What: the event under which this text may have reached the receiver `r.to`
/// for a message of `r.origin` linked with `mid`. Only a claim that never started
/// shows that it did not; a claim that cannot be read is an error.
/// A `done:` claim is left out: its pointer named no text.
/// Test: `linked_messages_get_one_text_once`,
/// `two_linked_messages_at_once_make_one_queue_call`,
/// `what_is_not_the_same_linked_result_is_still_sent`,
/// `a_linked_text_that_may_have_arrived_is_not_sent_again`,
/// `an_unreadable_task_record_sends_no_second_copy_and_keeps_the_reply`.
fn reached_when_linked(
    inbox: &Inbox,
    outbox: &PyValue,
    mid: &str,
    r: &Route,
    task: Option<&str>,
    body: &str,
) -> Result<Option<String>, String> {
    let here = |row: &PyValue| may_name(row, &r.to);
    let others: HashSet<&str> = pairs(outbox)
        .unwrap_or_default()
        .iter()
        .filter(|(_, row)| here(row))
        .filter_map(|(event, _)| event.rsplit_once('-').map(|(id, _)| id))
        .filter(|id| *id != mid)
        .collect();
    if others.is_empty() {
        return Ok(None);
    }
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut same = Vec::new();
    let replies = stored_replies_where(&inbox.path("mcp-replies.jsonl"), |id| others.contains(id))?;
    for (id, _, said) in replies {
        let n = count.entry(id.clone()).or_default();
        *n += 1;
        let event = format!("{id}-{n}");
        let Some(row) = get(outbox, &event).filter(|r| here(r)) else {
            continue;
        };
        if strip(&said) != strip(body) {
            continue;
        }
        match as_str(get(row, "state")) {
            Some("failed") if never_started(row) => {}
            Some("held" | "refused") => {}
            Some("queued" | "acked" | "queuing" | "unknown" | "failed") => {
                let task = as_str(get(row, "task")).map(str::to_owned);
                same.push(Sent { id, event, task });
            }
            _ => {
                return Err(format!(
                    "the claim for {event} in codex-outbox.json is malformed"
                ));
            }
        }
    }
    let Some(first) = same.first() else {
        return Ok(None);
    };
    linked(inbox, mid, &r.origin, task, &same).map_err(|why| {
        format!(
            "{} has the same text and may be about the same task, but {why}; repair it, then run this again",
            first.event
        )
    })
}

/// Whether the sender of `mid` calls itself Codex, so a thread is waiting.
fn from_codex(inbox: &Inbox, mid: &str) -> bool {
    let messages = inbox.messages();
    let sender = messages.iter().find(|m| m.id == mid);
    as_str(sender.and_then(|m| m.field("sender"))).is_some_and(is_codex)
}

/// Why: a thread gets a reply once, whoever runs the command and how often.
/// What: finds the stored reply and so its event id, then under the lock
/// asks [`route`] for the receiver and Codex whether it is pinned, saves the claim (`queuing`, fsynced and
/// renamed) BEFORE the command runs, and its result after. `Ok(Some)` is the
/// text of an attempt that ran, `Err` why none did. With the switch off the thread
/// on record can still fetch the reply, and the line says so; without one it says
/// `held`. `Ok(None)` means there is nothing to say: the switch is off, the sender
/// is not Codex, no thread is on record and no Codex option was given.
/// Test: `the_claim_is_on_disk_before_the_queue_command_runs`,
/// `two_processes_with_one_reply_send_it_once`,
/// `concurrent_replies_are_each_sent_once`,
/// `a_forced_repeat_is_stored_and_never_sent_again`,
/// `a_forced_repeat_after_a_timeout_is_not_sent_again`,
/// `a_claim_on_any_row_of_a_text_covers_the_text`,
/// `a_crash_after_the_claim_is_never_queued_again`,
/// `a_timeout_is_never_queued_again`,
/// `a_non_zero_exit_is_never_queued_again`,
/// `a_claim_that_cannot_be_saved_queues_nothing_and_keeps_the_reply`,
/// `a_result_that_cannot_be_saved_is_never_queued_again`,
/// `a_redirected_send_killed_after_the_claim_is_never_queued_again`,
/// `a_reply_to_a_thread_that_is_not_pinned_is_held_and_its_origin_can_fetch_it`,
/// `a_thread_unpinned_while_a_reply_waits_gets_nothing`,
/// `a_thread_pinned_only_while_a_reply_waits_gets_nothing`,
/// `a_thread_repinned_while_a_reply_waits_gets_nothing`,
/// `a_thread_unpinned_between_two_tries_gets_nothing`,
/// `a_retry_needs_proof_that_the_pin_was_never_broken`,
/// `pinned_again_nothing_held_goes_out_by_itself`,
/// `an_accepted_message_without_an_ack_is_not_shown_as_handled`,
/// `a_send_under_way_when_the_thread_is_unpinned_is_not_sent_twice`,
/// `only_a_ready_hook_sends_a_reply`,
/// `a_pin_without_a_proven_time_sends_nothing`,
/// `a_reply_the_hook_refuses_at_delivery_is_listed_and_can_be_sent_again`,
/// `with_the_switch_off_the_thread_that_asked_can_still_fetch_its_reply`,
/// `with_the_switch_off_a_reply_that_no_thread_can_fetch_is_held`,
/// `without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued`,
/// `every_path_sends_the_header_and_one_il_body_only`,
/// `a_reply_that_binds_no_task_is_refused_and_not_stored`,
/// `a_receipt_is_stored_and_never_queued`.
fn wake(
    mid: &str,
    body: &str,
    opts: Options<'_>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Result<Option<String>, String> {
    let off = match inbox.path("codex-push.on").try_exists() {
        Ok(true) => None,
        Ok(false) => {
            let plain = opts.done.is_none() && opts.task.is_none() && !opts.pointer;
            if plain && !from_codex(inbox, mid) && matches!(origin(inbox, mid), Ok(None)) {
                return Ok(None);
            }
            Some("codex-push.on is absent, so waking is off".to_owned())
        }
        Err(e) => Some(format!("codex-push.on cannot be checked: {e}")),
    };
    // A reply that goes to no thread is held, whatever the switch says, and must
    // not wait for the lock.
    let to = route(inbox, mid)?.to;
    if let Some(why) = off {
        return Err(format!(
            "{why}; the reply is stored and the thread {to} can fetch it"
        ));
    }
    let task = opts.done.or(opts.task);
    // #14516: every message is the header and one IL body, which binds one task.
    let Some(bound) = bound_task(task, asked_text(inbox, mid).as_deref())? else {
        return Err(format!(
            "{NO_TASK}; the reply is stored and the thread {to} can fetch it"
        ));
    };

    let replies = stored_replies(&inbox.path("mcp-replies.jsonl"), mid)?;
    // Every row that holds this text: --force, or two processes at once, stores it again.
    let same: Vec<_> = replies
        .iter()
        .enumerate()
        .filter(|(_, r)| strip(&r.1) == strip(body))
        .map(|(i, r)| (format!("{mid}-{}", i + 1), r))
        .collect();
    let mut chosen = same
        .first()
        .ok_or("the stored reply was not found again in mcp-replies.jsonl")?;

    let default = ["/opt/homebrew/bin/codex".to_owned()];
    let codex = crate::bootstrap::command_var(d.env, "architect-mcp", "CODEX_PUSH_CMD", &default)
        .map_err(|e| e.trim_end().to_owned())?;
    if codex.is_empty() {
        return Err("CODEX_PUSH_CMD is blank".to_owned());
    }
    // #14516: the state when the reply is made; a no here holds it whatever comes later.
    let asked = d.clock.now_unix();
    let hook = folder(d.env)?;
    let first = check_pinned(&codex, &hook, &to);
    let entered = first.as_ref().ok().and_then(Pin::entered);

    // #14516: held until the result is saved, so a concurrent call reads a settled claim.
    let _held = lock(&inbox.path("codex-push.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-push.lock: {e}; run this again"))?;
    // #14516: again under the lock, so no redirect comes between this and the queue call.
    let r = route(inbox, mid)?;
    let mut outbox = load_outbox(inbox)?;
    // #14516: a message the hook refused at the delivery reached nobody; on record first.
    if settle(&mut outbox)? {
        let saved = write_atomic(
            &inbox.path("codex-outbox.json"),
            dumps(&outbox, Some(1), true),
        );
        saved.map_err(|e| {
            format!("a refusal of the hook could not be recorded ({e}); run this again")
        })?;
    }
    // #14516: a claim on any of the rows is a claim on the text; one that never
    // started is taken up again under its own event id.
    let mut used = 0;
    let mut was_held = false;
    for row in &same {
        covered_by_done_claim(&outbox, mid, &r.origin, row.1.0)?;
        let n = tries_used(&outbox, &row.0, &r.to)?;
        if n > used {
            (chosen, used) = (row, n);
        }
        if get(&outbox, &row.0).is_some_and(is_held) {
            (chosen, used, was_held) = (row, n, true);
        }
    }
    // The proof a retry needs; `None` for a first try.
    let retry = (used > 0).then(|| get(&outbox, &chosen.0).and_then(first_question));
    let was_refused =
        get(&outbox, &chosen.0).is_some_and(|row| as_str(get(row, "state")) == Some(REFUSED));
    if let Some(event) = reached_when_linked(inbox, &outbox, mid, &r, task, body)? {
        return Ok(Some(format!(
            "closed {mid} without a second send: {event} carried the same text for the same task to this thread"
        )));
    }
    let (event, stored) = (chosen.0.as_str(), chosen.1.1.as_str());
    let e = Event {
        id: event,
        task: &bound,
    };
    // #14516: the same form on every path, `reply` and `forward`: first try,
    // retry, redirect, `--send-held`. A receipt, or a row no longer a body of its
    // task, is claimed for nothing and queued never.
    let kind = compose(stored, &bound, opts.pointer).map_err(|why| {
        format!(
            "{event} goes to no thread: {why}; the reply is stored and the thread {} can fetch it",
            r.to
        )
    })?;
    let (form, shape) = match &kind {
        Form::Full(_) => ("full", "in full".to_owned()),
        Form::Reference(why) => ("pointer", format!("as a pointer: {why}")),
    };
    // #14516: written for the pin time the send is proven under.
    let message = |pinned: i64| render_message(&e, pinned, &kind);
    let hook_folder = hook.display().to_string();
    let now = d.clock.now_unix();
    let mut save = |state: &str, tries: i64, why: Option<&str>| {
        // `created` is for the Python sender, which reads it in every row.
        let mut row = vec![
            ("id", text(mid)),
            ("thread", text(&r.to)),
            ("created", PyValue::Float(now)),
            ("tries", PyValue::Int(PyInt::Small(tries))),
            ("state", text(state)),
            ("last", PyValue::Float(now)),
            ("form", text(form)),
        ];
        // #14516: the claim counts for the task it was sent for, and for no other.
        if let Some(task) = task {
            row.push(("task", text(task)));
        }
        // #14516: where the hook writes what it decided about this message.
        row.push(("hook", text(&hook_folder)));
        // #14516: only a command that never started is tried again.
        if state == "failed"
            && let Some(at) = entered
        {
            row.push(("asked", PyValue::Float(asked)));
            row.push(("entered", PyValue::Int(PyInt::Small(at))));
        }
        if let Some(why) = why {
            row.push(("why", text(why)));
        }
        set(&mut outbox, event, dict(row));
        write_atomic(
            &inbox.path("codex-outbox.json"),
            dumps(&outbox, Some(1), true),
        )
    };
    let stays = |why: String| {
        held(format!(
            "{why}; the reply is stored and the thread {} can fetch it; only the same command with --send-held sends it",
            r.to
        ))
    };
    if was_held && !opts.send_held {
        let what = if was_refused {
            "was refused at delivery by the hook of Codex"
        } else {
            "was held before"
        };
        return Err(stays(format!("{event} {what}")));
    }
    // #14516: asked again under the lock, as the last thing before the claim.
    let pinned = first.and_then(|_| {
        let question = d.clock.now_unix();
        let now = check_pinned(&codex, &hook, &r.to)?;
        // #14516: a held reply with `--send-held` counts as a first try: the earlier
        // answers count for nothing, this call's two must agree.
        let unbroken = match retry.filter(|_| !was_held) {
            // A redirect made meanwhile: the first answer was about another thread.
            None => r.to != to || now.unbroken_since(entered, asked),
            Some(proof) => proof.is_some_and(|(at, then)| now.unbroken_since(then, at)),
        };
        if !unbroken {
            return Err("pin not proven unbroken".to_owned());
        }
        // #14516: and in every case the pin of this moment, whose time the header carries.
        now.proven(question)
    });
    let pin = match pinned {
        Ok(pin) => pin,
        Err(why) => {
            let unsaved = save("held", used, Some(&why))
                .err()
                .map_or_else(String::new, |e| {
                    format!(
                        "; the hold could not be recorded ({e}), so the same command asks again"
                    )
                });
            return Err(stays(why) + &unsaved);
        }
    };
    let tries = used + 1;
    // #14516: claimed before it is queued; a crash from here on loses this wake, never repeats it.
    save("queuing", tries, None).map_err(|e| {
        format!("the claim could not be saved ({e}) and nothing was queued; if it reached the disk, this wake is lost")
    })?;
    let (state, why) = queue_for_pinned(&codex, pin, message);
    let saved = save(state, tries, None);
    let mut line = match state {
        "queued" if r.to != r.origin => {
            format!("queued {event} {shape}, to the target of the owner's explicit redirect")
        }
        "queued" => format!("queued {event} {shape}"),
        "unknown" => {
            format!("unknown for {event}: {why}; it may have arrived, so it is never repeated")
        }
        _ => format!("failed for {event}: {why}; nothing was queued"),
    };
    match saved {
        Err(e) => line.push_str(&format!(
            "; this result could not be saved ({e}), so there is no further attempt"
        )),
        Ok(()) if state == "failed" && tries < MAX_TRIES => {
            line.push_str("; run the same command again for one more attempt");
        }
        Ok(()) if state == "failed" => line.push_str("; there is no further attempt"),
        Ok(()) => {}
    }
    Ok(Some(line))
}
