//! The per-user store of approval-proof nonces `ta handoff verify` has
//! accepted (#13006, Df0 D2).
//!
//! Why: a sealed proof is valid for 120 s, so a copy sent twice inside that
//! window would verify twice. The verify command is the only place a nonce is
//! consumed; this store makes the second use fail with `replay`, across every
//! assistant instance of the user and across a restart.
//! What: one file, [`NONCE_FILE`], in the crate's data directory (not in an
//! instance home). One line per accepted nonce: `<64 lower-case hex> <unix
//! seconds accepted>`. [`NonceStore::check_and_insert`] takes an exclusive
//! `fs4` lock on the sibling `<file>.lock`, reads the file, drops entries older
//! than [`KEEP_SECS`], answers whether the nonce is already there, and when it
//! is not, rewrites the file (tmp + rename) with the nonce added, all under
//! the one lock. Files are created owner-only (0600). Any read, lock, parse or
//! write failure is a [`NonceStoreError`]: the caller fails closed.
//! Test: `super::tests::verify_cmd_tests` — the store tests.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

/// The store's file name inside the data directory.
pub const NONCE_FILE: &str = "approval-proof-nonces.v1";

/// How long an accepted nonce is kept, in seconds: the 120 s lifetime plus
/// the 30 s clock skew a proof may carry.
pub const KEEP_SECS: i64 = 150;

/// How long [`NonceStore::check_and_insert`] tries for the lock by default.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(2);

/// The pause between two lock attempts.
const LOCK_RETRY: Duration = Duration::from_millis(5);

/// Why the store could not answer. Every variant fails the proof closed.
#[derive(Debug, Error)]
pub enum NonceStoreError {
    /// A file operation on the store failed.
    #[error("the nonce store could not be {what}: {source}")]
    Io {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    /// Another process held the lock for the whole wait.
    #[error("the nonce store lock was busy for {0:?}")]
    Busy(Duration),
    /// A line of the store is not `<nonce> <seconds>`.
    #[error("the nonce store has an unreadable line {0}")]
    Corrupt(usize),
    /// The data directory could not be resolved.
    #[error("the nonce store has no path: {0}")]
    NoPath(String),
}

impl NonceStoreError {
    fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> Self {
        move |source| Self::Io { what, source }
    }
}

/// One nonce store file and how long to wait for its lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonceStore {
    pub path: PathBuf,
    pub lock_wait: Duration,
}

impl NonceStore {
    /// The store at `path`, with [`DEFAULT_LOCK_WAIT`].
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            lock_wait: DEFAULT_LOCK_WAIT,
        }
    }

    /// The user's store: [`NONCE_FILE`] in `trusty_common::resolve_data_dir`
    /// for the agents app, shared by every assistant instance.
    pub fn user_default() -> Result<Self, NonceStoreError> {
        let dir = trusty_common::resolve_data_dir(trusty_agents_common::health::AGENTS_APP_NAME)
            .map_err(|e| NonceStoreError::NoPath(format!("{e:#}")))?;
        Ok(Self::at(dir.join(NONCE_FILE)))
    }

    /// Record `nonce` as used at `now`, unless it already is.
    ///
    /// Why: #13006 — check and insert must be one step, or two parallel
    /// verifications of one proof could both see the nonce as new.
    /// What: under the exclusive lock on `<path>.lock` (tried for
    /// `lock_wait`): read the entries (a missing file is empty), keep those
    /// with `now - at <= KEEP_SECS`, answer `Ok(false)` when `nonce` is among
    /// them and write nothing; else write the kept entries plus `(nonce, now)`
    /// and answer `Ok(true)`. The lock is released when the lock file closes.
    /// Test: `super::tests::verify_cmd_tests::parallel_verifications_accept_one_and_replay_the_rest`,
    /// `super::tests::verify_cmd_tests::old_entries_are_pruned_and_young_ones_block_a_replay`,
    /// `super::tests::verify_cmd_tests::every_store_failure_is_store_error_never_ok`.
    pub fn check_and_insert(&self, nonce: &str, now: i64) -> Result<bool, NonceStoreError> {
        let lock = open_private(&sibling(&self.path, ".lock"), false)?;
        lock_exclusive(&lock, self.lock_wait)?;
        let mut entries: Vec<(String, i64)> = read_entries(&self.path)?
            .into_iter()
            .filter(|(_, at)| now.saturating_sub(*at) <= KEEP_SECS)
            .collect();
        if entries.iter().any(|(seen, _)| seen == nonce) {
            return Ok(false);
        }
        entries.push((nonce.to_string(), now));
        write_entries(&self.path, &entries)?;
        drop(lock);
        Ok(true)
    }

    /// The entries the file holds now, unpruned; for tests and diagnostics.
    /// Test: `super::tests::verify_cmd_tests::old_entries_are_pruned_and_young_ones_block_a_replay`.
    pub fn entries(&self) -> Result<Vec<(String, i64)>, NonceStoreError> {
        read_entries(&self.path)
    }
}

/// `path` with `suffix` appended to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Open `path` for writing, creating it owner-only; `truncate` empties it.
fn open_private(path: &Path, truncate: bool) -> Result<File, NonceStoreError> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(truncate);
    crate::state_writer::private_mode(&mut opts)
        .open(path)
        .map_err(NonceStoreError::io("opened"))
}

/// Take the exclusive lock on `file`, retrying until `wait` has passed.
fn lock_exclusive(file: &File, wait: Duration) -> Result<(), NonceStoreError> {
    let started = Instant::now();
    loop {
        match fs4::FileExt::try_lock(file) {
            Ok(()) => return Ok(()),
            Err(fs4::TryLockError::WouldBlock) if started.elapsed() < wait => {
                std::thread::sleep(LOCK_RETRY);
            }
            Err(fs4::TryLockError::WouldBlock) => return Err(NonceStoreError::Busy(wait)),
            Err(fs4::TryLockError::Error(e)) => return Err(NonceStoreError::io("locked")(e)),
        }
    }
}

/// The store's entries; a missing file has none.
fn read_entries(path: &Path) -> Result<Vec<(String, i64)>, NonceStoreError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(NonceStoreError::io("read")(e)),
    };
    raw.lines()
        .enumerate()
        .map(|(i, line)| {
            let parsed = line.split_once(' ').and_then(|(nonce, at)| {
                let hex = nonce.len() == 64
                    && nonce
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                if !hex {
                    return None;
                }
                Some((nonce.to_string(), at.parse::<i64>().ok()?))
            });
            parsed.ok_or(NonceStoreError::Corrupt(i + 1))
        })
        .collect()
}

/// Replace the store with `entries`: an owner-only `<path>.tmp`, synced,
/// then renamed over `path`.
fn write_entries(path: &Path, entries: &[(String, i64)]) -> Result<(), NonceStoreError> {
    let tmp = sibling(path, ".tmp");
    // A stale tmp may carry other permissions; it is replaced, never reused.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(NonceStoreError::io("written")(e)),
    }
    let mut body = String::new();
    for (nonce, at) in entries {
        body.push_str(&format!("{nonce} {at}\n"));
    }
    let mut file = open_private(&tmp, true)?;
    file.write_all(body.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(NonceStoreError::io("written"))?;
    std::fs::rename(&tmp, path).map_err(NonceStoreError::io("written"))
}
