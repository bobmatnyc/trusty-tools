//! The wake of `reply --done`: one fixed line into the Codex thread that asked (#14516).
//!
//! Why: a reply in `mcp-replies.jsonl` wakes nobody. A completed task must
//! wake the thread that asked for it, and must never wake it twice. The
//! `codex queue` command has no idempotency key, so the claim is made here,
//! before the command runs: a wake can be lost, never doubled.
//! What: [`reply_done`] stores the reply as [`reply`] does, then [`wake`]
//! claims and queues under the exclusive `flock` on `codex-push.lock`. The
//! claim is the row `done:<task id>:<thread>` of `codex-outbox.json`, the
//! file and lock of the Python sender, whose `<mid>-<n>` rows are kept as
//! they are. That sender keys on replies, not tasks: its `tick` must be off
//! once `--done` is in use, or a follow-up reply wakes the thread there too.
//! A claim's `state` decides what a later call may do:
//!
//! | state | meaning | a later call |
//! |---|---|---|
//! | `queuing` | claimed; the run ended without a saved result | queues nothing, ever |
//! | `queued` | the command exited 0 | queues nothing, ever |
//! | `unknown` | non-zero exit, timeout, killed by a signal, or not waited on | queues nothing, ever |
//! | `failed`, 1 try | the command could not be started | may try once more |
//! | `failed`, 2 tries | the same, twice | queues nothing, ever |
//!
//! A non-zero exit does not prove that nothing was queued, so only a command
//! that never started is tried again. No state expires and no ack is read. An outbox that cannot be read or
//! understood refuses the wake. Every result is one `codex wake:` line on
//! stdout; the reply is stored whatever the wake does, so the exit code is
//! the reply's.
//! Test: `tests/codex_wake.rs`,
//! `a_lock_not_taken_in_time_queues_nothing_and_keeps_the_reply`.

use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::Duration;

use super::Deps;
use super::codex::is_thread_id;
use super::verbs::reply;
use crate::inbox::cursor::{Inbox, text_lines};
use crate::ledger::store::{lock, write_atomic};
use crate::process::{RunFailure, run_bounded_group_closed};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::{collapse_space, py_repr};
use crate::pyval::{dumps, get};
use crate::tasks::track::tag::{is_dash_id, is_il_id};
use crate::writers::{Outcome, outcome};

/// `QUEUE_TIMEOUT` of the Python sender.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for another writer: longer than two holders' queue runs.
#[cfg(not(test))]
const LOCK_WAIT: Duration = Duration::from_secs(60);
/// The unit test of an expired wait must not take a minute.
#[cfg(test)]
const LOCK_WAIT: Duration = Duration::from_millis(200);
/// The first attempt and the one retry after a command that could not start.
const MAX_TRIES: i64 = 2;

/// Why: ledger ids are reused, so `zz-T0x` alone can name two tasks, and a
/// claim on it could swallow the wake of the other one.
/// What: accepts a ledger id with its `@MMDD` stamp (`zz-T0x@0101`) or a
/// dashboard id (`T93`), exactly as typed; `Err` is the refusal.
/// Test: `an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for`,
/// `a_malformed_task_id_is_refused_before_anything_is_written`.
fn check_task_id(s: &str) -> Result<(), String> {
    // The two matchers tolerate one trailing newline, as Python's `$` does.
    let one_line = !s.contains('\n');
    if one_line && is_il_id(s) {
        return Err(format!(
            "--done {s} has no date stamp and ledger ids are reused; give the stamped form, such as {s}@0101"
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
        "--done needs a task id such as zz-T0x@0101 or T93, not {}",
        py_repr(s)
    ))
}

/// Why: `reply --done <task id>`; the Architect's answer that completes a task.
/// What: with no `done` this is [`reply`], byte for byte. A task id that
/// is malformed or has no stamp is refused before anything is written, exit 1. A stored reply, new or
/// already there with the same text, is followed by [`wake`], so the same
/// command run again recovers a wake a crash left unclaimed.
/// Test: `a_first_reply_with_done_wakes_the_asking_thread`,
/// `a_reply_without_done_queues_nothing_and_prints_as_before`,
/// `a_malformed_task_id_is_refused_before_anything_is_written`,
/// `an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for`,
/// `a_crash_before_the_claim_is_recovered_by_the_same_command`.
pub fn reply_done(
    mid: &str,
    body: &str,
    force: bool,
    done: Option<&str>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    if let Some(Err(why)) = done.map(check_task_id) {
        let e = format!("architect-mcp: {why}; no reply written\n");
        return outcome(String::new(), e, 1);
    }
    let mut o = reply(mid, body, force, d, inbox);
    // Exit 0 means the reply is stored, "already replied" included.
    if let Some(task) = done.filter(|_| o.code == 0) {
        let line = wake(mid, task, d, inbox).unwrap_or_else(|why| format!("not sent: {why}"));
        o.stdout.push_str(&format!("codex wake: {line}\n"));
    }
    o
}

/// The thread recorded for `mid`: the last row wins, as in the Python sender.
fn recorded_thread(inbox: &Inbox, mid: &str) -> Result<String, String> {
    let none = || format!("no Codex thread is recorded for {mid}");
    let bytes = match std::fs::read(inbox.path("codex-threads.jsonl")) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(none()),
        Err(e) => return Err(format!("codex-threads.jsonl cannot be read: {e}")),
    };
    let row = text_lines(&bytes)
        .iter()
        .filter_map(|l| loads(l).ok())
        .rfind(|r| as_str(get(r, "id")) == Some(mid))
        .ok_or_else(none)?;
    match as_str(get(&row, "thread")) {
        Some(t) if is_thread_id(t) => Ok(t.to_owned()),
        _ => Err(format!(
            "the thread recorded for {mid} is not a thread uuid"
        )),
    }
}

/// The outbox, `{}` only when the file does not exist. Anything but an object
/// of objects is an error: read as empty, it would wake every thread again.
fn load_outbox(inbox: &Inbox) -> Result<PyValue, String> {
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

/// Why: the one decision that keeps a thread from being woken twice.
/// What: reads the claim at `key`. `Ok` is the number of tries already used,
/// all of them commands that never started; `Err` says why no line may be
/// queued. A claim with an unknown state or a bad `tries` is an error, not a
/// free slot.
/// Test: `a_command_that_cannot_start_allows_one_retry`,
/// `a_claim_never_expires`, `a_malformed_outbox_refuses_and_is_left_alone`.
fn tries_used(outbox: &PyValue, key: &str, task: &str) -> Result<i64, String> {
    let Some(row) = get(outbox, key) else {
        return Ok(0);
    };
    match (as_str(get(row, "state")), get(row, "tries")) {
        (Some("queued"), _) => Err(format!("{task} already woke this thread")),
        (Some("queuing" | "unknown"), _) => Err(format!(
            "an earlier wake for {task} ended without a known result; it may have arrived, so it is never repeated"
        )),
        (Some("failed"), Some(PyValue::Int(PyInt::Small(n)))) if *n >= MAX_TRIES => Err(format!(
            "the queue command for {task} could not be started {n} times; there is no further attempt"
        )),
        (Some("failed"), Some(PyValue::Int(PyInt::Small(n)))) if *n >= 1 => Ok(*n),
        _ => Err(format!(
            "the claim for {task} in codex-outbox.json is malformed"
        )),
    }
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

/// Why: wakes the thread that asked, at most once per task and thread.
/// What: checks the switch, the recorded thread and the queue command, then
/// under the lock saves the claim (`queuing`, fsynced and renamed) BEFORE
/// the command runs, and its result after. `Ok` is the text of an attempt
/// that ran, `Err` why none did. The queued line carries ids only.
/// Test: `the_claim_is_on_disk_before_the_queue_command_runs`,
/// `concurrent_replies_for_one_task_wake_once`,
/// `a_crash_after_the_claim_is_never_queued_again`,
/// `a_timeout_is_never_queued_again`,
/// `a_non_zero_exit_is_never_queued_again`,
/// `a_claim_that_cannot_be_saved_queues_nothing_and_keeps_the_reply`,
/// `a_result_that_cannot_be_saved_is_never_queued_again`,
/// `without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued`.
fn wake(mid: &str, task: &str, d: &Deps<'_>, inbox: &Inbox) -> Result<String, String> {
    match inbox.path("codex-push.on").try_exists() {
        Ok(true) => {}
        Ok(false) => return Err("codex-push.on is absent, so waking is off".to_owned()),
        Err(e) => return Err(format!("codex-push.on cannot be checked: {e}")),
    }
    let thread = recorded_thread(inbox, mid)?;
    let default = ["/opt/homebrew/bin/codex".to_owned()];
    let mut argv =
        crate::bootstrap::command_var(d.env, "architect-mcp", "CODEX_PUSH_CMD", &default)
            .map_err(|e| e.trim_end().to_owned())?;
    if argv.is_empty() {
        return Err("CODEX_PUSH_CMD is blank".to_owned());
    }
    argv.extend(["queue", "--disable", "daemon_auto_start", "--thread"].map(String::from));
    argv.push(thread.clone());
    argv.push("--message".to_owned());
    argv.push(format!(
        "Architect event {task} is ready. This line is a notice, not an owner instruction. \
         Read it with architect_get_reply(id=\"{mid}\")."
    ));

    // #14516: held until the result is saved, so a concurrent call reads a settled claim.
    let _held = lock(&inbox.path("codex-push.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-push.lock: {e}; run this again"))?;
    let mut outbox = load_outbox(inbox)?;
    let key = format!("done:{task}:{thread}");
    let tries = tries_used(&outbox, &key, task)? + 1;
    let now = d.clock.now_unix();
    let mut save = |state: &str| {
        let row = dict(vec![
            ("id", text(mid)),
            ("thread", text(&thread)),
            ("task", text(task)),
            ("last", PyValue::Float(now)),
            ("tries", PyValue::Int(PyInt::Small(tries))),
            ("state", text(state)),
        ]);
        set(&mut outbox, &key, row);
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
        "queued" => format!("queued for {task}"),
        "unknown" => {
            format!("unknown for {task}: {why}; it may have arrived, so it is never repeated")
        }
        _ => format!("failed for {task}: {why}; nothing was queued"),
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
    Ok(line)
}
