//! The redb queue store: delivery records and their indexes (#13151, epic
//! #13150 P1a and P1b, plan v3.1 section C).
//!
//! Why: a message must survive a crash between the publish reply and the
//! stream send, and a record and its indexes must never disagree. One redb
//! write transaction per state change gives both.
//! What: `messages` maps (recipient, id) to a [`Record`]: the whole message
//! while queued or dead, a payload-free receipt once acked. `pending` maps
//! (recipient, seq) to each queued id in publish order; `due` maps
//! (due ms, recipient, seq) to each queued id with a due time, which the
//! timer reads; `dead` maps (recipient, seq) to each dead letter;
//! `delivered` maps (acked ms, recipient, id) to each receipt, for retention;
//! `pending_counts` caps a recipient at [`MAX_PENDING`]; `last_seq` hands out
//! the store-wide sequence. Every change updates the record and its indexes
//! in one commit. The delivery steps (send, release, expire, list) are in
//! `super::delivery`.
//! Test: `super::tests`, `super::retry_tests`, `tests/daemon_queue.rs`.

use std::fs::{OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::Context;
use redb::{Database, ReadableTable, Table, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::schedule::first_due_ms;
use super::store::{AckOutcome, Published, QueueError, RedriveOutcome};
use super::wire::{MessageStatus, QueuedMessage};

/// The database file inside the queue directory.
pub(super) const DATABASE_FILE: &str = "queue.redb";
pub(super) const MESSAGES: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("messages");
pub(super) const PENDING: TableDefinition<(&str, u64), &str> = TableDefinition::new("pending");
pub(super) const LAST_SEQ: TableDefinition<(), u64> = TableDefinition::new("last_seq");
pub(super) const COUNTS: TableDefinition<&str, u64> = TableDefinition::new("pending_counts");
// #13150 P1b: the timer's due index, the dead letters and the receipt ages.
pub(super) const DUE: TableDefinition<(i64, &str, u64), &str> = TableDefinition::new("due");
pub(super) const DEAD: TableDefinition<(&str, u64), &str> = TableDefinition::new("dead");
pub(super) const DELIVERED: TableDefinition<(i64, &str, &str), ()> =
    TableDefinition::new("delivered");
/// Unacked messages one recipient may hold before a new ID is refused. Dead
/// letters do not count.
///
/// Test: `super::tests::full_recipient_keeps_duplicate_receipts_and_other_recipients_available`.
pub(super) const MAX_PENDING: u64 = 1000;

/// One stored message, by delivery state.
///
/// Why: an acked payload (up to 1 MiB) is dead weight; dedup needs only the
/// id, which is the key, and a digest of the content (#13151). A dead letter
/// keeps its payload until an operator redrives it (#13150 P1b).
/// What: `Queued` holds the message, its due time and its last failure;
/// `Dead` the message and why it died; `Delivered` the SHA-256 of the
/// payload's JSON encoding, its `not_before` and when it was acked.
/// Test: `super::tests::an_acked_record_keeps_no_payload`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Record {
    /// Not yet acked: sent when due.
    Queued {
        /// The message as published; `attempt` counts its sends.
        message: QueuedMessage,
        /// When it is next sendable, Unix ms; absent (a P1a record) is now.
        #[serde(default)]
        due_ms: Option<i64>,
        /// Why the last send failed.
        #[serde(default)]
        last_error: Option<String>,
    },
    /// Acked: kept for dedup until [`super::schedule::DELIVERED_RETENTION_MS`].
    Delivered {
        /// SHA-256 of the payload's JSON encoding.
        digest: [u8; 32],
        /// The publisher's `not_before_unix`, part of the compared content.
        #[serde(default)]
        not_before_unix: Option<i64>,
        /// When the ack arrived, Unix ms; absent (a P1a receipt) is never
        /// pruned.
        #[serde(default)]
        delivered_at_ms: Option<i64>,
    },
    /// Never acked within the send limit; kept until redriven.
    Dead {
        /// The message as published; `attempt` counts its sends.
        message: QueuedMessage,
        /// Why it died.
        last_error: Option<String>,
        /// When it died, Unix ms.
        dead_at_ms: i64,
    },
}

/// SHA-256 of `payload`'s JSON encoding, the content a receipt is compared on.
fn digest(payload: &serde_json::Value) -> Result<[u8; 32], QueueError> {
    let bytes = serde_json::to_vec(payload).context("encode payload for its digest")?;
    Ok(Sha256::digest(bytes).into())
}

/// The durable queue store over one redb database.
pub(super) struct RedbStore(pub(super) Database);

/// Every table a state change touches, open in one write transaction.
pub(super) struct Tables<'t> {
    pub messages: Table<'t, (&'static str, &'static str), &'static [u8]>,
    pub pending: Table<'t, (&'static str, u64), &'static str>,
    pub due: Table<'t, (i64, &'static str, u64), &'static str>,
    pub dead: Table<'t, (&'static str, u64), &'static str>,
    pub delivered: Table<'t, (i64, &'static str, &'static str), ()>,
    pub counts: Table<'t, &'static str, u64>,
}

impl<'t> Tables<'t> {
    /// Open every table in `tx`.
    pub(super) fn open(tx: &'t WriteTransaction) -> anyhow::Result<Self> {
        Ok(Self {
            messages: tx.open_table(MESSAGES).context("open messages")?,
            pending: tx.open_table(PENDING).context("open pending index")?,
            due: tx.open_table(DUE).context("open due index")?,
            dead: tx.open_table(DEAD).context("open dead letters")?,
            delivered: tx.open_table(DELIVERED).context("open receipt ages")?,
            counts: tx.open_table(COUNTS).context("open pending counts")?,
        })
    }

    /// The record for (recipient, id), decoded.
    pub(super) fn record(&self, recipient: &str, id: &str) -> anyhow::Result<Option<Record>> {
        match self.messages.get((recipient, id)).context("read message")? {
            None => Ok(None),
            Some(row) => Ok(Some(
                serde_json::from_slice(row.value()).context("decode message")?,
            )),
        }
    }

    /// Store `record` for (recipient, id).
    pub(super) fn put(&mut self, recipient: &str, id: &str, record: &Record) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(record).context("encode message")?;
        self.messages
            .insert((recipient, id), bytes.as_slice())
            .context("write message")?;
        Ok(())
    }

    /// Move a queued message's due-index entry from `old` to `new`.
    pub(super) fn reindex_due(
        &mut self,
        message: &QueuedMessage,
        old: Option<i64>,
        new: Option<i64>,
    ) -> anyhow::Result<()> {
        let (r, seq) = (message.recipient.as_str(), message.seq);
        if let Some(old) = old {
            self.due.remove((old, r, seq)).context("unindex due time")?;
        }
        if let Some(new) = new {
            self.due
                .insert((new, r, seq), message.message_id.as_str())
                .context("index due time")?;
        }
        Ok(())
    }

    /// Change `recipient`'s pending count by one, up or down.
    pub(super) fn bump_count(&mut self, recipient: &str, up: bool) -> anyhow::Result<()> {
        let count = self
            .counts
            .get(recipient)
            .context("read pending count")?
            .map_or(0, |row| row.value());
        let next = if up {
            count.checked_add(1)
        } else {
            count.checked_sub(1)
        };
        self.counts
            .insert(recipient, next.context("invalid pending count")?)
            .context("write pending count")?;
        Ok(())
    }

    /// Dead-letter a queued message: out of the pending and due indexes, into
    /// the dead index, its payload kept.
    pub(super) fn bury(
        &mut self,
        message: QueuedMessage,
        due_ms: Option<i64>,
        last_error: String,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        let (r, id, seq) = (
            message.recipient.clone(),
            message.message_id.clone(),
            message.seq,
        );
        self.pending
            .remove((r.as_str(), seq))
            .context("unindex pending")?;
        self.reindex_due(&message, due_ms, None)?;
        self.dead
            .insert((r.as_str(), seq), id.as_str())
            .context("index dead letter")?;
        self.bump_count(&r, false)?;
        let record = Record::Dead {
            message,
            last_error: Some(last_error),
            dead_at_ms: now_ms,
        };
        self.put(&r, &id, &record)
    }
}

impl RedbStore {
    /// Open or create `dir/queue.redb`: the directory 0700, the file 0600
    /// (narrowed if wider), never through a symlink.
    ///
    /// # Errors
    ///
    /// [`QueueError::Dir`] for the directory; [`QueueError::Database`] for a
    /// file that is not a regular file or does not decode. The file is never
    /// re-created over a corrupt one.
    ///
    /// Test: `super::tests::corrupt_database_is_refused`,
    /// `super::tests::the_queue_dir_is_0700_and_the_database_0600`.
    pub(super) fn open(dir: &Path) -> Result<Self, QueueError> {
        trusty_common::uds::prepare_socket_dir(dir).map_err(|source| QueueError::Dir {
            path: dir.to_owned(),
            source,
        })?;
        let path = dir.join(DATABASE_FILE);
        let db = (|| -> anyhow::Result<Database> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            anyhow::ensure!(
                file.metadata()?.is_file(),
                "expected a regular queue database"
            );
            file.set_permissions(Permissions::from_mode(0o600))?;
            let db = Database::builder().create_file(file)?;
            let tx = db.begin_write()?;
            Tables::open(&tx)?;
            tx.open_table(LAST_SEQ)?;
            tx.commit()?;
            Ok(db)
        })()
        .with_context(|| format!("open queue database {}", path.display()))?;
        Ok(Self(db))
    }

    /// See [`super::store::QueueStore::publish`].
    pub(super) fn publish_at(
        &self,
        recipient: &str,
        id: &str,
        payload: serde_json::Value,
        not_before_unix: Option<i64>,
        now_ms: i64,
    ) -> Result<Published, QueueError> {
        let tx = self.0.begin_write().context("begin queue publish")?;
        {
            let mut t = Tables::open(&tx)?;
            if let Some(old) = t.record(recipient, id)? {
                // #13151: an acked receipt has no payload; compare digests.
                // #13150 P1b: `not_before_unix` is part of the content.
                let (status, same) = match old {
                    Record::Queued { message, .. } => (
                        MessageStatus::Queued,
                        message.payload == payload && message.not_before_unix == not_before_unix,
                    ),
                    Record::Dead { message, .. } => (
                        MessageStatus::Dead,
                        message.payload == payload && message.not_before_unix == not_before_unix,
                    ),
                    Record::Delivered {
                        digest: stored,
                        not_before_unix: stored_at,
                        ..
                    } => (
                        MessageStatus::Delivered,
                        stored == digest(&payload)? && stored_at == not_before_unix,
                    ),
                };
                if !same {
                    return Err(QueueError::Conflict);
                }
                return Ok(Published {
                    status,
                    duplicate: true,
                });
            }
            let count = t
                .counts
                .get(recipient)
                .context("read pending count")?
                .map_or(0, |row| row.value());
            if count >= MAX_PENDING {
                return Err(QueueError::Full);
            }
            t.bump_count(recipient, true)?;
            let mut seqs = tx.open_table(LAST_SEQ).context("open sequence")?;
            let previous = seqs
                .get(())
                .context("read sequence")?
                .map_or(0, |row| row.value());
            let seq = previous
                .checked_add(1)
                .context("queue sequence exhausted")?;
            let message = QueuedMessage {
                recipient: recipient.into(),
                message_id: id.into(),
                payload,
                seq,
                published_at_ms: now_ms,
                not_before_unix,
                attempt: 0,
            };
            let due = first_due_ms(not_before_unix, now_ms);
            t.pending
                .insert((recipient, seq), id)
                .context("index message")?;
            t.reindex_due(&message, None, Some(due))?;
            let record = Record::Queued {
                message,
                due_ms: Some(due),
                last_error: None,
            };
            t.put(recipient, id, &record)?;
            seqs.insert((), seq).context("advance sequence")?;
        }
        tx.commit().context("commit publish")?;
        Ok(Published {
            status: MessageStatus::Queued,
            duplicate: false,
        })
    }

    /// See [`super::store::QueueStore::ack`]. A dead letter acked late is
    /// delivered too: the recipient accepted it.
    pub(super) fn ack_at(
        &self,
        recipient: &str,
        id: &str,
        now_ms: i64,
    ) -> Result<AckOutcome, QueueError> {
        let tx = self.0.begin_write().context("begin acknowledgement")?;
        {
            let mut t = Tables::open(&tx)?;
            let message = match t.record(recipient, id)? {
                None => return Ok(AckOutcome::Unknown),
                Some(Record::Delivered { .. }) => return Ok(AckOutcome::AlreadyDelivered),
                Some(Record::Queued {
                    message, due_ms, ..
                }) => {
                    t.bump_count(recipient, false)?;
                    t.pending
                        .remove((recipient, message.seq))
                        .context("remove pending entry")?;
                    t.reindex_due(&message, due_ms, None)?;
                    message
                }
                // #13150 P1b: a late ack of a dead letter resolves it.
                Some(Record::Dead { message, .. }) => {
                    t.dead
                        .remove((recipient, message.seq))
                        .context("remove dead letter")?;
                    message
                }
            };
            // #13151: the receipt replaces the payload in this same transaction.
            let receipt = Record::Delivered {
                digest: digest(&message.payload)?,
                not_before_unix: message.not_before_unix,
                delivered_at_ms: Some(now_ms),
            };
            t.put(recipient, id, &receipt)?;
            t.delivered
                .insert((now_ms, recipient, id), ())
                .context("index receipt age")?;
        }
        tx.commit().context("commit acknowledgement")?;
        Ok(AckOutcome::Delivered)
    }

    /// See [`super::store::QueueStore::redrive`].
    pub(super) fn redrive_at(
        &self,
        recipient: &str,
        id: &str,
        now_ms: i64,
    ) -> Result<RedriveOutcome, QueueError> {
        let tx = self.0.begin_write().context("begin redrive")?;
        {
            let mut t = Tables::open(&tx)?;
            let (mut message, last_error) = match t.record(recipient, id)? {
                None => return Ok(RedriveOutcome::Unknown),
                Some(Record::Queued { .. }) => return Ok(RedriveOutcome::AlreadyQueued),
                Some(Record::Delivered { .. }) => return Ok(RedriveOutcome::AlreadyDelivered),
                Some(Record::Dead {
                    message,
                    last_error,
                    ..
                }) => (message, last_error),
            };
            let count = t
                .counts
                .get(recipient)
                .context("read pending count")?
                .map_or(0, |row| row.value());
            if count >= MAX_PENDING {
                return Err(QueueError::Full);
            }
            t.bump_count(recipient, true)?;
            t.dead
                .remove((recipient, message.seq))
                .context("remove dead letter")?;
            t.pending
                .insert((recipient, message.seq), id)
                .context("index message")?;
            // #13150 P1b: same id and seq, a fresh send budget, due now.
            message.attempt = 0;
            t.reindex_due(&message, None, Some(now_ms))?;
            let record = Record::Queued {
                message,
                due_ms: Some(now_ms),
                last_error,
            };
            t.put(recipient, id, &record)?;
        }
        tx.commit().context("commit redrive")?;
        Ok(RedriveOutcome::Redriven)
    }
}
