//! The per-instance handoff ledger (#11650, slice 3c).
//!
//! Why: a handoff dispatches work to another process. A retry must not
//! dispatch it twice, and a crash between dispatch and the record of its
//! handle must never read as success. The ledger is the one record of both.
//! What: [`Ledger`] over `<home>/stores/handoffs.jsonl`, one
//! [`LedgerRecord`] per line, append-only. [`Ledger::open`] takes an exclusive
//! lock on the file and holds it until the [`Ledger`] is dropped, so a whole
//! handoff (key check, intent, dispatch, completion) runs under one lock, the
//! same `File::lock` the turn log uses. A crash releases the lock with the
//! process. #12453: the file mechanics are [`LockedJsonl`], shared with the
//! approvals ledger. [`Ledger::entries`] folds the records per key; an intent with no
//! completion after it reads as [`Outcome::OutcomeUnknown`].
//! Test: `super::tests::ledger_tests` — the whole module.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{HandoffError, Target};
use crate::assistants::AssistantHome;

/// File name of the ledger inside the home's `stores/` directory.
pub const LEDGER_FILE: &str = "handoffs.jsonl";

/// Record format version written by this build.
pub const LEDGER_RECORD_VERSION: u32 = 1;

/// The detail an intent with no completion reads as.
pub const NO_COMPLETION: &str = "an intent was recorded but no completion followed (the handoff stopped before a handle was recorded)";

/// One ledger line.
/// Test: `super::tests::ledger_tests::records_round_trip_through_the_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LedgerRecord {
    /// Written and synced BEFORE the dispatch.
    Intent {
        v: u32,
        key: String,
        at: String,
        target: Target,
        task: String,
        /// #13648: the tc managed session id (a UUID) this key dispatches
        /// under; `None` on tm, Architect and rows written before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        managed_session_id: Option<String>,
    },
    /// Written after the dispatch returned.
    Done {
        v: u32,
        key: String,
        at: String,
        result: Outcome,
    },
    /// #12453: the user marked the key's delegation as dealt with. It no
    /// longer counts as open; nothing is dispatched or undone.
    Resolved {
        v: u32,
        key: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// #12797: written and synced BEFORE the target is asked to stop the
    /// key's work. One with no `Cancelled` after it means the stop may or
    /// may not have reached the target.
    CancelIntent { v: u32, key: String, at: String },
    /// #12797: written after the target stopped the work. Terminal: the key
    /// never dispatches or replays again.
    Cancelled { v: u32, key: String, at: String },
    /// #12797: written and synced BEFORE the finished turn is posted, with
    /// the turn's exact text, so a re-post after a crash is the same turn.
    NotifyIntent {
        v: u32,
        key: String,
        at: String,
        text: String,
    },
    /// #12797: written after the finished turn was posted. Terminal: the
    /// key's finish is never posted again.
    Notified { v: u32, key: String, at: String },
}

/// What one handoff attempt produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// The target accepted the work; `handle` names it there.
    Dispatched {
        handle: String,
        /// tm only: how the instance's durable session was used.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tm_session: Option<TmSessionUse>,
    },
    /// The target refused, or nothing was sent. A retry may dispatch.
    Failed { error: String },
    /// The work may or may not have been dispatched. Never success.
    OutcomeUnknown { error: String },
}

/// How a tm handoff used the instance's one durable session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TmSessionUse {
    /// No session was recorded; this handoff created it.
    Created,
    /// The recorded session was live and the task was sent into it.
    Reused,
    /// The recorded session was gone; this handoff created a new one.
    Replaced { previous: String, reason: String },
}

/// One key's history, folded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    /// The target the key's first intent named.
    pub target: Target,
    /// The task text the key's first intent carried.
    pub task: String,
    /// The latest state; an open intent is [`Outcome::OutcomeUnknown`].
    pub outcome: Outcome,
    /// #12453: when the key was last marked resolved; a later intent clears it.
    pub resolved: Option<String>,
    /// #12797: when a cancel was first requested; no later record clears it.
    pub cancel_requested: Option<String>,
    /// #12797: when the target stopped the work; terminal.
    pub cancelled: Option<String>,
    /// #12797: the finished turn's text, from the first `notify_intent`.
    pub notify_text: Option<String>,
    /// #12797: when the finished turn was posted; terminal.
    pub notified: Option<String>,
    /// #13648: the managed session id the key's first intent carried.
    pub managed_session_id: Option<String>,
    /// #13619: the stamp of the `done` row that recorded the latest
    /// dispatch; `None` unless the outcome is dispatched.
    pub dispatched_at: Option<String>,
}

impl LedgerEntry {
    /// Whether a cancel is recorded for the key, requested or done.
    ///
    /// Why: #12797 — a key with either cancel record never dispatches or
    /// replays; a requested cancel may already have stopped the work.
    /// Test: `super::tests::cancel_tests::a_cancelled_key_never_dispatches_or_replays`.
    pub fn cancel_recorded(&self) -> bool {
        self.cancel_requested.is_some() || self.cancelled.is_some()
    }
}

/// One record type a [`LockedJsonl`] file holds.
///
/// Why: #12453 — the handoff ledger and the approvals ledger share one
/// append-only, locked file format; only the record type differs.
pub(crate) trait JsonlRecord: Serialize + DeserializeOwned {
    /// The record version this build writes and reads.
    const VERSION: u32;
    /// The version this record carries.
    fn version(&self) -> u32;

    /// Whether this build reads a line that parsed; the default accepts
    /// exactly [`Self::VERSION`].
    ///
    /// Why: #13436 — the contact store reads every version up to its own and
    /// keeps a newer build's line as a skipped record with a warning, so it
    /// overrides this; every other record keeps the exact-version rule.
    /// Test: `crate::tasks::tests::store_tests::an_unknown_version_is_an_error`,
    /// `crate::contacts::tests::store_tests::a_newer_or_unknown_line_is_skipped_with_a_warning`.
    fn readable(&self) -> Result<(), String> {
        match self.version() {
            v if v == Self::VERSION => Ok(()),
            v => Err(format!("unknown record version {v}")),
        }
    }
}

impl JsonlRecord for LedgerRecord {
    const VERSION: u32 = LEDGER_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Intent { v, .. }
            | Self::Done { v, .. }
            | Self::Resolved { v, .. }
            | Self::CancelIntent { v, .. }
            | Self::Cancelled { v, .. }
            | Self::NotifyIntent { v, .. }
            | Self::Notified { v, .. } => *v,
        }
    }
}

/// An append-only jsonl file, exclusively locked for as long as this value
/// lives (#12453: extracted from [`Ledger`] so approvals reuse it).
/// Test: `super::tests::ledger_tests` — the whole module.
#[derive(Debug)]
pub(crate) struct LockedJsonl<R> {
    path: PathBuf,
    file: File,
    records: Vec<R>,
}

impl<R: JsonlRecord> LockedJsonl<R> {
    /// Open (creating) and exclusively lock the file at `path`, then read it.
    ///
    /// What: creates the parent directory, opens read+append, waits for the
    /// lock on a blocking thread, then parses every line. An unterminated
    /// last line (a crash mid-append) is copied to `<file>.corrupt-<time>`,
    /// synced, and truncated off, with a warning. Any other bad line, or an
    /// unknown record version, is [`HandoffError::CorruptLedger`] and the
    /// file is untouched.
    /// Test: `super::tests::ledger_tests::a_torn_last_line_is_quarantined`,
    /// `super::tests::ledger_tests::a_bad_middle_line_is_an_error`.
    pub(crate) async fn open(path: &Path) -> Result<Self, HandoffError> {
        let path = path.to_path_buf();
        let locked = path.clone();
        let file = tokio::task::spawn_blocking(move || lock_file(&locked))
            .await
            .map_err(|e| ledger_io(&path, std::io::Error::other(e)))?
            .map_err(|e| ledger_io(&path, e))?;
        Self::from_locked(path, file)
    }

    /// [`Self::open`] on the calling thread, for a synchronous caller.
    /// #12453: the write-approval gate (`crate::ask::approval`) is sync.
    /// Test: `crate::ask::approval::tests::a_corrupt_store_line_is_refused`.
    pub(crate) fn open_blocking(path: &Path) -> Result<Self, HandoffError> {
        let file = lock_file(path).map_err(|e| ledger_io(path, e))?;
        Self::from_locked(path.to_path_buf(), file)
    }

    pub(super) fn from_locked(path: PathBuf, file: File) -> Result<Self, HandoffError> {
        let mut log = Self {
            path,
            file,
            records: Vec::new(),
        };
        log.load()?;
        Ok(log)
    }

    /// The file's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Every record, in file order.
    pub(crate) fn records(&self) -> &[R] {
        &self.records
    }

    fn load(&mut self) -> Result<(), HandoffError> {
        let mut raw = Vec::new();
        (&self.file)
            .read_to_end(&mut raw)
            .map_err(|e| ledger_io(&self.path, e))?;
        let mut offset = 0;
        let mut line = 0;
        while offset < raw.len() {
            line += 1;
            let Some(len) = raw[offset..].iter().position(|b| *b == b'\n') else {
                return self.quarantine_tail(&raw, offset, line);
            };
            let record = std::str::from_utf8(&raw[offset..offset + len])
                .map_err(|e| e.to_string())
                .and_then(|text| serde_json::from_str::<R>(text).map_err(|e| e.to_string()))
                .and_then(|r| r.readable().map(|()| r))
                .map_err(|reason| HandoffError::CorruptLedger {
                    path: self.path.clone(),
                    line,
                    reason,
                })?;
            self.records.push(record);
            offset += len + 1;
        }
        Ok(())
    }

    /// Move an unterminated last line aside and truncate it off.
    fn quarantine_tail(
        &mut self,
        raw: &[u8],
        offset: usize,
        line: usize,
    ) -> Result<(), HandoffError> {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".corrupt-{stamp}"));
        let quarantine = PathBuf::from(name);
        let io = |e| ledger_io(&self.path, e);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&quarantine)
            .map_err(io)?;
        out.write_all(&raw[offset..])
            .and_then(|()| out.sync_all())
            .map_err(io)?;
        self.file
            .set_len(offset as u64)
            .and_then(|()| self.file.sync_all())
            .map_err(io)?;
        tracing::warn!(
            path = %self.path.display(),
            line,
            quarantine = %quarantine.display(),
            "ledger: the last line was unterminated; moved it aside and truncated it",
        );
        Ok(())
    }

    /// Append `record` as one line and sync it before returning.
    ///
    /// What: one `write_all` on the locked append-only handle, then
    /// `sync_data`. Earlier lines are never touched. On error the record must
    /// be treated as not written.
    /// Test: `super::tests::ledger_tests::records_round_trip_through_the_file`.
    pub(crate) fn append(&mut self, record: R) -> Result<(), HandoffError> {
        let mut line = serde_json::to_string(&record)
            .map_err(|e| ledger_io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e)))?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.sync_data())
            .map_err(|e| ledger_io(&self.path, e))?;
        self.records.push(record);
        Ok(())
    }

    /// Replace the whole file with `keep`, still holding the lock.
    ///
    /// Why: #13784 — the calendar create record is bounded; dropping its
    /// finished lines must never lose an unresolved one to a crash.
    /// What: writes `keep` to a fresh owner-only `<file>.tmp`, syncs and locks
    /// it, renames it over the file and syncs the directory. Until the rename
    /// the old file is whole. A process that waited on the old file's lock
    /// reopens the new one (`lock_file`).
    /// Test: `super::tests::ledger_tests::a_rewrite_keeps_only_the_named_lines`,
    /// `super::tests::ledger_tests::a_waiter_on_a_rewritten_file_reads_the_new_one`.
    pub(crate) fn rewrite(&mut self, keep: Vec<R>) -> Result<(), HandoffError> {
        let mut body = String::new();
        for record in &keep {
            let line = serde_json::to_string(record).map_err(|e| {
                ledger_io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e))
            })?;
            body.push_str(&line);
            body.push('\n');
        }
        self.file = replace_file(&self.path, &body).map_err(|e| ledger_io(&self.path, e))?;
        self.records = keep;
        Ok(())
    }
}

/// Publish `body` at `path` by rename; the returned handle holds its lock.
fn replace_file(path: &Path, body: &str) -> std::io::Result<File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    let tmp = PathBuf::from(name);
    // A leftover of a crashed rewrite; the caller holds the lock, so it is dead.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut opts = std::fs::OpenOptions::new();
    let mut file = crate::state_writer::private_mode(&mut opts)
        .read(true)
        .append(true)
        .create_new(true)
        .open(&tmp)?;
    file.lock()?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    sync_parent(path)?;
    Ok(file)
}

/// Sync the directory holding `path`, so a created or renamed file survives
/// a power loss (#13784).
pub(crate) fn sync_parent(path: &Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) => File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

/// One instance's handoff ledger, locked for as long as this value lives.
/// Test: `super::tests::ledger_tests` — the whole module.
#[derive(Debug)]
pub struct Ledger {
    log: LockedJsonl<LedgerRecord>,
}

impl Ledger {
    /// The ledger path of `home`. Touches no filesystem.
    pub fn path_for(home: &AssistantHome) -> PathBuf {
        home.stores_dir().join(LEDGER_FILE)
    }

    /// Open (creating) and exclusively lock the ledger at `path`, then read it.
    ///
    /// Why: one lock across the whole handoff makes the key check and the
    /// dispatch atomic per instance, so two concurrent retries of one key
    /// dispatch once, and an open intent seen under the lock means its writer
    /// is dead, not in flight.
    /// What: [`LockedJsonl::open`]; a completion lost to a torn last line
    /// leaves its key reading [`Outcome::OutcomeUnknown`].
    /// Test: `super::tests::ledger_tests::a_torn_last_line_is_quarantined`,
    /// `super::tests::ledger_tests::a_bad_middle_line_is_an_error`,
    /// `super::tests::ledger_tests::concurrent_appends_keep_every_line_whole`.
    pub async fn open(path: &Path) -> Result<Self, HandoffError> {
        Ok(Self {
            log: LockedJsonl::open(path).await?,
        })
    }

    /// The ledger file's path.
    pub fn path(&self) -> &Path {
        self.log.path()
    }

    /// Append `record` as one line and sync it before returning.
    /// Test: `super::tests::ledger_tests::records_round_trip_through_the_file`.
    pub fn append(&mut self, record: LedgerRecord) -> Result<(), HandoffError> {
        self.log.append(record)
    }

    /// Every key's folded history.
    ///
    /// What: walks the records in order. A key's target and task come from
    /// its first intent; its outcome is its latest completion, or
    /// [`Outcome::OutcomeUnknown`] with [`NO_COMPLETION`] when an intent is
    /// the last record for it. A completion with no intent before it is
    /// ignored.
    /// Test: `super::tests::ledger_tests::an_intent_without_completion_reads_outcome_unknown`.
    pub fn entries(&self) -> HashMap<String, LedgerEntry> {
        fold(self.log.records())
    }

    /// Read the ledger at `path` without locking or changing it.
    ///
    /// Why: #12453 — every ask lists the instance's open delegations, and a
    /// read must never block on, or race with, a handoff holding the lock.
    /// What: an absent file is empty. Every newline-terminated line must
    /// parse, as in [`Ledger::open`]; an unterminated last line is ignored
    /// (a writer may be mid-append, or crashed) and the file is never
    /// truncated or quarantined.
    /// Test: `super::tests::ledger_tests::a_snapshot_ignores_a_torn_tail_and_never_truncates`.
    pub fn snapshot(path: &Path) -> Result<LedgerSnapshot, HandoffError> {
        Ok(LedgerSnapshot {
            records: read_unlocked(path)?,
        })
    }

    /// The instance's durable tm session: the handle of the latest
    /// dispatched tm handoff, if any.
    ///
    /// Why: #11650 — tm reuses one durable session per instance; the ledger
    /// is where its id is recorded, so there is no second file to drift.
    /// Test: `super::tests::flow_tests::the_second_tm_handoff_reuses_the_session`.
    pub fn tm_session(&self) -> Option<String> {
        let mut targets: HashMap<&str, Target> = HashMap::new();
        let mut current = None;
        for record in self.log.records() {
            match record {
                LedgerRecord::Intent { key, target, .. } => {
                    targets.entry(key.as_str()).or_insert(*target);
                }
                LedgerRecord::Done {
                    key,
                    result: Outcome::Dispatched { handle, .. },
                    ..
                } if targets.get(key.as_str()) == Some(&Target::Tm) => {
                    current = Some(handle.clone());
                }
                LedgerRecord::Done { .. }
                | LedgerRecord::Resolved { .. }
                | LedgerRecord::CancelIntent { .. }
                | LedgerRecord::Cancelled { .. }
                | LedgerRecord::NotifyIntent { .. }
                | LedgerRecord::Notified { .. } => {}
            }
        }
        current
    }
}

/// A read-only copy of a ledger's records ([`Ledger::snapshot`]).
#[derive(Debug, Clone, Default)]
pub struct LedgerSnapshot {
    records: Vec<LedgerRecord>,
}

impl LedgerSnapshot {
    /// Every key's folded history, as [`Ledger::entries`].
    pub fn entries(&self) -> HashMap<String, LedgerEntry> {
        fold(&self.records)
    }

    /// The delegations still open, oldest first: each key once.
    ///
    /// What: a key is open when it is not resolved or cancelled and its outcome is
    /// dispatched (the target holds the work) or unknown (an intent with no
    /// completion, or an unknown result). A failed key is not open: nothing
    /// was sent. Order is each key's first intent.
    /// Test: `pending_delegations_recovered_once` (`ask/tests/state_tests.rs`).
    pub fn open_delegations(&self) -> Vec<OpenDelegation> {
        let entries = self.entries();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for record in &self.records {
            let LedgerRecord::Intent { key, .. } = record else {
                continue;
            };
            if !seen.insert(key.as_str()) {
                continue;
            }
            let Some(entry) = entries.get(key) else {
                continue;
            };
            // #12797: a cancelled key's work is stopped; it is not open.
            if entry.cancelled.is_some() {
                continue;
            }
            let status = match (&entry.resolved, &entry.outcome) {
                (Some(_), _) | (None, Outcome::Failed { .. }) => continue,
                (None, Outcome::Dispatched { handle, .. }) => DelegationStatus::Dispatched {
                    handle: handle.clone(),
                },
                (None, Outcome::OutcomeUnknown { .. }) => DelegationStatus::OutcomeUnknown,
            };
            out.push(OpenDelegation {
                key: key.clone(),
                target: entry.target,
                task: entry.task.clone(),
                status,
            });
        }
        out
    }
}

/// One delegation still open ([`LedgerSnapshot::open_delegations`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDelegation {
    pub key: String,
    pub target: Target,
    pub task: String,
    pub status: DelegationStatus,
}

/// Where an open delegation stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationStatus {
    /// The target accepted it as `handle`.
    Dispatched { handle: String },
    /// An intent with no completion, or a result nobody could confirm.
    OutcomeUnknown,
}

/// Every newline-terminated record of the [`LockedJsonl`] file at `path`,
/// read without its lock.
///
/// Why: #12453 — a reader (an ask listing open delegations; #13437 the
/// `task_lists` tool) must never block on, or race with, a writer holding
/// the lock.
/// What: an absent file is empty. Every newline-terminated line must parse
/// at [`JsonlRecord::VERSION`], else [`HandoffError::CorruptLedger`]; an
/// unterminated last line is ignored (a writer may be mid-append, or
/// crashed) and the file is never truncated or quarantined.
/// Test: `super::tests::ledger_tests::a_snapshot_ignores_a_torn_tail_and_never_truncates`,
/// `crate::tasks::tests::store_tests::a_torn_last_line_keeps_earlier_tasks`.
pub(crate) fn read_unlocked<R: JsonlRecord>(path: &Path) -> Result<Vec<R>, HandoffError> {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(ledger_io(path, e)),
    };
    let mut records = Vec::new();
    let mut offset = 0;
    let mut line = 0;
    while let Some(len) = raw[offset..].iter().position(|b| *b == b'\n') {
        line += 1;
        records.push(parse_line(path, line, &raw[offset..offset + len])?);
        offset += len + 1;
    }
    Ok(records)
}

/// Parse line number `line` (1-based) of `path`.
fn parse_line<R: JsonlRecord>(path: &Path, line: usize, bytes: &[u8]) -> Result<R, HandoffError> {
    std::str::from_utf8(bytes)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str::<R>(text).map_err(|e| e.to_string()))
        .and_then(|r| r.readable().map(|()| r))
        .map_err(|reason| HandoffError::CorruptLedger {
            path: path.to_path_buf(),
            line,
            reason,
        })
}

/// Fold `records` per key.
///
/// What: a key's target, task and (#13648) managed session id come from its
/// first intent; its outcome is
/// its latest completion, or [`Outcome::OutcomeUnknown`] with
/// [`NO_COMPLETION`] when an intent is the last completion-bearing record
/// for it. A `Resolved` record sets `resolved`; a later intent clears it.
/// #12797: `CancelIntent` sets `cancel_requested` (the first one wins) and
/// `Cancelled` sets `cancelled`; neither is cleared. `NotifyIntent` sets
/// `notify_text` (the first one wins) and `Notified` sets `notified`;
/// neither is cleared. #13619: a completion sets `dispatched_at` to its
/// stamp when it is dispatched, else clears it. A completion,
/// resolution or cancel record with no intent before it is ignored.
/// Test: `super::tests::ledger_tests::an_intent_without_completion_reads_outcome_unknown`,
/// `super::tests::ledger_tests::a_resolution_folds_into_the_entry`,
/// `super::tests::cancel_tests::cancel_records_fold_into_the_entry`,
/// `super::tests::notify_tests::notify_records_fold_into_the_entry`.
fn fold(records: &[LedgerRecord]) -> HashMap<String, LedgerEntry> {
    let mut out: HashMap<String, LedgerEntry> = HashMap::new();
    for record in records {
        match record {
            LedgerRecord::Intent {
                key,
                target,
                task,
                managed_session_id,
                ..
            } => {
                let open = Outcome::OutcomeUnknown {
                    error: NO_COMPLETION.to_string(),
                };
                out.entry(key.clone())
                    .and_modify(|e| {
                        e.outcome = open.clone();
                        e.resolved = None;
                    })
                    .or_insert_with(|| LedgerEntry {
                        target: *target,
                        task: task.clone(),
                        outcome: open,
                        resolved: None,
                        cancel_requested: None,
                        cancelled: None,
                        notify_text: None,
                        notified: None,
                        managed_session_id: managed_session_id.clone(),
                        dispatched_at: None,
                    });
            }
            LedgerRecord::Done {
                key, result, at, ..
            } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.outcome = result.clone();
                    // #13619: the finished notice's age counts from here.
                    entry.dispatched_at =
                        matches!(result, Outcome::Dispatched { .. }).then(|| at.clone());
                }
            }
            LedgerRecord::Resolved { key, at, .. } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.resolved = Some(at.clone());
                }
            }
            LedgerRecord::CancelIntent { key, at, .. } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.cancel_requested.get_or_insert_with(|| at.clone());
                }
            }
            LedgerRecord::Cancelled { key, at, .. } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.cancelled = Some(at.clone());
                }
            }
            LedgerRecord::NotifyIntent { key, text, .. } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.notify_text.get_or_insert_with(|| text.clone());
                }
            }
            LedgerRecord::Notified { key, at, .. } => {
                if let Some(entry) = out.get_mut(key) {
                    entry.notified = Some(at.clone());
                }
            }
        }
    }
    out
}

/// Create the parent directory, open `path` read+append (creating it 0600 on
/// unix, #12453), and wait for its exclusive lock.
///
/// #13784: a [`LockedJsonl::rewrite`] renames a new file over `path`, so a
/// waiter whose locked file is no longer the one at `path` opens again.
/// Test: `crate::ask::approval::tests::the_store_file_is_owner_only`,
/// `super::tests::ledger_tests::a_waiter_on_a_rewritten_file_reads_the_new_one`.
fn lock_file(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    lock_opened(path, open_log(path)?)
}

/// Open `path` read+append, creating it owner-only; takes no lock.
pub(super) fn open_log(path: &Path) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    crate::state_writer::private_mode(&mut opts)
        .read(true)
        .append(true)
        .create(true)
        .open(path)
}

/// Wait for the lock of `file`, opened at `path`, until the locked file is the
/// one at `path`. #13784: apart from [`open_log`] so a test can hold the old
/// file before a rewrite.
/// Test: `super::tests::ledger_tests::a_waiter_on_a_rewritten_file_reads_the_new_one`.
pub(super) fn lock_opened(path: &Path, mut file: File) -> std::io::Result<File> {
    loop {
        file.lock()?;
        let held = file.metadata()?;
        match std::fs::metadata(path) {
            Ok(now) if now.dev() == held.dev() && now.ino() == held.ino() => return Ok(file),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        drop(file);
        file = open_log(path)?;
    }
}

fn ledger_io(path: &Path, source: std::io::Error) -> HandoffError {
    HandoffError::LedgerIo {
        path: path.to_path_buf(),
        source,
    }
}

/// The current time as RFC 3339, for record stamps.
pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
