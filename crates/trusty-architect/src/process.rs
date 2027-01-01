//! Bounded subprocess runs: every child the crate spawns ends within a deadline.
//!
//! Why: the prototype runs tmux with `timeout=10` and the host probes with 5 s
//! and 10 s; A1's `Command::output()` had no bound, so one hung tmux server
//! froze the poller (#9171 A3a).
//! What: [`run_bounded`] spawns with stdin closed ([`run_bounded_input`]
//! writes the given bytes to stdin on a thread, then closes it), drains stdout and stderr on
//! two threads (a full pipe never blocks the child), polls `try_wait` every
//! 10 ms until the deadline, then kills and reaps the child.
//! Test: `system_tmux_times_out_and_reaps_the_child`,
//! `system_tmux_reads_a_megabyte_of_stdout`.

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How often a running child is polled for exit.
const POLL: Duration = Duration::from_millis(10);
/// The least time [`Kill::GroupAlways`] waits for the output readers after
/// the group kill on a normal exit; the run's worst case is `timeout` plus this.
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// Which processes a run kills, and when.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kill {
    /// The child alone, at the deadline.
    Child,
    /// The child's whole group, at the deadline.
    Group,
    /// The child's whole group, at the deadline and after a normal exit; the
    /// output readers then get until the deadline, and at least
    /// [`DRAIN_GRACE`], or the run is a timeout.
    GroupAlways,
}

/// A finished child's exit status and captured output.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Why a bounded run produced no [`Finished`].
#[derive(Debug)]
pub(crate) enum RunFailure {
    /// The child could not be started.
    Spawn(io::Error),
    /// The deadline passed; the child was killed and reaped.
    Timeout,
    /// Waiting on the child failed.
    Wait(io::Error),
}

/// Why a [`run_bounded_group_input`] run produced no [`Finished`].
#[derive(Debug)]
pub(crate) enum GroupFailure {
    /// The run failed as any bounded run can.
    Run(RunFailure),
    /// #13006: the child exited, but its output was not read to EOF by the
    /// deadline (at least [`DRAIN_GRACE`] after the group kill).
    Undrained,
}

impl From<RunFailure> for GroupFailure {
    fn from(f: RunFailure) -> Self {
        Self::Run(f)
    }
}

/// The [`RunFailure`] a run without [`Kill::GroupAlways`] reports; only that
/// kill mode produces [`GroupFailure::Undrained`], read as a timeout here.
fn plain(f: GroupFailure) -> RunFailure {
    match f {
        GroupFailure::Run(r) => r,
        GroupFailure::Undrained => RunFailure::Timeout,
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            // A read error ends the capture; the exit status still decides.
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

/// Sends SIGKILL to the process group the child leads.
fn kill_group(child: &Child) {
    // #12471: the child leads its own group (process_group(0) in
    // run_bounded_group), so a grandchild holding the pipes dies too.
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: killpg only sends a signal; ESRCH is harmless.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
}

/// Kills the child (and, unless `kill` is [`Kill::Child`], every process in
/// its group), then reaps it.
fn kill_and_reap(child: &mut Child, kill: Kill) {
    if kill != Kill::Child {
        kill_group(child);
    }
    // The child may have exited between the last poll and the kill.
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends a child that leads its own group: it gets `grace` to exit by itself, then
/// the whole group is killed.
///
/// Postcondition: the child has been waited on, and no member of its group is
/// left running.
/// Test: `a_question_without_an_answer_ends_at_the_limit_and_holds`.
// #14516: `codex app-server`.
pub(crate) fn end_group(child: &mut Child, grace: Duration) {
    let stop = Instant::now() + grace;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < stop {
        thread::sleep(POLL);
    }
    kill_and_reap(child, Kill::Group);
}

/// Runs `cmd` to completion or until `timeout` passes.
///
/// Postcondition: when this returns, the child has been waited on (no zombie),
/// whatever the result.
pub(crate) fn run_bounded(cmd: Command, timeout: Duration) -> Result<Finished, RunFailure> {
    run_inner(cmd, None, timeout, Kill::Child).map_err(plain)
}

/// [`run_bounded`] with the child in its own process group, the whole group
/// killed at the deadline (Python's `os.killpg(p.pid, SIGKILL)`; #12471).
/// Test: trusty-crate-contracts `tests/build_refresh_gh.rs` (system_gh_kills_the_group_at_the_bound).
pub(crate) fn run_bounded_group(
    mut cmd: Command,
    timeout: Duration,
) -> Result<Finished, RunFailure> {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    run_inner(cmd, None, timeout, Kill::Group).map_err(plain)
}

/// [`run_bounded`] with `input` written to the child's stdin (#9779: the
/// Slack push hands its token to curl this way, never in argv).
pub(crate) fn run_bounded_input(
    cmd: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<Finished, RunFailure> {
    run_inner(cmd, input, timeout, Kill::Child).map_err(plain)
}

/// [`run_bounded_group`] with `input` written to the child's stdin, and the
/// group also killed after a normal exit.
///
/// Postcondition: returns within `timeout` plus `DRAIN_GRACE` (plus poll
/// slack), and no member of the child's group is left running. Output not
/// read to EOF within that bound is [`GroupFailure::Undrained`].
/// Test: `send_proof_timeout_fails_closed_and_kills_the_child`,
/// `send_proof_descendant_holding_stdout_is_bounded_and_killed`,
/// `a_short_hold_of_the_ps_pipes_outside_the_group_is_not_a_crash`.
pub(crate) fn run_bounded_group_input(
    mut cmd: Command,
    input: Vec<u8>,
    timeout: Duration,
) -> Result<Finished, GroupFailure> {
    use std::os::unix::process::CommandExt;
    // #13006: the handoff verifier gets its claim on stdin and a group kill.
    cmd.process_group(0);
    run_inner(cmd, Some(input), timeout, Kill::GroupAlways)
}

/// [`run_bounded_group_input`] with stdin closed (null) instead of piped.
///
/// Why: a helper the command leaves behind must neither hold the caller's
/// lock past the bound nor go on after the result is reported.
/// Output not read to EOF within the bound is [`RunFailure::Timeout`].
/// Test: `a_helper_left_behind_does_not_hold_the_wake`.
// #14516: `codex queue`.
pub(crate) fn run_bounded_group_closed(
    mut cmd: Command,
    timeout: Duration,
) -> Result<Finished, RunFailure> {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    run_inner(cmd, None, timeout, Kill::GroupAlways).map_err(plain)
}

fn run_inner(
    mut cmd: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    kill: Kill,
) -> Result<Finished, GroupFailure> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(RunFailure::Spawn)?;
    if let (Some(bytes), Some(mut pipe)) = (input, child.stdin.take()) {
        // A child that exits early closes the pipe; the exit status decides.
        thread::spawn(move || {
            use std::io::Write;
            let _ = pipe.write_all(&bytes);
        });
    }
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(&mut child, kill);
                // The pipes close with the child; a grandchild holding them
                // open must not block the caller, so the readers are detached.
                return Err(RunFailure::Timeout.into());
            }
            Ok(None) => thread::sleep(POLL),
            Err(e) => {
                kill_and_reap(&mut child, kill);
                return Err(RunFailure::Wait(e).into());
            }
        }
    };
    if kill == Kill::GroupAlways {
        // #13006: a descendant left holding stdout or stderr would block the
        // joins below with no deadline; kill the group, then bound the drain.
        // The child is already reaped, but a live member keeps its pgid in use.
        kill_group(&child);
        // #14595: a process outside the group (a sibling thread's child before
        // its exec) may hold a pipe copy briefly; wait for it until the deadline.
        let stop = deadline.max(Instant::now() + DRAIN_GRACE);
        while !(out.is_finished() && err.is_finished()) {
            if Instant::now() >= stop {
                // The readers are detached, as on the deadline path.
                return Err(GroupFailure::Undrained);
            }
            thread::sleep(POLL);
        }
    }
    Ok(Finished {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}
