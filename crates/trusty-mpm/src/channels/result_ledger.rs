//! The `ta` result idempotency ledger, `channels/results.jsonl` (#13316).
//!
//! Why: a retry of the same result must post once, across a daemon restart,
//! and a send whose outcome is unknown must never be reposted blind. This is
//! a Fail-Open Check site: no failure here may read as "not yet posted".
//! What: an append-only JSONL log beside the question table, one row per
//! state change of a `(caller, key)`. [`settle`] folds a key's rows into one
//! [`KeyState`]: any `posted` row is final, and a `rejected` row reopens the
//! key only as the outcome of the `pending` row just before it.
//! [`ResultLedger::session`] takes an exclusive `flock` on
//! `results.jsonl.lock`, waiting at most [`LOCK_WAIT`], checks that the
//! locked descriptor is still the file at that path, refuses a log over
//! [`MAX_LEDGER_BYTES`], and holds the lock for the whole
//! read-decide-post-record sequence, so two retries of one key cannot both
//! post. Every append first re-checks that the lock and the log are still the
//! files at their paths. A complete line that does not decode fails the
//! session (fail closed); an unterminated final line is a torn write and is
//! cut, which is safe because a `pending` row is synced before any post. Rows
//! are never pruned.
//!
//! Guarantee (#13316, ruling D80 (a)): a same-user write to the ledger or its
//! lock may cause at most a duplicate of the caller's own same-key,
//! same-content result to the same destination; never a redirect, never new
//! content. The destination comes from the policy, never from a row, and a
//! row only matters when its content hash equals the proven request's.
//! Residual: truncating or unlinking `results.jsonl` (or planting a
//! `rejected` row right after a `pending` one) lets one retry post the same
//! content again. Sealing the ledger under the pm-guard is a follow-up.
//! Test: `result_ledger_tests.rs`; the planted-row cases in
//! `result_send_tests.rs`.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The record format version every row carries.
pub const LEDGER_VERSION: u32 = 1;

/// The longest a session waits for the lock: longer than one post
/// (`POST_TIMEOUT`, 10 s) plus its fsyncs.
pub const LOCK_WAIT: Duration = Duration::from_secs(15);

/// The largest log a session reads; a larger one is refused, never loaded.
pub const MAX_LEDGER_BYTES: u64 = 64 * 1024 * 1024;

/// The pause between two lock attempts.
const LOCK_RETRY: Duration = Duration::from_millis(50);

/// The ledger under `home`:
/// `~/.trusty-tools/trusty-mpm/channels/results.jsonl`, beside `questions.jsonl`.
pub fn results_path(home: &Path) -> PathBuf {
    crate::channels::question_table::questions_path(home).with_file_name("results.jsonl")
}

/// Where a result's send stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowState {
    /// Written and synced before the post; the post may or may not have left.
    Pending,
    /// Slack accepted the post and named its DM and `ts`.
    Posted,
    /// Slack or the connection proved nothing was posted.
    Rejected,
    /// The post may have landed; only a history read can tell (S2).
    Unknown,
}

/// One ledger row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerRow {
    /// [`LEDGER_VERSION`].
    pub v: u32,
    /// The proven caller's role (`ta`).
    pub caller: String,
    /// The caller's idempotency key.
    pub key: String,
    /// Lowercase hex sha256 of `label`, a newline, then `body`.
    pub hash: String,
    /// The text marker, `[R-<12 hex>]`, a history read searches for.
    pub marker: String,
    /// The state this row records.
    pub state: RowState,
    /// The route that allowed the send, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// The DM channel, for a `posted` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The message `ts`, for a `posted` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    /// A content-free code for a `rejected` or `unknown` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// When the row was written, RFC 3339 UTC.
    pub at: String,
}

/// What a key's rows say about sending it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyState {
    /// No row: the key was never tried.
    Fresh,
    /// Every attempt ended in a proven non-send; a send may proceed.
    Reopened,
    /// A `posted` row exists; it is final.
    Posted(Box<LedgerRow>),
    /// An attempt may have landed; never reposted blind (S2 resolves it).
    Unresolved,
}

/// Fold one key's rows, in log order, into its [`KeyState`].
///
/// Why: "the last row wins" let one appended `rejected` row reopen a posted
/// or possibly-landed key (#13316 critic, D7z). The daemon writes exactly
/// `pending` then one outcome row, so only that shape is honoured.
/// What: the first `posted` row is final, whatever follows. An `unknown` row
/// makes the key unresolved for good. A `pending` row with no outcome row
/// after it (the next row for the key) is unresolved. A `rejected` row counts
/// only as the outcome of the `pending` row directly before it; any other
/// `rejected` row is ignored, so it can neither reopen nor close the key.
/// Test: `settle_honours_only_the_daemons_row_shape`,
/// `a_planted_row_can_only_suppress_a_post`.
pub fn settle(rows: &[LedgerRow]) -> KeyState {
    let mut open = false;
    let mut unknown = false;
    let mut reopened = false;
    for row in rows {
        match row.state {
            RowState::Posted => return KeyState::Posted(Box::new(row.clone())),
            RowState::Unknown => unknown = true,
            RowState::Pending => {
                // A second `pending` with the first unanswered: the first
                // attempt's outcome is unknown.
                unknown |= open;
                open = true;
            }
            RowState::Rejected if open => {
                open = false;
                reopened = true;
            }
            RowState::Rejected => {}
        }
    }
    if unknown || open {
        KeyState::Unresolved
    } else if reopened {
        KeyState::Reopened
    } else {
        KeyState::Fresh
    }
}

/// A ledger operation that could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    /// A filesystem step failed.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path the step acted on.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },
    /// A complete line does not decode as a row.
    #[error("{} line {line}: not a ledger row", path.display())]
    Corrupt {
        /// The log.
        path: PathBuf,
        /// The 1-based line.
        line: usize,
    },
    /// The lock was not taken within the wait.
    #[error("{}: lock not taken within {wait:?}", path.display())]
    LockTimeout {
        /// The lock file.
        path: PathBuf,
        /// The wait that ran out.
        wait: Duration,
    },
    /// The log is larger than [`MAX_LEDGER_BYTES`].
    #[error("{}: {len} bytes, over the {max}-byte ledger cap", path.display())]
    TooLarge {
        /// The log.
        path: PathBuf,
        /// Its size.
        len: u64,
        /// The cap.
        max: u64,
    },
}

/// The ledger, as `result_send` uses it: one locked session per send.
pub trait LedgerSession {
    /// Every row for `(caller, key)`, in log order.
    fn history(&self, caller: &str, key: &str) -> Vec<LedgerRow>;
    /// Append `row` durably (written and synced) before returning `Ok`.
    fn append(&mut self, row: &LedgerRow) -> Result<(), String>;
}

/// The file-backed ledger at one path.
#[derive(Debug, Clone)]
pub struct ResultLedger {
    path: PathBuf,
    lock_wait: Duration,
}

impl ResultLedger {
    /// The ledger at `path`, waiting [`LOCK_WAIT`] for its lock; nothing is
    /// opened until [`Self::session`].
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock_wait: LOCK_WAIT,
        }
    }

    /// The same ledger with another lock wait (a test's seam).
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    /// Lock the ledger and replay it.
    ///
    /// What: creates the directory 0700 and the log and lock 0600 (no
    /// symlink followed, no FIFO waited on, a regular file required), takes
    /// the exclusive `flock` with `try_lock` until the lock wait runs out
    /// (`LockTimeout`), and retries when the locked descriptor is no longer
    /// the file at the lock path (#13316: a swapped lock). Then a log over
    /// [`MAX_LEDGER_BYTES`] is `TooLarge`; otherwise every row is read. A
    /// complete line that does not decode is `Corrupt`; an unterminated tail
    /// is cut. The lock is held until the session drops. Blocking.
    /// Test: `a_session_replays_every_row_per_key`,
    /// `a_corrupt_middle_line_fails_closed`, `a_torn_tail_is_cut`,
    /// `the_log_is_0600`, `a_second_session_waits_for_the_first`,
    /// `a_held_lock_times_out_instead_of_hanging`,
    /// `an_oversized_log_is_refused_unread`,
    /// `a_symlink_or_fifo_at_either_path_is_refused`.
    pub fn session(&self) -> Result<FileSession, LedgerError> {
        let path = &self.path;
        crate::core::home_write_fence::check(path);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(io_err(dir))?;
        }
        let lock_path = path.with_extension("jsonl.lock");
        let lock = self.take_lock(&lock_path)?;
        let mut file = open_private(path, true)?;
        let len = file.metadata().map_err(io_err(path))?.len();
        // #13316: a huge log is refused, never read into the daemon.
        if len > MAX_LEDGER_BYTES {
            return Err(LedgerError::TooLarge {
                path: path.clone(),
                len,
                max: MAX_LEDGER_BYTES,
            });
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_LEDGER_BYTES)
            .read_to_end(&mut bytes)
            .map_err(io_err(path))?;
        let body_len = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if body_len < bytes.len() {
            // #13316: a torn write; a `pending` row was synced before any post.
            tracing::warn!(path = %path.display(), "result ledger: torn final line cut");
            file.set_len(body_len as u64)
                .and_then(|()| file.sync_all())
                .map_err(io_err(path))?;
        }
        let mut rows = Vec::new();
        for (n, line) in bytes[..body_len].split(|b| *b == b'\n').enumerate() {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let row: LedgerRow =
                serde_json::from_slice(line).map_err(|_| LedgerError::Corrupt {
                    path: path.clone(),
                    line: n + 1,
                })?;
            rows.push(row);
        }
        Ok(FileSession {
            path: path.clone(),
            lock_path,
            file,
            rows,
            lock,
        })
    }

    /// The flock on `lock_path`, bounded by the lock wait, on the file the
    /// path still names.
    fn take_lock(&self, lock_path: &Path) -> Result<File, LedgerError> {
        let deadline = Instant::now() + self.lock_wait;
        loop {
            let lock = open_private(lock_path, false)?;
            match lock.try_lock() {
                // #13316: the locked fd must still be the file at the path;
                // a lock swapped in between open and lock is retried.
                Ok(()) if same_file(&lock, lock_path) => return Ok(lock),
                Ok(()) => {
                    tracing::warn!(path = %lock_path.display(), "result ledger: lock file swapped; retrying")
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(io_err(lock_path)(e)),
            }
            drop(lock);
            if Instant::now() >= deadline {
                return Err(LedgerError::LockTimeout {
                    path: lock_path.to_path_buf(),
                    wait: self.lock_wait,
                });
            }
            std::thread::sleep(LOCK_RETRY);
        }
    }
}

/// A locked, replayed ledger; the lock is released on drop.
#[derive(Debug)]
pub struct FileSession {
    path: PathBuf,
    lock_path: PathBuf,
    file: File,
    rows: Vec<LedgerRow>,
    lock: File,
}

impl LedgerSession for FileSession {
    fn history(&self, caller: &str, key: &str) -> Vec<LedgerRow> {
        self.rows
            .iter()
            .filter(|r| r.caller == caller && r.key == key)
            .cloned()
            .collect()
    }

    /// What: refuses when the lock or the log is no longer the file at its
    /// path (#13316: an unlinked or replaced file), then one write and a data
    /// sync, so a row is durable before `Ok`.
    /// Test: `a_swapped_lock_or_log_fails_the_holder_closed`.
    fn append(&mut self, row: &LedgerRow) -> Result<(), String> {
        for (file, path) in [(&self.lock, &self.lock_path), (&self.file, &self.path)] {
            if !same_file(file, path) {
                return Err(format!(
                    "{} is no longer the file this session opened",
                    path.display()
                ));
            }
        }
        let mut line = serde_json::to_vec(row).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.file
            .write_all(&line)
            .and_then(|()| self.file.sync_data())
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        self.rows.push(row.clone());
        Ok(())
    }
}

/// True when `file` is still the file `path` names (device and inode), not
/// following a symlink at `path`.
fn same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), std::fs::symlink_metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Open `path` read-write, created 0600, never through a symlink or a FIFO
/// wait, and require a regular file; `append` opens it for appending.
fn open_private(path: &Path, append: bool) -> Result<File, LedgerError> {
    let mut opts = OpenOptions::new();
    opts.create(true)
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    if append {
        opts.append(true);
    } else {
        opts.write(true).truncate(false);
    }
    let file = opts.open(path).map_err(io_err(path))?;
    let meta = file.metadata().map_err(io_err(path))?;
    if !meta.is_file() {
        return Err(LedgerError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("not a regular file"),
        });
    }
    Ok(file)
}

/// An `Io` error builder for `path`.
fn io_err(path: &Path) -> impl Fn(std::io::Error) -> LedgerError + '_ {
    move |source| LedgerError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// The current UTC time, RFC 3339 to the millisecond.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
#[path = "result_ledger_tests.rs"]
mod tests;
