//! The bounded `codesign` run behind the `ta` caller proof's macOS
//! signature check (#13316 S0, Architect ruling 2026-12-11, option (a)).
//!
//! Why: the signed-release pin is a code requirement (signing identifier AND
//! Team ID). `/usr/bin/codesign -v -R=<requirement> <pid>` checks it against
//! the RUNNING process — codesign treats a numeric argument as a pid and
//! validates that process's code dynamically, through Security.framework —
//! with no new dependency. A hung or missing codesign must refuse, never
//! pass and never stall the daemon.
//! What: [`run_bounded`] starts the absolute program with an argv (no
//! shell), waits at most [`CODESIGN_TIMEOUT`], and on timeout kills and
//! reaps the child through its own handle. [`codesign_verdict`] maps every
//! outcome other than exit 0 to a refusal with its own reason.
//!
//! Pid race: codesign resolves the pid itself, after the proof read the
//! peer's start time. If the peer exited in between and the pid was reused,
//! codesign would judge another process. The proof therefore reads the
//! start time again AFTER codesign returns and refuses on any change
//! (`reused_pid`), and `recheck` does the same after the body read. Residual
//! window: the start time has one-second resolution, so a peer that exits
//! and whose pid is reused by a new process within the same second is not
//! told apart. The peer is mid-request on the socket, so it has to die
//! during the check for the pid to be reused at all.
//! Test: `a_codesign_timeout_refuses`, `a_codesign_spawn_error_refuses`,
//! `a_codesign_nonzero_exit_refuses`, `run_bounded_reaps_a_child_past_its_timeout`.

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::ta_caller_proof::UnprovenReason;

/// The codesign binary, by absolute path; never looked up on `PATH`.
pub const CODESIGN: &str = "/usr/bin/codesign";

/// How long one codesign check may run. A local dynamic check finishes in
/// well under a second; 5 s leaves room for a loaded host and still answers
/// inside a client's request deadline.
pub const CODESIGN_TIMEOUT: Duration = Duration::from_secs(5);

/// How often [`run_bounded`] polls the child.
const POLL: Duration = Duration::from_millis(10);

/// What one bounded run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodesignRun {
    /// The child exited; `None` code means a signal ended it. Carries stderr.
    Exited(Option<i32>, String),
    /// The child ran past the timeout and was killed and reaped.
    TimedOut(Duration),
    /// The child could not be started, or waiting on it failed.
    SpawnFailed(String),
}

/// Run `program` with `args`, no shell, for at most `timeout`.
///
/// What: an empty environment, cwd `/`, stdin and stdout null, stderr piped
/// and read after exit. Polls `try_wait` every 10 ms. Past `timeout`, or on
/// a wait error, the child is killed and reaped (`kill` then `wait` on the
/// handle) before returning.
/// Test: `run_bounded_reaps_a_child_past_its_timeout`,
/// `run_bounded_gives_the_child_an_empty_environment`.
pub fn run_bounded(program: &Path, args: &[String], timeout: Duration) -> CodesignRun {
    let spawned = Command::new(program)
        .args(args)
        // #13316: no inherited env (PATH, DYLD_*, CODESIGN_ALLOCATE) reaches it.
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return CodesignRun::SpawnFailed(format!("{}: {e}", program.display())),
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    // Diagnostic text only; an unreadable pipe leaves it empty.
                    let _ = pipe.read_to_string(&mut stderr);
                }
                return CodesignRun::Exited(status.code(), stderr.trim().to_string());
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            Ok(None) => {
                // #13316: reap our own child; the result is a refusal either way.
                let _ = child.kill();
                let _ = child.wait();
                return CodesignRun::TimedOut(timeout);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return CodesignRun::SpawnFailed(format!("waiting on {}: {e}", program.display()));
            }
        }
    }
}

/// `Ok` only for exit 0; every other outcome is a refusal with its reason.
///
/// What: exit 1 or 3 (validation or requirement failed) is
/// `SignatureMismatch`; any other code or a signal is `CodesignFailed`; a
/// timeout is `CodesignTimeout`; a spawn or wait error is
/// `CodesignUnavailable`. Output text is never parsed for the verdict.
/// Test: `a_codesign_timeout_refuses`, `a_codesign_spawn_error_refuses`,
/// `a_codesign_nonzero_exit_refuses`,
/// `a_signature_mismatch_is_refused_caller_unproven`.
pub fn codesign_verdict(run: CodesignRun) -> Result<(), (UnprovenReason, String)> {
    match run {
        CodesignRun::Exited(Some(0), _) => Ok(()),
        CodesignRun::Exited(Some(code @ (1 | 3)), stderr) => Err((
            UnprovenReason::SignatureMismatch,
            format!("codesign exit {code}: {stderr}"),
        )),
        CodesignRun::Exited(code, stderr) => Err((
            UnprovenReason::CodesignFailed,
            format!("codesign exit {code:?}: {stderr}"),
        )),
        CodesignRun::TimedOut(after) => Err((
            UnprovenReason::CodesignTimeout,
            format!("codesign ran past {after:?} and was stopped"),
        )),
        CodesignRun::SpawnFailed(why) => Err((UnprovenReason::CodesignUnavailable, why)),
    }
}
