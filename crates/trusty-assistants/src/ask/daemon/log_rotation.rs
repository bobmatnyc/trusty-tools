//! `ta ask-daemon` bounds its own stderr log by rotating it (#12745).
//!
//! Why: the daemon's stderr is its instance log: the LaunchAgent's
//! `StandardErrorPath` (`~/Library/Logs/trusty-assistants/ask-daemon-<id>.log`)
//! or, when `ta ask` spawned it, `<data dir>/trusty-agents-<id>.log`. Nothing
//! rotated either. Under `KeepAlive {SuccessfulExit=false}` and a 30 s
//! `ThrottleInterval`, a start that fails runs up to 2,880 times a day and
//! appends to the log on each start. macOS newsyslog has no copytruncate, so
//! only the process holding the log can rotate it without losing writes.
//! What: [`arm`] runs one [`check_with`] at daemon start and then repeats it on a
//! thread every [`CHECK_INTERVAL`] until its [`Watcher`] drops. The start
//! check acts only when fd 2 is the regular file at one of the two log paths.
//! Past [`CAP_BYTES`] it renames `.1` to `.2` and the live file to `.1`, opens
//! a fresh live file and `dup2`s it onto fd 2, so every later write follows.
//! Two generations are kept. No code path truncates or deletes a log; the only
//! loss is the old `.2` a rename replaces. A failed rename, open or `dup2`
//! leaves fd 2 writing to a file, is written once to stderr by [`FailureLog`],
//! and is retried on the next check. Once armed, an fd that no longer names
//! the live log or `.1` (moved to `.2`, or unlinked) is reopened onto the live
//! path. A symlink at a log path is not rotated.
//! Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`,
//! `writes_past_the_cap_keep_every_file_bounded`,
//! `lines_written_across_a_rotation_all_land_in_a_file`,
//! `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
//! `a_failed_live_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
//! `a_failed_dup2_keeps_the_fd_on_dot_1_and_retries_next_check`,
//! `a_failed_reopen_keeps_the_old_fd_and_retries_next_check`,
//! `an_armed_fd_left_on_dot_2_or_unlinked_is_reopened_onto_the_live_log`,
//! `the_ticker_rotates_a_running_log_and_stops_with_its_watcher`,
//! `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`).

// #12745: copied from trusty-browser stderr_rotation.rs (#13767), which copied
// trusty-search log_reopen.rs; hoist candidate for trusty-common.

use std::io::Write as _;
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::assistants::AssistantInstanceId;

/// Size past which the live log is rotated: 8 MiB, under the issue's 10 MB
/// trigger. Each file can reach the cap plus one check interval (or one
/// start) of writes, so an instance holds about 24 MiB for a slow writer.
pub const CAP_BYTES: u64 = 8 * 1024 * 1024;

/// How often a running daemon checks the live log's size.
///
/// Why: the live file can pass [`CAP_BYTES`] by at most what the daemon
/// writes in one interval, or what one start writes; a check costs two `stat`
/// calls.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10);

const STDERR_FD: RawFd = 2;

/// `<home>/Library/Logs/trusty-assistants/ask-daemon-<id>.log`, the
/// LaunchAgent's `StandardErrorPath`.
/// Test: `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`).
pub fn launchd_log_in(home: &Path, id: &AssistantInstanceId) -> PathBuf {
    home.join("Library/Logs/trusty-assistants")
        .join(format!("ask-daemon-{id}.log"))
}

/// What one [`check_with`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The fd is not the log file: a tty, pipe, socket or another file.
    NotOurs,
    /// The fd is the live log and it is at or under the cap.
    UnderCap,
    /// The generations shifted and the fd now writes to a fresh live file.
    Rotated,
    /// An earlier reopen failed after the shift, another process rotated the
    /// shared log, or an armed fd lost its name; the fd now writes to the
    /// fresh live file.
    Reopened,
}

/// One failed rotation step: `rename`, `open` or `dup2`.
#[derive(Debug, thiserror::Error)]
#[error("{step} {}: {source}", .path.display())]
pub struct RotationError {
    /// The step that failed.
    pub step: &'static str,
    /// The path the step acted on.
    pub path: PathBuf,
    /// The OS error.
    pub source: std::io::Error,
}

/// The two OS calls a rotation can fail in after its checks: the seam the
/// error-arm tests inject a failure through.
///
/// Why: #12745 — the live-file rename and the `dup2` cannot be made to fail
/// from a test's file layout alone.
/// What: [`Ops::REAL`] is `std::fs::rename` and `libc::dup2`.
/// Test: `a_failed_live_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
/// `a_failed_dup2_keeps_the_fd_on_dot_1_and_retries_next_check`.
#[derive(Debug, Clone, Copy)]
pub struct Ops {
    /// Rename `from` to `to`.
    pub rename: fn(&Path, &Path) -> std::io::Result<()>,
    /// Make `to` refer to the file `from` refers to.
    pub dup2: fn(RawFd, RawFd) -> std::io::Result<()>,
}

impl Ops {
    /// The real calls.
    pub const REAL: Self = Self {
        rename: real_rename,
        dup2: real_dup2,
    };
}

fn real_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

fn real_dup2(from: RawFd, to: RawFd) -> std::io::Result<()> {
    // SAFETY: `dup2` reads no memory; an invalid descriptor is an error return.
    if unsafe { libc::dup2(from, to) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `fstat(fd)`, or `None` when the call fails.
fn fstat(fd: RawFd) -> Option<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` writes a whole `stat` into `st` on success and reads
    // nothing through the pointer.
    let rc = unsafe { libc::fstat(fd, st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `rc == 0` means `fstat` initialised `st`.
    Some(unsafe { st.assume_init() })
}

/// `(st_dev, st_ino)` widened the way `MetadataExt` widens its side.
#[allow(clippy::unnecessary_cast)]
fn identity(st: &libc::stat) -> (u64, u64) {
    (st.st_dev as u64, st.st_ino as u64)
}

/// True when `path` itself (not a symlink's target) names the file with
/// identity `id`. Any `lstat` error is false.
fn names(path: &Path, id: (u64, u64)) -> bool {
    // #12745: lstat, so a symlinked log is never renamed away from its target.
    std::fs::symlink_metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == id)
}

/// `<path>.<n>`.
pub(crate) fn generation(path: &Path, n: u8) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(format!(".{n}"));
    PathBuf::from(p)
}

/// Rename `.1` to `.2` (when `.1` exists), then the live file to `.1`.
///
/// What: a failed first rename leaves every file in place; a failed second
/// rename leaves the live file in place with `.1` already moved to `.2`.
fn shift(ops: &Ops, path: &Path) -> Result<(), RotationError> {
    let one = generation(path, 1);
    match (ops.rename)(&one, &generation(path, 2)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(RotationError {
                step: "rename",
                path: one,
                source,
            });
        }
    }
    (ops.rename)(path, &one).map_err(|source| RotationError {
        step: "rename",
        path: path.to_path_buf(),
        source,
    })
}

/// Open `path` for append (owner-only when created) and make `fd` refer to it.
///
/// What: the open happens first, so an open failure leaves `fd` untouched.
/// `dup2` replaces `fd` atomically; `fd` is never closed. The temporary
/// descriptor closes on return.
fn reopen(ops: &Ops, fd: RawFd, path: &Path) -> Result<(), RotationError> {
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(|source| RotationError {
            step: "open",
            path: path.to_path_buf(),
            source,
        })?;
    (ops.dup2)(file.as_raw_fd(), fd).map_err(|source| RotationError {
        step: "dup2",
        path: path.to_path_buf(),
        source,
    })
}

/// One start check of `fd` against the log at `path`, with the real calls.
/// Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`.
#[cfg(test)]
pub fn check(fd: RawFd, path: &Path, cap: u64) -> Result<Outcome, RotationError> {
    check_with(&Ops::REAL, fd, path, cap, false)
}

/// One rotation check of `fd` against the log at `path`.
///
/// Why: fd 2 is launchd's (or the spawner's) open log; only the daemon can
/// move it without losing a write.
/// What: [`Outcome::NotOurs`] unless `fd` is a regular file. When `path`
/// names `fd` and it is over `cap` bytes, it shifts the generations and
/// reopens `path` onto `fd`. When `<path>.1` names `fd` (a failed reopen, or
/// another process rotated), only the reopen is done. `armed` means an
/// earlier check verified `fd` as this log, so a regular `fd` that `path` and
/// `.1` no longer name (moved to `.2`, or unlinked) is reopened too (#12745).
/// A failure returns `Err` with `fd` still writing to a file; it never panics.
/// Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`,
/// `writes_past_the_cap_keep_every_file_bounded`,
/// `a_stderr_that_is_not_the_log_renames_nothing`,
/// `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
/// `a_failed_live_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
/// `a_failed_dup2_keeps_the_fd_on_dot_1_and_retries_next_check`,
/// `a_failed_reopen_keeps_the_old_fd_and_retries_next_check`,
/// `an_armed_fd_left_on_dot_2_or_unlinked_is_reopened_onto_the_live_log`.
pub fn check_with(
    ops: &Ops,
    fd: RawFd,
    path: &Path,
    cap: u64,
    armed: bool,
) -> Result<Outcome, RotationError> {
    let Some(st) = fstat(fd) else {
        return Ok(Outcome::NotOurs);
    };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Ok(Outcome::NotOurs);
    }
    let id = identity(&st);
    if names(path, id) {
        let size = u64::try_from(st.st_size).unwrap_or(0);
        if size <= cap {
            return Ok(Outcome::UnderCap);
        }
        shift(ops, path)?;
        reopen(ops, fd, path)?;
        return Ok(Outcome::Rotated);
    }
    if armed || names(&generation(path, 1), id) {
        reopen(ops, fd, path)?;
        return Ok(Outcome::Reopened);
    }
    Ok(Outcome::NotOurs)
}

/// Writes a failing rotation once, not once per check.
///
/// Why: the failure must be visible, but a line per check would itself grow
/// the log the rotation cannot bound while it fails.
/// What: [`FailureLog::line`] returns a line for the first error and for each
/// change of error, none for a repeat, and one recovery line for the first
/// check after a failure that acted on the log; [`Outcome::NotOurs`] is not a
/// recovery.
/// Test: `a_repeated_failure_is_logged_once_and_recovery_is_logged`.
#[derive(Debug, Default)]
pub struct FailureLog {
    failing: Option<String>,
}

impl FailureLog {
    /// The line to write for this check's result, or `None`.
    pub fn line(&mut self, result: &Result<Outcome, RotationError>) -> Option<String> {
        match result {
            Err(e) => {
                let msg = e.to_string();
                if self.failing.as_deref() == Some(msg.as_str()) {
                    return None;
                }
                let line = format!(
                    "ask daemon: log rotation failed: {msg}; retrying every check (#12745)"
                );
                self.failing = Some(msg);
                Some(line)
            }
            // #12745: a check that did not act on the log proves no recovery.
            Ok(Outcome::NotOurs) => None,
            Ok(_) => self
                .failing
                .take()
                .map(|_| "ask daemon: log rotation recovered (#12745)".to_owned()),
        }
    }
}

/// One check and its [`FailureLog`] line; true unless `fd` is not the log.
///
/// What: the line goes to stderr, the log itself; a failed write of it is
/// dropped, because stderr is the only place it could be reported.
fn check_and_log(
    ops: &Ops,
    fd: RawFd,
    path: &Path,
    cap: u64,
    armed: bool,
    log: &mut FailureLog,
) -> bool {
    let result = check_with(ops, fd, path, cap, armed);
    if let Some(line) = log.line(&result) {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
    !matches!(result, Ok(Outcome::NotOurs))
}

/// The running ticker; dropping it stops the thread and waits for it.
///
/// Why: #12745 — the ticker must end with the daemon, not outlive it.
/// What: `Drop` sets the stop flag, unparks the thread and joins it; a
/// panicked ticker is written to stderr.
/// Test: `the_ticker_rotates_a_running_log_and_stops_with_its_watcher`.
#[derive(Debug)]
pub struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            if thread.join().is_err() {
                let _ = writeln!(
                    std::io::stderr(),
                    "ask daemon: log rotation panicked (#12745)"
                );
            }
        }
    }
}

/// The ticker's body: wait one interval (or an unpark), stop or check.
fn watch(
    fd: RawFd,
    path: PathBuf,
    cap: u64,
    interval: Duration,
    stop: Arc<AtomicBool>,
    mut log: FailureLog,
) {
    loop {
        std::thread::park_timeout(interval);
        if stop.load(Ordering::SeqCst) {
            return;
        }
        check_and_log(&Ops::REAL, fd, &path, cap, true, &mut log);
    }
}

/// Bound instance `id`'s log while `ta ask-daemon` runs.
///
/// Why: see the module doc; neither launchd nor the `ta ask` spawner rotates
/// the log, and a start that fails restarts every 30 s under launchd.
/// What: [`arm_with`] on fd 2 with [`CAP_BYTES`] and [`CHECK_INTERVAL`], for
/// the launchd log under `$HOME` and the spawned log under the data dir; a
/// path that cannot be resolved is skipped. Keep the [`Watcher`] for the
/// daemon's lifetime.
/// Test: `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`).
pub fn arm(id: &AssistantInstanceId) -> Option<Watcher> {
    let mut candidates = Vec::with_capacity(2);
    if let Some(home) = dirs::home_dir() {
        candidates.push(launchd_log_in(&home, id));
    }
    if let Ok(data) = super::data_dir() {
        candidates.push(super::instance_log_in(&data, id));
    }
    arm_with(STDERR_FD, &candidates, CAP_BYTES, CHECK_INTERVAL)
}

/// Run one check now per candidate path, then watch the first that is `fd`.
///
/// What: `None`, starting nothing, when no candidate names `fd` (a tty, a
/// pipe or a daemon run by hand). A first check that fails still starts the
/// ticker, which retries. A thread that cannot start is written to stderr and
/// the daemon runs on unbounded.
/// Test: `a_stderr_that_is_not_the_log_renames_nothing`,
/// `arm_rotates_and_watches_the_candidate_that_names_the_fd`,
/// `the_ticker_rotates_a_running_log_and_stops_with_its_watcher`.
pub fn arm_with(
    fd: RawFd,
    candidates: &[PathBuf],
    cap: u64,
    interval: Duration,
) -> Option<Watcher> {
    let mut log = FailureLog::default();
    let path = candidates
        .iter()
        .find(|path| check_and_log(&Ops::REAL, fd, path, cap, false, &mut log))
        .cloned()?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let spawned = std::thread::Builder::new()
        .name("log-rotation".to_owned())
        .spawn(move || watch(fd, path, cap, interval, flag, log));
    match spawned {
        Ok(thread) => Some(Watcher {
            stop,
            thread: Some(thread),
        }),
        Err(e) => {
            let _ = writeln!(
                std::io::stderr(),
                "ask daemon: log rotation not started: {e}; the log is unbounded (#12745)"
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "log_rotation_tests.rs"]
mod tests;
