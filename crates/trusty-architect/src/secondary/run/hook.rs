//! The two hook commands of a separate run, `run-tool` and `run-start` (#13886).
//!
//! Why: Claude Code reads a hook that fails or hangs as "go on", so each command
//! must end in time, with an answer that a fault cannot change (SPEC SU-20).
//! What: [`answer`] takes exactly `--users DIR --request ID` and gives the
//! output; [`main`] is the program around it, always with [`LIMIT`]. They never
//! read `current.json`, the environment, the checkout or tmux. `run-tool` has
//! two ends: allow (no output) or [`DENY`]; there is no "inactive".
//! Test: `tests/secondary_run_binary.rs`, `tests/secondary_run_tool.rs`,
//! `tests/secondary_run_start.rs`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::{record, start, tool};
use crate::pyjson_load::PyValue;
use crate::secondary::audit::sorted;
use crate::secondary::fsio::{SyncFn, append_existing_within};
use crate::secondary::pyerr::PyErr;
use crate::secondary::time::Stamp;
use crate::writers::{Outcome, outcome};

/// Every denial, whatever its reason: a reason, path or rule here would reach
/// the secondary user through the model's answer.
pub const DENY: &str = "{\"hookSpecificOutput\": {\"hookEventName\": \"PreToolUse\", \"permissionDecision\": \"deny\", \"permissionDecisionReason\": \"This call is not available. Use only the files named in your instructions.\"}}\n";
/// `run-start`'s one line for every fault.
const NOT_PREPARED: &str = "The run was not prepared.\n";
/// The whole time of one command, its input included. Nothing outside this
/// file can change it for the program.
const LIMIT: Duration = Duration::from_secs(4);
/// How long a row that has begun may still take after the limit.
const GRACE: Duration = Duration::from_secs(1);
/// The stack of each thread. Without it, `RUST_MIN_STACK` in the environment
/// would set the size.
const STACK: usize = 8 * 1024 * 1024;
/// A longer hook input is read as no input.
const MAX_INPUT: u64 = 1024 * 1024;

/// A reason: the SPEC rule and the internal code of the per-run row.
pub(super) type Why = (&'static str, &'static str);

/// Why: a call that is denied by the time limit must not get an allow row later.
/// What: the worker commits before it writes the per-run row, the waiting side
/// closes at the limit, and only the first of the two succeeds.
/// Test: `the_gate_opens_for_one_side_only`.
#[derive(Default)]
pub(super) struct Gate(AtomicU8);

impl Gate {
    fn take(&self, side: u8) -> bool {
        self.0
            .compare_exchange(0, side, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
    /// The worker's side: `true` when the row may be written.
    pub(super) fn commit(&self) -> bool {
        self.take(1)
    }
    /// The waiting side: `true` when no row will be written.
    pub(super) fn close(&self) -> bool {
        self.take(2)
    }
}

/// Why: the binary must recognise the two commands before its old parser, and
/// must never end with a code that Claude Code reads as "go on".
/// What: `None` for any other command. Prints [`answer`] with the limit of 4 s. It
/// exits 2, which blocks a tool call, for a panic or an answer it cannot print.
/// Test: `the_real_program_allows_a_listed_file`,
/// `every_denial_prints_the_same_bytes`, `the_programs_limit_is_four_seconds`,
/// `a_denial_that_cannot_be_printed_exits_two`.
pub fn main(args: &[String]) -> Option<u8> {
    if !matches!(args.first()?.as_str(), "run-tool" | "run-start") {
        return None;
    }
    // A panic message names source paths; the default hook would print it.
    std::panic::set_hook(Box::new(|_| {}));
    let ended = std::panic::catch_unwind(|| {
        let out = answer(args, read_stdin, LIMIT)?;
        let mut stdout = std::io::stdout();
        stdout.write_all(out.stdout.as_bytes()).ok()?;
        stdout.flush().ok()?;
        let _ = std::io::stderr().write_all(out.stderr.as_bytes());
        u8::try_from(out.code).ok()
    });
    Some(ended.ok().flatten().unwrap_or(2))
}

/// Why: the commands' answers, apart from the process, so that a test on a busy
/// machine can give them more time than the program has.
/// What: `None` for any other command. `run-tool` answers nothing (allow) or
/// [`DENY`], both with code 0; `run-start` answers code 0, or 1 with one fixed
/// line. `input` reads the hook input. `run-tool` answers within `limit`, and one
/// second more when its last row is being written. `run-start` has `limit` for
/// the input and waits half of `limit` for each of its two locks.
/// Test: `a_listed_file_is_allowed_with_one_row_in_each_log`,
/// `a_full_folder_gets_no_copies_and_no_start_row`.
pub fn answer(
    args: &[String],
    input: impl FnOnce() -> Vec<u8> + Send + 'static,
    limit: Duration,
) -> Option<Outcome> {
    let verb = args.first()?.as_str();
    let (target, wait) = (target(args), limit / 2);
    match verb {
        "run-tool" => {
            let allowed = target.is_some_and(|(users, id)| {
                bounded(limit, move |gate| {
                    tool::allows(&users, &id, &input(), wait, gate)
                })
            });
            let text = if allowed { "" } else { DENY };
            Some(outcome(text.to_owned(), String::new(), 0))
        }
        "run-start" => {
            let done = target.is_some_and(|(users, id)| {
                // The copies are removed by this thread, so it is not the one
                // that is left behind at the limit.
                let input = within(limit, input);
                input.is_some_and(|i| start::prepares(&users, &id, &i, wait))
            });
            let (text, code) = if done { ("", 0) } else { (NOT_PREPARED, 1) };
            Some(outcome(String::new(), text.to_owned(), code))
        }
        _ => None,
    }
}

/// The users directory and the request id: exactly `--users DIR --request ID`.
fn target(args: &[String]) -> Option<(PathBuf, String)> {
    match args {
        [_, u, dir, r, id] if u == "--users" && r == "--request" => {
            Some((PathBuf::from(dir), id.clone()))
        }
        _ => None,
    }
}

/// Why: a thread's stack must not depend on the environment.
/// What: runs `work` in a thread with a stack of [`STACK`]; `false` when the
/// thread cannot start.
/// Test: `a_stack_size_in_the_environment_changes_nothing`.
fn spawn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> bool {
    let thread = std::thread::Builder::new().stack_size(STACK);
    thread.spawn(work).is_ok()
}

/// Why: a hook that faults or hangs must still end in a denial (SU-20).
/// What: `work`'s answer when it comes within `limit`; `false` for a panic, a
/// thread that cannot start and the time limit. A row that is already being
/// written gets [`GRACE`] more.
/// Test: `a_panic_a_fault_and_a_late_answer_all_deny`.
fn bounded(limit: Duration, work: impl FnOnce(&Gate) -> bool + Send + 'static) -> bool {
    let gate = Arc::new(Gate::default());
    let (tx, rx) = mpsc::channel();
    let theirs = Arc::clone(&gate);
    if !spawn(move || tx.send(work(&theirs))) {
        return false;
    }
    match rx.recv_timeout(limit) {
        Ok(allowed) => allowed,
        Err(mpsc::RecvTimeoutError::Disconnected) => false,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            !gate.close() && rx.recv_timeout(GRACE).unwrap_or(false)
        }
    }
}

/// `read`'s result when it comes within `limit`.
fn within(limit: Duration, read: impl FnOnce() -> Vec<u8> + Send + 'static) -> Option<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    if !spawn(move || tx.send(read())) {
        return None;
    }
    rx.recv_timeout(limit).ok()
}

/// The hook input; empty, which is no valid input, when it cannot be read or
/// is longer than [`MAX_INPUT`].
fn read_stdin() -> Vec<u8> {
    let mut buf = Vec::new();
    match std::io::stdin().take(MAX_INPUT + 1).read_to_end(&mut buf) {
        Ok(n) if n as u64 <= MAX_INPUT => buf,
        _ => Vec::new(),
    }
}

/// Why: `id` comes from the command line, and a path as an id would lead to a
/// `guard.jsonl` elsewhere.
/// What: appends one row to the run's `guard.jsonl`, unless `id` is no valid
/// request id or `go` refuses.
/// Test: `an_invalid_request_id_leaves_no_run_row_and_no_text`.
///
/// # Errors
/// `ValueError` for the id; else as [`append_existing_within`].
pub(super) fn run_row(
    users: &Path,
    id: &str,
    kind: &str,
    mut pairs: Vec<(&str, PyValue)>,
    wait: Duration,
    sync: SyncFn,
    go: impl FnOnce() -> bool,
) -> Result<(), PyErr> {
    if !record::is_id(id) {
        return Err(PyErr::value("bad request id"));
    }
    pairs.push(("ts", s(&Stamp::now_utc().iso())));
    pairs.push(("request_id", s(id)));
    pairs.push(("row", s(kind)));
    let path = record::state_dir(users, id).join("guard.jsonl");
    append_existing_within(&path, &sorted(pairs), wait, sync, go)
}

pub(super) fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

/// A name or id from the hook input for a row; empty when it could be text or
/// a path.
pub(super) fn token(v: Option<&PyValue>) -> PyValue {
    let plain = |t: &str| {
        t.len() <= 128
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    };
    match v {
        Some(PyValue::Str(t)) if plain(t) => s(t),
        _ => s(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_secs(60);

    #[test]
    fn a_panic_a_fault_and_a_late_answer_all_deny() {
        assert!(bounded(SOON, |_| true));
        assert!(!bounded(SOON, |_| false));
        assert!(!bounded(SOON, |_| panic!("invented fault")));
        // The worker outlives the limit and may then write no row.
        let (tx, rx) = mpsc::channel();
        let (seen, told) = mpsc::channel();
        assert!(!bounded(Duration::from_millis(20), move |gate| {
            let _ = rx.recv();
            let _ = seen.send(gate.commit());
            true
        }));
        tx.send(()).unwrap();
        assert!(!told.recv().unwrap());
    }

    #[test]
    fn the_programs_limit_is_four_seconds() {
        assert_eq!(LIMIT, Duration::from_secs(4));
    }

    #[test]
    fn the_gate_opens_for_one_side_only() {
        let g = Gate::default();
        assert!(g.commit() && !g.close());
        let g = Gate::default();
        assert!(g.close() && !g.commit());
    }

    #[test]
    fn a_row_carries_names_only() {
        assert_eq!(token(Some(&s("toolu_01-A"))), s("toolu_01-A"));
        for bad in ["a b", "/etc/hosts", "a\n"] {
            assert_eq!(token(Some(&s(bad))), s(""));
        }
        assert_eq!(token(None), s(""));
    }
}
