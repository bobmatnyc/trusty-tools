//! `serve` bounds its own launchd stderr log by rotating it (#13767).
//!
//! Why: launchd opens the plist's `StandardErrorPath`
//! (`<state>/service.stderr.log`) once and hands it to `serve` as fd 2. Nothing
//! rotated it, so a retry loop grew it to 133 MB (#13605, #13767).
//! What: [`arm`] runs one [`check`] at `serve` start and then repeats it on a
//! thread every [`CHECK_INTERVAL`]. A check acts only when fd 2 is the regular
//! file at `<state>/service.stderr.log`. Past [`CAP_BYTES`] it renames `.1` to
//! `.2` and the live file to `.1`, opens a fresh live file and `dup2`s it onto
//! fd 2, so every `eprintln!` follows. Two generations are kept. No code path
//! truncates or deletes a log; the only loss is the old `.2` a rename replaces.
//! A failed rename, open or `dup2` leaves fd 2 writing to a file, is written
//! once to stderr by [`FailureLog`], and is retried on the next tick.
//! Test: `writes_past_the_cap_keep_the_live_log_bounded_with_two_generations`,
//! `a_stderr_that_is_not_the_state_log_renames_nothing`,
//! `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_tick`.

// #13767: copied from trusty-search log_reopen.rs; hoist candidate

use std::io::Write as _;
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Size past which the live stderr log is rotated: 16 MiB.
pub const CAP_BYTES: u64 = 16 * 1024 * 1024;

/// How often the watcher checks the live log's size.
///
/// Why: the live file can pass [`CAP_BYTES`] by at most what `serve` writes
/// in one interval; a check costs two `stat` calls.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// The log's file name in the state directory, as the plist names it.
pub const LOG_NAME: &str = "service.stderr.log";

const STDERR_FD: RawFd = 2;

/// What one [`check`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The fd is not the log file: a tty, pipe, socket or another file.
    NotOurs,
    /// The fd is the live log and it is at or under the cap.
    UnderCap,
    /// The generations shifted and the fd now writes to a fresh live file.
    Rotated,
    /// An earlier reopen failed after the shift; the fd now writes to the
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
fn generation(path: &Path, n: u8) -> PathBuf {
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
/// Why: fd 2 is launchd's open `StandardErrorPath`; only `serve` can move it.
/// What: [`Outcome::NotOurs`] unless `fd` is a regular file that `path` (or
/// `<path>.1`, after a failed reopen) names. Over `cap` bytes it shifts the
/// generations and reopens `path` onto `fd`. When `<path>.1` names `fd`, an
/// earlier reopen failed and only the reopen is retried. A failure returns
/// `Err` with `fd` still writing to a file; it never panics.
/// Test: `writes_past_the_cap_keep_the_live_log_bounded_with_two_generations`,
/// `the_first_rotation_moves_an_oversized_log_to_dot_1_intact`,
/// `a_stderr_that_is_not_the_state_log_renames_nothing`,
/// `a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_tick`,
/// `a_failed_reopen_keeps_the_old_fd_and_retries_next_tick`.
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

/// Writes a failing rotation once, not once per tick.
///
/// Why: the failure must be visible, but a line per tick would itself grow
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
                    "trusty-browser: stderr log rotation failed: {msg}; retrying every check (#13767)"
                );
                self.failing = Some(msg);
                Some(line)
            }
            Ok(_) => self
                .failing
                .take()
                .map(|_| "trusty-browser: stderr log rotation recovered (#13767)".to_owned()),
        }
    }
}

/// Check once and write any [`FailureLog`] line; a write error is ignored.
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

/// Bound `<state>/service.stderr.log` while `serve` runs.
///
/// Why: see the module doc; launchd never rotates `StandardErrorPath`.
/// What: [`arm_with`] on fd 2 with [`CAP_BYTES`] and [`CHECK_INTERVAL`].
/// Test: `a_stderr_that_is_not_the_state_log_renames_nothing`.
pub fn arm(state: &Path) {
    arm_with(STDERR_FD, state.join(LOG_NAME), CAP_BYTES, CHECK_INTERVAL);
}

/// Run one check now, then start the watcher thread when `fd` is the log.
///
/// What: returns `false`, starting nothing, when the first check finds `fd`
/// is not the log (a tty, pipe or foreground `serve`). A first check that
/// fails still starts the watcher, which retries. A thread that cannot start
/// is written to stderr and `serve` runs on unbounded.
/// Test: `a_stderr_that_is_not_the_state_log_renames_nothing`.
pub fn arm_with(fd: RawFd, path: PathBuf, cap: u64, interval: Duration) -> bool {
    let mut log = FailureLog::default();
    if !check_and_log(fd, &path, cap, &mut log) {
        return false;
    }
    let spawned = std::thread::Builder::new()
        .name("stderr-rotation".to_owned())
        .spawn(move || watch(fd, path, cap, interval, log));
    if let Err(e) = spawned {
        let _ = writeln!(
            std::io::stderr(),
            "trusty-browser: stderr log rotation not started: {e}; the log is unbounded (#13767)"
        );
        return false;
    }
    true
}

#[cfg(test)]
#[path = "stderr_rotation_tests.rs"]
mod tests;
