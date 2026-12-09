//! Local durable delivery records and their per-recipient ready index.
use std::fs::{OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::Context;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use super::store::{AckOutcome, Published, QueueError, QueueStore};
use super::wire::{MessageStatus, QueuedMessage};

pub(super) const DATABASE_FILE: &str = "queue.redb";
const MESSAGES: TableDefinition<(&str, &str), &[u8]> = TableDefinition::new("messages");
const PENDING: TableDefinition<(&str, u64), &str> = TableDefinition::new("pending");
const LAST_SEQ: TableDefinition<(), u64> = TableDefinition::new("last_seq");
const COUNTS: TableDefinition<&str, u64> = TableDefinition::new("pending_counts");
pub(super) const MAX_PENDING: u64 = 1000;

#[derive(Serialize, Deserialize)]
struct Record {
    message: QueuedMessage,
    status: MessageStatus,
}

pub(super) struct RedbStore(Database);

impl RedbStore {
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
                if old.message.payload != payload {
                    return Err(QueueError::Conflict);
                }
                return Ok(Published {
                    status: old.status,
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
            let record = Record {
                message: QueuedMessage {
                    recipient: recipient.into(),
                    message_id: id.into(),
                    payload,
                    seq,
                    published_at_ms: chrono::Utc::now().timestamp_millis(),
                },
                status: MessageStatus::Queued,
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
            let record: Record =
                serde_json::from_slice(row.value()).context("decode pending message")?;
            batch.push(record.message);
        }
        Ok(batch)
    }

    fn ack(&self, recipient: &str, id: &str) -> Result<AckOutcome, QueueError> {
        let tx = self.0.begin_write().context("begin acknowledgement")?;
        {
            let mut messages = tx.open_table(MESSAGES).context("open messages")?;
            let mut record: Record = match messages.get((recipient, id)).context("read message")? {
                None => return Ok(AckOutcome::Unknown),
                Some(row) => serde_json::from_slice(row.value()).context("decode message")?,
            };
            if record.status == MessageStatus::Delivered {
                return Ok(AckOutcome::AlreadyDelivered);
            }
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
            record.status = MessageStatus::Delivered;
            let bytes = serde_json::to_vec(&record).context("encode receipt")?;
            messages
                .insert((recipient, id), bytes.as_slice())
                .context("record receipt")?;
            tx.open_table(PENDING)
                .context("open pending index")?
                .remove((recipient, record.message.seq))
                .context("remove pending entry")?;
        }
        tx.commit().context("commit acknowledgement")?;
        Ok(AckOutcome::Delivered)
    }
}
