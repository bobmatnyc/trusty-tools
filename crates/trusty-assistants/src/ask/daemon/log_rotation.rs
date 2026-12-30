//! `ta ask-daemon` bounds its own stderr log by rotating it (#12745).
//!
//! Why: the daemon's stderr is its instance log: the LaunchAgent's
//! `StandardErrorPath` (`~/Library/Logs/trusty-assistants/ask-daemon-<id>.log`)
//! or, when `ta ask` spawned it, `<data dir>/trusty-agents-<id>.log`. Nothing
//! rotated either. Under `KeepAlive {SuccessfulExit=false}` and a 30 s
//! `ThrottleInterval`, a start that fails runs up to 2,880 times a day and
//! appends to the log on each start. macOS newsyslog has no copytruncate, so
//! only the process holding the log can rotate it without losing writes.
//! What: [`arm`] runs one [`check`] at daemon start and then repeats it on a
//! thread every [`CHECK_INTERVAL`]. A check acts only when fd 2 is the regular
//! file at one of the two log paths. Past [`CAP_BYTES`] it renames `.1` to
//! `.2` and the live file to `.1`, opens a fresh live file and `dup2`s it onto
//! fd 2, so every later write follows. Two generations are kept. No code path
//! truncates or deletes a log; the only loss is the old `.2` a rename
//! replaces. A failed rename, open or `dup2` leaves fd 2 writing to a file, is
//! written once to stderr by [`FailureLog`], and is retried on the next check.
//! Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`,
//! `writes_past_the_cap_keep_every_file_bounded`,
//! `lines_written_across_a_rotation_all_land_in_a_file`,
//! `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
//! `a_failed_reopen_keeps_the_old_fd_and_retries_next_check`,
//! `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`).

// #12745: copied from trusty-browser stderr_rotation.rs (#13767), which copied
// trusty-search log_reopen.rs; hoist candidate for trusty-common.

use std::io::Write as _;
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::assistants::AssistantInstanceId;

/// Size past which the live log is rotated: 8 MiB, under the issue's 10 MB
/// trigger. With `.1` and `.2` an instance holds at most about 24 MiB.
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

/// What one [`check`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The fd is not the log file: a tty, pipe, socket or another file.
    NotOurs,
    /// The fd is the live log and it is at or under the cap.
    UnderCap,
    /// The generations shifted and the fd now writes to a fresh live file.
    Rotated,
    /// An earlier reopen failed after the shift, or another process rotated
    /// the shared log; the fd now writes to the fresh live file.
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

/// True when `path` names the file with identity `id`. Any `stat` error is false.
fn names(path: &Path, id: (u64, u64)) -> bool {
    std::fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == id)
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
fn shift(path: &Path) -> Result<(), RotationError> {
    let one = generation(path, 1);
    match std::fs::rename(&one, generation(path, 2)) {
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
    std::fs::rename(path, &one).map_err(|source| RotationError {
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
fn reopen(fd: RawFd, path: &Path) -> Result<(), RotationError> {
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
    // SAFETY: both descriptors are open for the duration of the call.
    if unsafe { libc::dup2(file.as_raw_fd(), fd) } == -1 {
        return Err(RotationError {
            step: "dup2",
            path: path.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

/// One rotation check of `fd` against the log at `path`.
///
/// Why: fd 2 is launchd's (or the spawner's) open log; only the daemon can
/// move it without losing a write.
/// What: [`Outcome::NotOurs`] unless `fd` is a regular file that `path` (or
/// `<path>.1`, after a failed reopen or another process's rotation) names.
/// Over `cap` bytes it shifts the generations and reopens `path` onto `fd`.
/// When `<path>.1` names `fd`, only the reopen is done. A failure returns
/// `Err` with `fd` still writing to a file; it never panics.
/// Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`,
/// `writes_past_the_cap_keep_every_file_bounded`,
/// `a_stderr_that_is_not_the_log_renames_nothing`,
/// `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_check`,
/// `a_failed_reopen_keeps_the_old_fd_and_retries_next_check`.
pub fn check(fd: RawFd, path: &Path, cap: u64) -> Result<Outcome, RotationError> {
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
        shift(path)?;
        reopen(fd, path)?;
        return Ok(Outcome::Rotated);
    }
    if names(&generation(path, 1), id) {
        reopen(fd, path)?;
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
/// success after a failure.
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
            Ok(_) => self
                .failing
                .take()
                .map(|_| "ask daemon: log rotation recovered (#12745)".to_owned()),
        }
    }
}

/// Check once and write any [`FailureLog`] line; true unless `fd` is not the log.
///
/// What: the line goes to stderr, the log itself; a failed write of it is
/// dropped, because stderr is the only place it could be reported.
fn check_and_log(fd: RawFd, path: &Path, cap: u64, log: &mut FailureLog) -> bool {
    let result = check(fd, path, cap);
    if let Some(line) = log.line(&result) {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
    !matches!(result, Ok(Outcome::NotOurs))
}

/// The watcher thread's body: sleep, check, forever.
fn watch(fd: RawFd, path: PathBuf, cap: u64, interval: Duration, mut log: FailureLog) {
    loop {
        std::thread::sleep(interval);
        check_and_log(fd, &path, cap, &mut log);
    }
}

/// Bound instance `id`'s log while `ta ask-daemon` runs.
///
/// Why: see the module doc; neither launchd nor the `ta ask` spawner rotates
/// the log, and a start that fails restarts every 30 s under launchd.
/// What: [`arm_with`] on fd 2 with [`CAP_BYTES`] and [`CHECK_INTERVAL`], for
/// the launchd log under `$HOME` and the spawned log under the data dir; a
/// path that cannot be resolved is skipped.
/// Test: `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`).
pub fn arm(id: &AssistantInstanceId) -> bool {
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
/// What: returns `false`, starting nothing, when no candidate names `fd` (a
/// tty, a pipe or a daemon run by hand). A first check that fails still starts
/// the watcher, which retries. A thread that cannot start is written to
/// stderr and the daemon runs on unbounded.
/// Test: `a_restart_loop_keeps_the_live_log_bounded_with_two_generations`,
/// `a_stderr_that_is_not_the_log_renames_nothing`.
pub fn arm_with(fd: RawFd, candidates: &[PathBuf], cap: u64, interval: Duration) -> bool {
    let mut log = FailureLog::default();
    let Some(path) = candidates
        .iter()
        .find(|path| check_and_log(fd, path, cap, &mut log))
        .cloned()
    else {
        return false;
    };
    let spawned = std::thread::Builder::new()
        .name("log-rotation".to_owned())
        .spawn(move || watch(fd, path, cap, interval, log));
    if let Err(e) = spawned {
        let _ = writeln!(
            std::io::stderr(),
            "ask daemon: log rotation not started: {e}; the log is unbounded (#12745)"
        );
        return false;
    }
    true
}

#[cfg(test)]
#[path = "log_rotation_tests.rs"]
mod tests;
