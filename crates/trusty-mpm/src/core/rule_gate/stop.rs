//! End a check on SIGINT, SIGTERM or SIGHUP without leaving code behind.
//!
//! Why: a child has its own process group, so a signal that ends tm would
//! leave it running without a time limit, with its folder and a way to write
//! a record.
//! What: the signal handler only notes the signal. The runner sees the note
//! before and after each start of a child and at every poll, kills the group
//! and returns an error, so folders and the record go the normal way. A second
//! thread ends tm when a step does not return. Only the command calls
//! [`stop_on_signals`]; [`super::check`] changes no signal of its caller.
//! Test: `a_stopped_check_leaves_nothing_behind`,
//! `a_stopped_check_ends_its_git`, `a_stop_during_the_answer_is_not_a_pass`.

use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

use super::error::{EXIT_TOOL_ERROR, GateError, tool};
use super::record;

/// How long a stopped check may take to clean up before tm ends anyway.
const CLEAN_UP: Duration = Duration::from_secs(30);

const RUNNING: i32 = 0;
const FINISHED: i32 = -1;
/// [`RUNNING`], [`FINISHED`], or the number of the signal that came first.
static STATE: AtomicI32 = AtomicI32::new(RUNNING);

extern "C" fn note(signal: libc::c_int) {
    let _ = STATE.compare_exchange(RUNNING, signal, Ordering::SeqCst, Ordering::SeqCst);
}

/// Whether a signal asked for the end of the check.
pub(super) fn requested() -> bool {
    STATE.load(Ordering::SeqCst) > RUNNING
}

/// An error once a signal came.
pub(super) fn proceed() -> Result<(), GateError> {
    match STATE.load(Ordering::SeqCst) {
        signal if signal > RUNNING => {
            Err(tool(format!("the check was stopped by signal {signal}")))
        }
        _ => Ok(()),
    }
}

/// From now on a signal stops the check of `policy` instead of tm at once.
///
/// What: a signal the caller had set to be ignored (`nohup`) stays ignored.
///
/// # Errors
///
/// [`GateError::Tool`] when the thread or a handler cannot be installed.
pub fn stop_on_signals(policy: &Path) -> Result<(), GateError> {
    let failed = |e: std::io::Error| tool(format!("cannot watch for signals: {e}"));
    let policy = policy.to_owned();
    std::thread::Builder::new()
        .spawn(move || end_when_stuck(&policy))
        .map_err(failed)?;
    let action = SigAction::new(
        SigHandler::Handler(note),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        // SAFETY: `note` only does one lock-free atomic operation, which is
        // async-signal-safe; the second call restores what the first returned.
        unsafe {
            let old = sigaction(signal, &action).map_err(|e| failed(e.into()))?;
            if matches!(old.handler(), SigHandler::SigIgn) {
                sigaction(signal, &old).map_err(|e| failed(e.into()))?;
            }
        }
    }
    Ok(())
}

/// Make the pass final, or take it back when a signal came first.
///
/// What: one atomic step decides, so no signal falls between the last look at
/// the note and the end of the check.
///
/// # Errors
///
/// [`GateError::Tool`] when a signal came; the record is then removed.
pub fn finish(policy: &Path) -> Result<(), GateError> {
    let _ = STATE.compare_exchange(RUNNING, FINISHED, Ordering::SeqCst, Ordering::SeqCst);
    proceed().or_else(|stopped| record::remove(policy).and(Err(stopped)))
}

/// Why: a step that waits for the system, such as a read from a named pipe,
/// sees no note, and tm must still end. No child runs in such a step.
fn end_when_stuck(policy: &Path) {
    while !requested() {
        if STATE.load(Ordering::SeqCst) == FINISHED {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(CLEAN_UP);
    let _ = record::remove(policy);
    // No message: the stuck step may hold stderr.
    std::process::exit(EXIT_TOOL_ERROR);
}
