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
//! A reply about a task that moved away from the thread that asked goes to the
//! task's owner ([`super::owners::target`]); its claim keeps task and generation.
//! The event id stays, so what was sent before the move is not sent again.
//!
//! A non-zero exit does not prove that nothing was queued, so only a command
//! that never started is tried again. No state expires and no ack is read.
//! Rows `done:<task>:<thread>` are claims of the version that sent one pointer
//! per task; [`covered_by_done_claim`] says what they still stop. An outbox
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
use super::codex::is_thread_id;
use super::frame::{Event, full, pointer, pointer_reason};
use super::owed::{linked, record_task};
use super::owners::{Owners, Target, target};
use super::verbs::{reply, stored_replies, stored_replies_where};
use crate::inbox::cursor::{Inbox, text_lines};
use crate::ledger::store::{lock, write_atomic};
use crate::process::{RunFailure, run_bounded_group_closed};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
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
/// The first attempt and the one retry after a command that could not start.
const MAX_TRIES: i64 = 2;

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
        let recorded = recorded_thread(inbox, mid).and_then(|asked| match asked {
            Some(a) => record_task(inbox, mid, &a.thread, task, d.clock.now_unix()),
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

/// The thread a message came from.
pub(super) struct Asked {
    pub(super) thread: String,
    /// Linked with the Python sender's `record`, not by the server: the row has a `ts`.
    by_hand: bool,
}

/// Why: a text must reach the thread that asked and no other.
/// What: the one thread recorded for `mid`; `Ok(None)` when there is no row.
/// Two threads, or a thread that is no uuid, are an error, not a guess.
/// Test: `two_threads_for_one_message_get_nothing`,
/// `without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued`.
pub(super) fn recorded_thread(inbox: &Inbox, mid: &str) -> Result<Option<Asked>, String> {
    let bytes = match std::fs::read(inbox.path("codex-threads.jsonl")) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("codex-threads.jsonl cannot be read: {e}")),
    };
    let mut found: Option<Asked> = None;
    for row in text_lines(&bytes).iter().filter_map(|l| loads(l).ok()) {
        if as_str(get(&row, "id")) != Some(mid) {
            continue;
        }
        let Some(thread) = as_str(get(&row, "thread")).filter(|t| is_thread_id(t)) else {
            return Err(format!(
                "the thread recorded for {mid} is not a thread uuid"
            ));
        };
        let by_hand = get(&row, "ts").is_some();
        match &mut found {
            Some(a) if a.thread != thread => {
                return Err(format!("two Codex threads are recorded for {mid}"));
            }
            Some(a) => a.by_hand |= by_hand,
            None => {
                found = Some(Asked {
                    thread: thread.to_owned(),
                    by_hand,
                });
            }
        }
    }
    Ok(found)
}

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

/// Why: the one decision that keeps a reply from being sent twice.
/// What: reads the claim at `event`. `Ok` is the number of tries already used,
/// all of them commands that never started; `Err` says why nothing may be
/// queued. A claim with an unknown state or a bad `tries` is an error, not a
/// free slot.
/// Test: `a_command_that_cannot_start_allows_one_retry`,
/// `a_claim_never_expires`, `a_claim_of_the_python_sender_stops_its_reply`,
/// `a_malformed_outbox_refuses_and_is_left_alone`.
fn tries_used(outbox: &PyValue, event: &str) -> Result<i64, String> {
    let Some(row) = get(outbox, event) else {
        return Ok(0);
    };
    match (as_str(get(row, "state")), get(row, "tries")) {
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
        _ => Err(format!(
            "the claim for {event} in codex-outbox.json is malformed"
        )),
    }
}

/// Why: one text for two linked messages must enter the thread once.
/// What: the event under which this text may have reached `thread`, or any
/// owner of the same task, for a message linked with `mid`. Only a claim that
/// never started (`failed`, with a `form`) shows that it did not; a claim that
/// cannot be read is an error.
/// A `done:` claim is left out: its pointer named no text.
/// Test: `linked_messages_get_one_text_once`,
/// `two_linked_messages_at_once_make_one_queue_call`,
/// `what_is_not_the_same_linked_result_is_still_sent`,
/// `a_linked_text_that_may_have_arrived_is_not_sent_again`,
/// `what_the_earlier_owner_got_is_not_sent_again`,
/// `an_owner_in_between_counts_for_its_task`,
/// `an_unreadable_task_record_sends_no_second_copy_and_keeps_the_reply`.
fn reached_when_linked(
    inbox: &Inbox,
    outbox: &PyValue,
    mid: &str,
    thread: &str,
    task: Option<&str>,
    body: &str,
) -> Result<Option<String>, String> {
    let owners = Owners::load(inbox)?;
    let sharers = owners.sharers(thread);
    // A claim without a thread could be for this one.
    let here = |row: &PyValue| as_str(get(row, "thread")).is_none_or(|t| sharers.contains(t));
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
            Some("failed") if get(row, "form").is_some() => {}
            Some("queued" | "acked" | "queuing" | "unknown" | "failed") => {
                let to = as_str(get(row, "thread")).map(str::to_owned);
                same.push((id, event, to));
            }
            _ => {
                return Err(format!(
                    "the claim for {event} in codex-outbox.json is malformed"
                ));
            }
        }
    }
    if same.is_empty() {
        return Ok(None);
    }
    linked(inbox, mid, thread, task, &same, &owners).map_err(|why| {
        let (_, event, _) = &same[0];
        format!(
            "{event} has the same text and may be about the same task, but {why}; repair it, then run this again"
        )
    })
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
fn covered_by_done_claim(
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

/// Why: a thread gets a reply once, whoever runs the command and how often.
/// What: finds the thread, the stored reply and so its event id, then under
/// the lock saves the claim (`queuing`, fsynced and renamed) BEFORE the
/// command runs, and its result after. `Ok(Some)` is the text of an attempt
/// that ran, `Err` why none did. `Ok(None)` means there is nothing to say: the
/// switch is off, no thread is on record and no Codex option was given.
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
/// `with_the_switch_off_only_a_message_from_a_thread_is_reported`,
/// `without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued`.
fn wake(
    mid: &str,
    body: &str,
    opts: Options<'_>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Result<Option<String>, String> {
    let on = inbox
        .path("codex-push.on")
        .try_exists()
        .map_err(|e| format!("codex-push.on cannot be checked: {e}"))?;
    let asked = recorded_thread(inbox, mid);
    if !on {
        let plain = opts.done.is_none() && opts.task.is_none() && !opts.pointer;
        if plain && matches!(asked, Ok(None)) {
            return Ok(None);
        }
        return Err("codex-push.on is absent, so waking is off".to_owned());
    }
    let asked = asked?.ok_or_else(|| format!("no Codex thread is recorded for {mid}"))?;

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
    let mut outbox = load_outbox(inbox)?;
    let task = opts.done.or(opts.task);
    // #14516: under the lock, so no handoff comes between this and the queue call.
    let Target {
        thread,
        moved,
        owned,
    } = target(inbox, mid, &asked.thread, task)?;
    // #14516: a claim on any of the rows is a claim on the text; one that never
    // started is taken up again under its own event id.
    let mut used = 0;
    for row in &same {
        covered_by_done_claim(&outbox, mid, &asked.thread, row.1.0)?;
        let n = tries_used(&outbox, &row.0)?;
        if n > used {
            (chosen, used) = (row, n);
        }
    }
    if let Some(event) = reached_when_linked(inbox, &outbox, mid, &thread, task, body)? {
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
    } else if asked.by_hand && !moved {
        Some("the thread was linked by hand")
    } else {
        pointer_reason(stored)
    };
    let (form, message, shape) = match reason {
        None => ("full", full(&e, stored), "in full".to_owned()),
        Some(why) => ("pointer", pointer(&e), format!("as a pointer: {why}")),
    };
    argv.extend([thread.clone(), "--message".to_owned(), message]);
    let now = d.clock.now_unix();
    let mut save = |state: &str| {
        // `created` is for the Python sender, which reads it in every row.
        let mut row = vec![
            ("id", text(mid)),
            ("thread", text(&thread)),
            ("created", PyValue::Float(now)),
            ("tries", PyValue::Int(PyInt::Small(tries))),
            ("state", text(state)),
            ("last", PyValue::Float(now)),
            ("form", text(form)),
        ];
        if let Some((task, generation)) = &owned {
            row.push(("task", text(task)));
            row.push(("generation", PyValue::Int(PyInt::Small(*generation))));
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
        "queued" if moved => format!("queued {event} {shape}, to the new owner of its task"),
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
