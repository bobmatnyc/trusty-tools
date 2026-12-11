//! The `ta` result idempotency ledger, `channels/results.jsonl` (#13316).
//!
//! Why: a retry of the same result must post once, across a daemon restart,
//! and a send whose outcome is unknown must never be reposted blind. This is
//! a Fail-Open Check site: no failure here may read as "not yet posted".
//! What: an append-only JSONL log beside the question table. One row per
//! state change of a `(caller, key)`; the last row wins. [`ResultLedger::session`]
//! takes an exclusive `flock` on `results.jsonl.lock` for the whole
//! read-decide-post-record sequence, so two retries of one key cannot both
//! post. A newline-terminated line that does not decode fails the session
//! (fail closed); an unterminated final line is a torn write and is cut, which
//! is safe because a `pending` row is synced before any post. Rows are never
//! pruned (a pruned key would invite a second post).
//! Test: `result_ledger_tests.rs`.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record format version every row carries.
pub const LEDGER_VERSION: u32 = 1;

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
}

/// The ledger, as `result_send` uses it: one locked session per send.
pub trait LedgerSession {
    /// The last row for `(caller, key)`, if any.
    fn latest(&self, caller: &str, key: &str) -> Option<LedgerRow>;
    /// Append `row` durably (written and synced) before returning `Ok`.
    fn append(&mut self, row: &LedgerRow) -> Result<(), String>;
}

/// The file-backed ledger at one path.
#[derive(Debug, Clone)]
pub struct ResultLedger {
    path: PathBuf,
}

impl ResultLedger {
    /// The ledger at `path`; nothing is opened until [`Self::session`].
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Lock the ledger and replay it.
    ///
    /// What: creates the directory 0700 and the log and lock 0600 (no
    /// symlink followed, no FIFO waited on), takes a blocking exclusive
    /// `flock` on `<path>.lock`, then reads every row. A complete line that
    /// does not decode is `Corrupt`; an unterminated tail is cut. The lock is
    /// held until the session drops. Blocking.
    /// Test: `a_session_replays_the_last_row_per_key`,
    /// `a_corrupt_middle_line_fails_closed`, `a_torn_tail_is_cut`,
    /// `the_log_is_0600`, `a_second_session_waits_for_the_first`.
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
        let lock = open_private(&lock_path, false)?;
        lock.lock().map_err(io_err(&lock_path))?;
        let mut file = open_private(path, true)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(io_err(path))?;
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
            file,
            rows,
            _lock: lock,
        })
    }
}

/// A locked, replayed ledger; the lock is released on drop.
#[derive(Debug)]
pub struct FileSession {
    path: PathBuf,
    file: File,
    rows: Vec<LedgerRow>,
    _lock: File,
}

impl LedgerSession for FileSession {
    fn latest(&self, caller: &str, key: &str) -> Option<LedgerRow> {
        self.rows
            .iter()
            .rev()
            .find(|r| r.caller == caller && r.key == key)
            .cloned()
    }

    fn append(&mut self, row: &LedgerRow) -> Result<(), String> {
        let mut line = serde_json::to_vec(row).map_err(|e| e.to_string())?;
        line.push(b'\n');
        // One write, then a data sync: a row is durable before `Ok`.
        self.file
            .write_all(&line)
            .and_then(|()| self.file.sync_data())
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        self.rows.push(row.clone());
        Ok(())
    }
}

/// Open `path` read-write, created 0600, never through a symlink or a FIFO
/// wait; `append` opens it for appending.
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
