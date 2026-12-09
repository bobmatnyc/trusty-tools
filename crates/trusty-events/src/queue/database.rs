//! The redb queue store: delivery records and their per-recipient pending
//! index (#13151, plan v3 section C).
//!
//! Why: a message must survive a crash between the publish reply and the
//! stream send, and the record and its index must never disagree. One redb
//! write transaction per publish or ack gives both.
//! What: `messages` maps (recipient, id) to the whole message while it is
//! queued, and to a payload-free receipt (its SHA-256 digest) once acked;
//! `pending` maps (recipient, seq) to the id of each unacked message, in
//! publish order; `pending_counts` caps a recipient at [`MAX_PENDING`];
//! `last_seq` hands out the store-wide sequence. A publish or an ack updates
//! the record, the index and the count in one commit.
//! Test: `super::tests`, `tests/daemon_queue.rs`.

use std::fs::{OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::Context;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::store::{AckOutcome, Published, QueueError, QueueStore};
use super::wire::{MessageStatus, QueuedMessage};

/// The database file inside the queue directory.
pub(super) const DATABASE_FILE: &str = "queue.redb";
pub(super) const MESSAGES: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("messages");
const PENDING: TableDefinition<(&str, u64), &str> = TableDefinition::new("pending");
const LAST_SEQ: TableDefinition<(), u64> = TableDefinition::new("last_seq");
const COUNTS: TableDefinition<&str, u64> = TableDefinition::new("pending_counts");
/// Unacked messages one recipient may hold before a new ID is refused.
///
/// Test: `super::tests::full_recipient_keeps_duplicate_receipts_and_other_recipients_available`.
pub(super) const MAX_PENDING: u64 = 1000;

/// One stored message, by delivery state.
///
/// Why: an acked payload (up to 1 MiB) is dead weight; dedup needs only the
/// id, which is the key, and a digest of the content (#13151).
/// What: `Queued` holds the whole message; `Delivered` holds only the
/// SHA-256 of the payload's JSON encoding.
/// Test: `super::tests::an_acked_record_keeps_no_payload`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Record {
    /// Not yet acked: sent on every stream the recipient opens.
    Queued {
        /// The message as published.
        message: QueuedMessage,
    },
    /// Acked: kept for dedup, never pruned yet.
    Delivered {
        /// SHA-256 of the payload's JSON encoding.
        digest: [u8; 32],
    },
}

/// SHA-256 of `payload`'s JSON encoding, the content a receipt is compared on.
fn digest(payload: &serde_json::Value) -> Result<[u8; 32], QueueError> {
    let bytes = serde_json::to_vec(payload).context("encode payload for its digest")?;
    Ok(Sha256::digest(bytes).into())
}

/// The durable queue store over one redb database.
pub(super) struct RedbStore(Database);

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
            tx.open_table(MESSAGES)?;
            tx.open_table(PENDING)?;
            tx.open_table(LAST_SEQ)?;
            tx.open_table(COUNTS)?;
            tx.commit()?;
            Ok(db)
        })()
        .with_context(|| format!("open queue database {}", path.display()))?;
        Ok(Self(db))
    }
}

impl QueueStore for RedbStore {
    fn publish(
        &self,
        recipient: &str,
        id: &str,
        payload: serde_json::Value,
    ) -> Result<Published, QueueError> {
        let tx = self.0.begin_write().context("begin queue publish")?;
        {
            let mut messages = tx.open_table(MESSAGES).context("open messages")?;
            if let Some(row) = messages.get((recipient, id)).context("lookup message")? {
                let old: Record =
                    serde_json::from_slice(row.value()).context("decode stored message")?;
                // #13151: an acked receipt has no payload; compare digests.
                let (status, same) = match old {
                    Record::Queued { message } => {
                        (MessageStatus::Queued, message.payload == payload)
                    }
                    Record::Delivered { digest: stored } => {
                        (MessageStatus::Delivered, stored == digest(&payload)?)
                    }
                };
                if !same {
                    return Err(QueueError::Conflict);
                }
                return Ok(Published {
                    status,
                    duplicate: true,
                });
            }
            let mut pending = tx.open_table(PENDING).context("open pending index")?;
            let mut counts = tx.open_table(COUNTS).context("open pending counts")?;
            let count = counts
                .get(recipient)
                .context("read pending count")?
                .map_or(0, |row| row.value());
            if count >= MAX_PENDING {
                return Err(QueueError::Full);
            }
            counts
                .insert(recipient, count + 1)
                .context("increment pending count")?;
            let mut seqs = tx.open_table(LAST_SEQ).context("open sequence")?;
            let previous = seqs
                .get(())
                .context("read sequence")?
                .map_or(0, |row| row.value());
            let seq = previous
                .checked_add(1)
                .context("queue sequence exhausted")?;
            let record = Record::Queued {
                message: QueuedMessage {
                    recipient: recipient.into(),
                    message_id: id.into(),
                    payload,
                    seq,
                    published_at_ms: chrono::Utc::now().timestamp_millis(),
                },
            };
            let bytes = serde_json::to_vec(&record).context("encode message")?;
            messages
                .insert((recipient, id), bytes.as_slice())
                .context("insert message")?;
            pending
                .insert((recipient, seq), id)
                .context("index message")?;
            seqs.insert((), seq).context("advance sequence")?;
        }
        tx.commit().context("commit publish")?;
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
        let Some(first) = after.checked_add(1) else {
            return Ok(Vec::new());
        };
        let tx = self.0.begin_read().context("begin pending lookup")?;
        let pending = tx.open_table(PENDING).context("open pending index")?;
        let messages = tx.open_table(MESSAGES).context("open messages")?;
        let mut batch = Vec::new();
        for entry in pending
            .range((recipient, first)..=(recipient, u64::MAX))
            .context("read pending range")?
            .take(limit)
        {
            let (_, id) = entry.context("read pending key")?;
            let row = messages
                .get((recipient, id.value()))
                .context("read message")?
                .context("missing indexed message")?;
            match serde_json::from_slice(row.value()).context("decode pending message")? {
                Record::Queued { message } => batch.push(message),
                Record::Delivered { .. } => {
                    return Err(anyhow::anyhow!("pending index names a delivered message").into());
                }
            }
        }
        Ok(batch)
    }

    fn ack(&self, recipient: &str, id: &str) -> Result<AckOutcome, QueueError> {
        let tx = self.0.begin_write().context("begin acknowledgement")?;
        {
            let mut messages = tx.open_table(MESSAGES).context("open messages")?;
            let record: Record = match messages.get((recipient, id)).context("read message")? {
                None => return Ok(AckOutcome::Unknown),
                Some(row) => serde_json::from_slice(row.value()).context("decode message")?,
            };
            let message = match record {
                Record::Delivered { .. } => return Ok(AckOutcome::AlreadyDelivered),
                Record::Queued { message } => message,
            };
            let mut counts = tx.open_table(COUNTS).context("open pending counts")?;
            let count = counts
                .get(recipient)
                .context("read pending count")?
                .context("missing pending count")?
                .value();
            counts
                .insert(
                    recipient,
                    count.checked_sub(1).context("invalid pending count")?,
                )
                .context("decrement pending count")?;
            // #13151: the receipt replaces the payload in this same transaction.
            let receipt = Record::Delivered {
                digest: digest(&message.payload)?,
            };
            let bytes = serde_json::to_vec(&receipt).context("encode receipt")?;
            messages
                .insert((recipient, id), bytes.as_slice())
                .context("record receipt")?;
            tx.open_table(PENDING)
                .context("open pending index")?
                .remove((recipient, message.seq))
                .context("remove pending entry")?;
        }
        tx.commit().context("commit acknowledgement")?;
        Ok(AckOutcome::Delivered)
    }
}
