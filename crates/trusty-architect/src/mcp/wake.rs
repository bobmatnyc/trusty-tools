//! `reply`: the text of each reply goes into the Codex thread that asked (#14516).
//!
//! Why: a reply in `mcp-replies.jsonl` reaches nobody by itself. The thread
//! that asked must get it, and must never get it twice. The `codex queue`
//! command has no idempotency key, so the claim is made here, before the
//! command runs: a message can be lost, never doubled.
//! What: [`reply_and_send`] stores the reply as [`reply`] does, then [`wake`]
//! claims and queues one message under the exclusive `flock` on
//! `codex-push.lock`. [`super::frame`] writes the message: the text in full,
//! or a pointer. The claim is the row `<mid>-<n>` of `codex-outbox.json`, `n`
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
//! Two messages of one thread and one task are linked ([`super::owed`]). A text
//! that may have reached the thread under one of them is not queued for another:
//! that reply is stored, which closes its message, and has no claim of its own.
//! A claim's `state` decides what a later call may do:
//!
//! | state | meaning | a later call |
//! |---|---|---|
//! | `queuing` | claimed; the run ended without a saved result | queues nothing, ever |
//! | `queued`, `acked` | the command exited 0; the Python sender saw it read | queues nothing, ever |
//! | `unknown` | non-zero exit, timeout, killed by a signal, or not waited on | queues nothing, ever |
//! | `failed`, 1 try | the command could not be started | may try once more |
//! | `failed`, 2 tries | the same, twice | queues nothing, ever |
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
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::Duration;

use super::Deps;
use super::claims::{
    MAX_TRIES, covered_by_done_claim, load_outbox, may_name, never_started, tries_used,
};
use super::codex::is_codex;
use super::frame::{Event, full, pointer, pointer_reason};
use super::owed::{Sent, linked, record_task};
use super::route::{Route, origin, route};
use super::verbs::{reply, stored_replies, stored_replies_where};
use crate::inbox::cursor::Inbox;
use crate::ledger::store::{lock, write_atomic};
use crate::process::{RunFailure, run_bounded_group_closed};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::{collapse_space, py_repr, strip};
use crate::pyval::{dumps, get};
use crate::tasks::track::tag::{is_dash_id, is_il_id};
use crate::writers::{Outcome, outcome};

/// `QUEUE_TIMEOUT` of the Python sender.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for another writer: longer than two holders' queue runs.
#[cfg(not(test))]
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(60);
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
/// are refused before anything is written, exit 1. A stored reply, new or
/// already there with the same text, is followed by [`wake`], so the same
/// command run again recovers a wake a crash left unclaimed. A task goes on
/// record between the two; a failure is one `codex task:` line and stops nothing.
/// Test: `a_first_reply_with_done_wakes_the_asking_thread`,
/// `a_reply_without_done_is_sent_in_full_too`,
/// `a_malformed_task_id_is_refused_before_anything_is_written`,
/// `an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for`,
/// `task_and_done_name_one_task`,
/// `a_crash_before_the_claim_is_recovered_by_the_same_command`.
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

/// Runs the queue command once: the claim's new state, and why it is not `queued`.
fn queue(argv: &[String]) -> (&'static str, String) {
    let Some((prog, rest)) = argv.split_first() else {
        return ("failed", "the queue command is empty".to_owned());
    };
    let mut cmd = Command::new(prog);
    cmd.args(rest);
    match run_bounded_group_closed(cmd, QUEUE_TIMEOUT) {
        Ok(f) if f.status.success() => ("queued", String::new()),
        Ok(f) => match (f.status.code(), f.status.signal()) {
            (Some(code), _) => {
                let said = collapse_space(&String::from_utf8_lossy(&f.stderr));
                let said: String = said.chars().take(300).collect();
                // #14516: nobody has shown that such an exit queued nothing.
                ("unknown", format!("exit {code}: {said}"))
            }
            // Killed part way: the line may already be in the queue.
            (None, signal) => (
                "unknown",
                format!("killed by signal {}", signal.unwrap_or(0)),
            ),
        },
        Err(RunFailure::Spawn(e)) => ("failed", format!("could not start {prog}: {e}")),
        Err(RunFailure::Timeout) => {
            let secs = QUEUE_TIMEOUT.as_secs();
            ("unknown", format!("no result within {secs} s"))
        }
        Err(RunFailure::Wait(e)) => ("unknown", format!("could not wait for it: {e}")),
    }
}

/// Whether the sender of `mid` calls itself Codex, so a thread is waiting.
fn from_codex(inbox: &Inbox, mid: &str) -> bool {
    let messages = inbox.messages();
    let sender = messages.iter().find(|m| m.id == mid);
    as_str(sender.and_then(|m| m.field("sender"))).is_some_and(is_codex)
}

/// Why: a thread gets a reply once, whoever runs the command and how often.
/// What: finds the stored reply and so its event id, then under the lock
/// asks [`route`] for the receiver, saves the claim (`queuing`, fsynced and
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
/// `with_the_switch_off_the_thread_that_asked_can_still_fetch_its_reply`,
/// `with_the_switch_off_a_reply_that_no_thread_can_fetch_is_held`,
/// `without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued`.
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
    let mut argv =
        crate::bootstrap::command_var(d.env, "architect-mcp", "CODEX_PUSH_CMD", &default)
            .map_err(|e| e.trim_end().to_owned())?;
    if argv.is_empty() {
        return Err("CODEX_PUSH_CMD is blank".to_owned());
    }
    argv.extend(["queue", "--disable", "daemon_auto_start", "--thread"].map(String::from));

    // #14516: held until the result is saved, so a concurrent call reads a settled claim.
    let _held = lock(&inbox.path("codex-push.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-push.lock: {e}; run this again"))?;
    // #14516: again under the lock, so no redirect comes between this and the queue call.
    let r = route(inbox, mid)?;
    let mut outbox = load_outbox(inbox)?;
    // #14516: a claim on any of the rows is a claim on the text; one that never
    // started is taken up again under its own event id.
    let mut used = 0;
    for row in &same {
        covered_by_done_claim(&outbox, mid, &r.origin, row.1.0)?;
        let n = tries_used(&outbox, &row.0, &r.to)?;
        if n > used {
            (chosen, used) = (row, n);
        }
    }
    let task = opts.done.or(opts.task);
    if let Some(event) = reached_when_linked(inbox, &outbox, mid, &r, task, body)? {
        return Ok(Some(format!(
            "closed {mid} without a second send: {event} carried the same text for the same task to this thread"
        )));
    }
    let tries = used + 1;
    let (event, stored) = (chosen.0.as_str(), chosen.1.1.as_str());
    let e = Event {
        mid,
        id: event,
        task,
        done: opts.done.is_some(),
    };
    let reason = if opts.pointer {
        Some("as asked")
    } else {
        pointer_reason(stored)
    };
    let (form, message, shape) = match reason {
        None => ("full", full(&e, stored), "in full".to_owned()),
        Some(why) => ("pointer", pointer(&e), format!("as a pointer: {why}")),
    };
    argv.extend([r.to.clone(), "--message".to_owned(), message]);
    let now = d.clock.now_unix();
    let mut save = |state: &str| {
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
        set(&mut outbox, event, dict(row));
        write_atomic(
            &inbox.path("codex-outbox.json"),
            dumps(&outbox, Some(1), true),
        )
    };
    // #14516: claimed before it is queued; a crash from here on loses this wake, never repeats it.
    save("queuing").map_err(|e| {
        format!("the claim could not be saved ({e}) and nothing was queued; if it reached the disk, this wake is lost")
    })?;
    let (state, why) = queue(&argv);
    let saved = save(state);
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
