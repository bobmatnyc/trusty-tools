//! The queue store as an append-only NDJSON journal (#13151).
//!
//! Why: the Architect's storage ruling for P1a (2026-12-09 21:48Z): no SQLite
//! in trusty-events; one interface, implemented as a journal file. The event
//! log is already NDJSON, so this adds no dependency.
//! What: `<queue dir>/queue.ndjson`, one [`Record`] per line, every append
//! followed by `fsync` before the call returns. The whole state is held in
//! memory and rebuilt on open by replaying the journal. A last line that does
//! not decode is a torn append: it is skipped with a warning. Any earlier line
//! that does not decode fails the open (fail closed, like the event log).
//! Every open then compacts: the state is written to `queue.ndjson.tmp`,
//! fsynced, renamed over the journal, and the directory fsynced, so a crash at
//! any point leaves either the old journal or the new one. A leftover temp
//! file means the rename never happened; open deletes it. Compaction also runs
//! after an ack once the journal holds more than twice as many records as
//! messages. A compacted delivered message keeps its key, not its payload.
//! The directory is created 0700 and the file 0600.
//! Test: `super::tests::a_torn_final_record_is_skipped_and_earlier_records_kept`,
//! `super::tests::a_leftover_compaction_temp_file_is_discarded_on_open`,
//! `super::tests::the_queue_dir_is_0700_and_the_journal_0600`.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use trusty_common::uds::prepare_socket_dir;

use super::store::{AckOutcome, Published, QueueError, QueueStore};
use super::wire::{MessageStatus, QueuedMessage};

/// The journal's file name inside the queue directory.
pub(crate) const JOURNAL_FILE: &str = "queue.ndjson";
/// The compaction temp file's name inside the queue directory.
pub(crate) const COMPACT_TEMP_FILE: &str = "queue.ndjson.tmp";
/// The journal's mode: the queue holds prompt text.
pub(crate) const JOURNAL_MODE: u32 = 0o600;
/// Fewest records before an ack may trigger compaction.
const COMPACT_MIN_RECORDS: usize = 4096;

/// One journal line.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Record {
    /// A message was stored.
    Publish {
        seq: u64,
        recipient: String,
        message_id: String,
        payload: serde_json::Value,
        published_at_ms: i64,
    },
    /// A stored message was acked.
    Ack {
        recipient: String,
        message_id: String,
        delivered_at_ms: i64,
    },
    /// A delivered message after compaction: its key, without the payload.
    Delivered {
        seq: u64,
        recipient: String,
        message_id: String,
        published_at_ms: i64,
        delivered_at_ms: i64,
    },
}

/// One stored message.
#[derive(Debug, Clone)]
struct Entry {
    recipient: String,
    message_id: String,
    /// `None` once delivered and compacted.
    payload: Option<serde_json::Value>,
    published_at_ms: i64,
    delivered_at_ms: Option<i64>,
}

/// Every stored message, by `seq` and by key.
#[derive(Debug, Default)]
struct State {
    entries: BTreeMap<u64, Entry>,
    index: HashMap<(String, String), u64>,
    next_seq: u64,
}

impl State {
    fn key(recipient: &str, message_id: &str) -> (String, String) {
        (recipient.to_string(), message_id.to_string())
    }

    /// Apply one replayed or appended record. A duplicate publish or an ack
    /// of an unknown key changes nothing.
    fn apply(&mut self, record: Record) {
        match record {
            Record::Publish {
                seq,
                recipient,
                message_id,
                payload,
                published_at_ms,
            } => self.insert(
                seq,
                recipient,
                message_id,
                Some(payload),
                published_at_ms,
                None,
            ),
            Record::Delivered {
                seq,
                recipient,
                message_id,
                published_at_ms,
                delivered_at_ms,
            } => self.insert(
                seq,
                recipient,
                message_id,
                None,
                published_at_ms,
                Some(delivered_at_ms),
            ),
            Record::Ack {
                recipient,
                message_id,
                delivered_at_ms,
            } => {
                let seq = self.index.get(&Self::key(&recipient, &message_id)).copied();
                if let Some(entry) = seq.and_then(|seq| self.entries.get_mut(&seq))
                    && entry.delivered_at_ms.is_none()
                {
                    entry.delivered_at_ms = Some(delivered_at_ms);
                }
            }
        }
    }

    fn insert(
        &mut self,
        seq: u64,
        recipient: String,
        message_id: String,
        payload: Option<serde_json::Value>,
        published_at_ms: i64,
        delivered_at_ms: Option<i64>,
    ) {
        let key = (recipient, message_id);
        if self.index.contains_key(&key) || self.entries.contains_key(&seq) {
            return;
        }
        self.next_seq = self.next_seq.max(seq.saturating_add(1));
        self.index.insert(key.clone(), seq);
        self.entries.insert(
            seq,
            Entry {
                recipient: key.0,
                message_id: key.1,
                payload,
                published_at_ms,
                delivered_at_ms,
            },
        );
    }

    /// The records that rebuild this state, in `seq` order.
    fn compacted(&self) -> impl Iterator<Item = Record> + '_ {
        self.entries
            .iter()
            .map(|(&seq, e)| match e.delivered_at_ms {
                Some(delivered_at_ms) => Record::Delivered {
                    seq,
                    recipient: e.recipient.clone(),
                    message_id: e.message_id.clone(),
                    published_at_ms: e.published_at_ms,
                    delivered_at_ms,
                },
                None => Record::Publish {
                    seq,
                    recipient: e.recipient.clone(),
                    message_id: e.message_id.clone(),
                    payload: e.payload.clone().unwrap_or(serde_json::Value::Null),
                    published_at_ms: e.published_at_ms,
                },
            })
    }
}

/// The open journal and the state it holds.
struct Inner {
    state: State,
    file: File,
    /// Lines in the journal file.
    records: usize,
    /// Set when a failed append could not be rolled back.
    broken: bool,
}

/// The journal-backed [`QueueStore`].
///
/// Why/What: see the module docs.
/// Test: `super::tests::publish_then_stream_then_ack_leaves_nothing_pending`,
/// `super::tests::a_restart_keeps_an_unacked_message`.
pub(crate) struct JournalStore {
    dir: PathBuf,
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl JournalStore {
    /// Open the journal in `dir`, creating `dir` 0700 and the file 0600.
    ///
    /// # Errors
    ///
    /// [`QueueError::Dir`] for the directory, [`QueueError::NotAFile`] when
    /// the journal path is a symlink or another non-file,
    /// [`QueueError::Corrupt`] for an undecodable record before the last, and
    /// [`QueueError::Io`] for a failed read, write or rename.
    pub(crate) fn open(dir: &Path) -> Result<Self, QueueError> {
        prepare_socket_dir(dir).map_err(|source| QueueError::Dir {
            path: dir.to_path_buf(),
            source,
        })?;
        let temp = dir.join(COMPACT_TEMP_FILE);
        match std::fs::remove_file(&temp) {
            Ok(()) => tracing::warn!(
                path = %temp.display(),
                "queue: discarded a compaction temp file a crash left behind"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(io("remove", &temp, source)),
        }
        let path = dir.join(JOURNAL_FILE);
        ensure_private_file(&path)?;
        let state = replay(&path)?;
        let records = compact(dir, &path, &state)?;
        let file = open_append(&path)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            path,
            inner: Mutex::new(Inner {
                state,
                file,
                records,
                broken: false,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // No code path panics between an append and its state update, so a
        // poisoned guard still holds a consistent state.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Append `record` and fsync it. On failure, truncate back to the old
    /// length so no partial line is left mid-file; if that fails too, refuse
    /// every later write.
    fn append(&self, inner: &mut Inner, record: &Record) -> Result<(), QueueError> {
        if inner.broken {
            return Err(QueueError::Broken {
                path: self.path.clone(),
            });
        }
        let mut line = serde_json::to_vec(record).map_err(QueueError::Encode)?;
        line.push(b'\n');
        let before = inner
            .file
            .metadata()
            .map_err(|source| io("stat", &self.path, source))?
            .len();
        let written = inner
            .file
            .write_all(&line)
            .and_then(|()| inner.file.sync_data());
        if let Err(source) = written {
            let rolled_back = inner
                .file
                .set_len(before)
                .and_then(|()| inner.file.sync_data());
            if rolled_back.is_err() {
                inner.broken = true;
            }
            return Err(io("append to", &self.path, source));
        }
        inner.records += 1;
        Ok(())
    }

    /// Compact when the journal holds over twice as many records as messages.
    fn maybe_compact(&self, inner: &mut Inner) {
        let live = inner.state.entries.len();
        if inner.records <= COMPACT_MIN_RECORDS || inner.records <= live.saturating_mul(2) {
            return;
        }
        match compact(&self.dir, &self.path, &inner.state) {
            Ok(records) => match open_append(&self.path) {
                Ok(file) => {
                    inner.file = file;
                    inner.records = records;
                }
                Err(e) => {
                    // The old handle names the replaced inode: writing to it
                    // would be lost. Refuse writes until a restart.
                    tracing::error!(error = %e, "queue: reopen after compaction failed");
                    inner.broken = true;
                }
            },
            // The rename did not happen, so the journal in use is intact.
            Err(e) => tracing::warn!(error = %e, "queue: compaction failed; will retry"),
        }
    }
}

impl QueueStore for JournalStore {
    fn publish(
        &self,
        recipient: &str,
        message_id: &str,
        payload: serde_json::Value,
    ) -> Result<Published, QueueError> {
        let mut inner = self.lock();
        let key = State::key(recipient, message_id);
        if let Some(entry) = inner
            .state
            .index
            .get(&key)
            .and_then(|seq| inner.state.entries.get(seq))
        {
            return Ok(Published {
                status: status_of(entry),
                duplicate: true,
            });
        }
        let record = Record::Publish {
            seq: inner.state.next_seq.max(1),
            recipient: key.0,
            message_id: key.1,
            payload,
            published_at_ms: now_ms(),
        };
        self.append(&mut inner, &record)?;
        inner.state.apply(record);
        Ok(Published {
            status: MessageStatus::Queued,
            duplicate: false,
        })
    }

    fn pending(
        &self,
        recipient: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<QueuedMessage>, QueueError> {
        let inner = self.lock();
        let range = (std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded);
        Ok(inner
            .state
            .entries
            .range(range)
            .filter(|(_, e)| e.recipient == recipient && e.delivered_at_ms.is_none())
            .take(limit)
            .map(|(&seq, e)| QueuedMessage {
                recipient: e.recipient.clone(),
                message_id: e.message_id.clone(),
                payload: e.payload.clone().unwrap_or(serde_json::Value::Null),
                seq,
                published_at_ms: e.published_at_ms,
            })
            .collect())
    }

    fn ack(&self, recipient: &str, message_id: &str) -> Result<AckOutcome, QueueError> {
        let mut inner = self.lock();
        let seq = inner
            .state
            .index
            .get(&State::key(recipient, message_id))
            .copied();
        let Some(entry) = seq.and_then(|seq| inner.state.entries.get(&seq)) else {
            return Ok(AckOutcome::Unknown);
        };
        if entry.delivered_at_ms.is_some() {
            return Ok(AckOutcome::AlreadyDelivered);
        }
        let record = Record::Ack {
            recipient: recipient.to_string(),
            message_id: message_id.to_string(),
            delivered_at_ms: now_ms(),
        };
        self.append(&mut inner, &record)?;
        inner.state.apply(record);
        self.maybe_compact(&mut inner);
        Ok(AckOutcome::Delivered)
    }
}

fn status_of(entry: &Entry) -> MessageStatus {
    if entry.delivered_at_ms.is_some() {
        MessageStatus::Delivered
    } else {
        MessageStatus::Queued
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn io(action: &'static str, path: &Path, source: std::io::Error) -> QueueError {
    QueueError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

/// Create `path` 0600, or check that it is a regular file and narrow its mode.
fn ensure_private_file(path: &Path) -> Result<(), QueueError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => Err(QueueError::NotAFile {
            path: path.to_path_buf(),
        }),
        Ok(meta) if meta.permissions().mode() & 0o777 != JOURNAL_MODE => {
            std::fs::set_permissions(path, Permissions::from_mode(JOURNAL_MODE))
                .map_err(|source| io("narrow the mode of", path, source))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(JOURNAL_MODE)
            .open(path)
            .map(drop)
            .map_err(|source| io("create", path, source)),
        Err(source) => Err(io("stat", path, source)),
    }
}

fn open_append(path: &Path) -> Result<File, QueueError> {
    OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|source| io("open for append", path, source))
}

/// Rebuild the state from the journal at `path`.
///
/// A last line that does not decode is skipped with a warning; an earlier one
/// is [`QueueError::Corrupt`].
fn replay(path: &Path) -> Result<State, QueueError> {
    let bytes = std::fs::read(path).map_err(|source| io("read", path, source))?;
    let lines: Vec<(usize, &[u8])> = bytes
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.iter().all(u8::is_ascii_whitespace))
        .collect();
    let mut state = State {
        next_seq: 1,
        ..State::default()
    };
    for (pos, (index, line)) in lines.iter().enumerate() {
        match serde_json::from_slice::<Record>(line) {
            Ok(record) => state.apply(record),
            Err(e) if pos + 1 == lines.len() => tracing::warn!(
                path = %path.display(),
                line = index + 1,
                error = %e,
                "queue: skipped a torn last record"
            ),
            Err(source) => {
                return Err(QueueError::Corrupt {
                    path: path.to_path_buf(),
                    line: index + 1,
                    source,
                });
            }
        }
    }
    Ok(state)
}

/// Write `state` to the temp file, fsync it, rename it over `path`, and fsync
/// `dir`. Returns the number of records written.
fn compact(dir: &Path, path: &Path, state: &State) -> Result<usize, QueueError> {
    let temp = dir.join(COMPACT_TEMP_FILE);
    let mut out = Vec::new();
    let mut records = 0;
    for record in state.compacted() {
        serde_json::to_writer(&mut out, &record).map_err(QueueError::Encode)?;
        out.push(b'\n');
        records += 1;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(JOURNAL_MODE)
        .open(&temp)
        .map_err(|source| io("create", &temp, source))?;
    file.write_all(&out)
        .and_then(|()| file.sync_all())
        .map_err(|source| io("write", &temp, source))?;
    drop(file);
    std::fs::rename(&temp, path).map_err(|source| io("rename over", path, source))?;
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|source| io("fsync", dir, source))?;
    Ok(records)
}
