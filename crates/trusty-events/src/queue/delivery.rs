//! The redb store's delivery steps: send, release, expire and list (epic
//! #13150 phase P1b, plan v3.1 sections B and C).
//!
//! Why: a send, its retry schedule and its dead-lettering are state changes
//! like a publish, so each commits with its indexes before a frame leaves.
//! What: [`RedbStore::take_due_at`] counts each due send and commits its next
//! due time (the ack deadline plus backoff) before the stream writes it; a
//! due message already sent [`MAX_ATTEMPTS`] times is dead-lettered instead.
//! [`RedbStore::release_at`] makes every unacked send due now when a new
//! stream opens. [`RedbStore::expire_at`] is the timer's step. An index
//! entry naming a message that is not queued fails a send or a release, but
//! the timer drops it with an error log (#13158). The [`QueueStore`] impl
//! lives here too.
//! Test: `super::retry_tests`,
//! `super::retry_tests::a_due_deadline_after_the_last_send_buries_instead_of_sending`,
//! `super::retry_tests::a_stale_index_entry_fails_a_send_and_the_timer_drops_it`.

use std::collections::BTreeMap;

use anyhow::Context;
use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata as _};

use super::database::{DEAD, MESSAGES, PENDING, Record, RedbStore, Tables};
use super::schedule::{DELIVERED_RETENTION_MS, MAX_ATTEMPTS, jitter_seed, next_due_ms};
use super::store::{AckOutcome, Expired, Published, QueueError, QueueStore, RedriveOutcome};
use super::wire::{LIST_LIMIT, ListedMessage, QueuedMessage, RecipientState};

/// The `last_error` of a message whose last allowed send went unacked.
pub(super) fn exhausted(attempts: u32) -> String {
    format!("no ack after {attempts} sends")
}

/// Every (seq, id) in `recipient`'s pending index, in store order.
fn pending_ids(t: &Tables<'_>, recipient: &str) -> anyhow::Result<Vec<(u64, String)>> {
    let mut ids = Vec::new();
    for entry in t
        .pending
        .range((recipient, 0)..=(recipient, u64::MAX))
        .context("read pending range")?
    {
        let (key, id) = entry.context("read pending key")?;
        ids.push((key.value().1, id.value().to_string()));
    }
    Ok(ids)
}

impl RedbStore {
    /// See [`QueueStore::take_due`].
    pub(super) fn take_due_at(
        &self,
        recipient: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<QueuedMessage>, QueueError> {
        let tx = self.0.begin_write().context("begin send")?;
        let mut sent = Vec::new();
        {
            let mut t = Tables::open(&tx)?;
            for (_, id) in pending_ids(&t, recipient)? {
                if sent.len() >= limit {
                    break;
                }
                let Some(Record::Queued {
                    mut message,
                    due_ms,
                    last_error,
                }) = t.record(recipient, &id)?
                else {
                    return Err(anyhow::anyhow!(
                        "pending index names a message that is not queued"
                    )
                    .into());
                };
                if due_ms.is_some_and(|due| due > now_ms) {
                    continue; // #13150 P1b: never before its due time
                }
                if message.attempt >= MAX_ATTEMPTS {
                    let reason = exhausted(message.attempt);
                    t.bury(message, due_ms, reason, now_ms)?;
                    continue;
                }
                let last_error = match message.attempt {
                    0 => last_error,
                    n => Some(format!("send {n} was not acked")),
                };
                message.attempt += 1;
                let seed = jitter_seed(recipient, &id, message.attempt);
                let next = next_due_ms(now_ms, message.attempt, seed);
                t.reindex_due(&message, due_ms, Some(next))?;
                sent.push(message.clone());
                let record = Record::Queued {
                    message,
                    due_ms: Some(next),
                    last_error,
                };
                t.put(recipient, &id, &record)?;
            }
        }
        tx.commit().context("commit send")?;
        Ok(sent)
    }

    /// See [`QueueStore::release`].
    pub(super) fn release_at(&self, recipient: &str, now_ms: i64) -> Result<(), QueueError> {
        let tx = self.0.begin_write().context("begin release")?;
        {
            let mut t = Tables::open(&tx)?;
            for (_, id) in pending_ids(&t, recipient)? {
                let Some(Record::Queued {
                    message,
                    due_ms,
                    last_error,
                }) = t.record(recipient, &id)?
                else {
                    return Err(anyhow::anyhow!(
                        "pending index names a message that is not queued"
                    )
                    .into());
                };
                // Only a sent, unacked message; a scheduled one keeps its time.
                if message.attempt == 0 || due_ms.is_none_or(|due| due <= now_ms) {
                    continue;
                }
                t.reindex_due(&message, due_ms, Some(now_ms))?;
                let record = Record::Queued {
                    message,
                    due_ms: Some(now_ms),
                    last_error,
                };
                t.put(recipient, &id, &record)?;
            }
        }
        tx.commit().context("commit release")?;
        Ok(())
    }

    /// See [`QueueStore::expire`].
    pub(super) fn expire_at(&self, now_ms: i64) -> Result<Expired, QueueError> {
        let tx = self.0.begin_write().context("begin expiry")?;
        let mut expired = Expired::default();
        {
            let mut t = Tables::open(&tx)?;
            let after_now = now_ms.saturating_add(1);
            let mut due_now = Vec::new();
            for entry in t
                .due
                .range(..(after_now, "", 0))
                .context("read due index")?
            {
                let (key, id) = entry.context("read due key")?;
                let (at, recipient, seq) = key.value();
                due_now.push((at, recipient.to_string(), seq, id.value().to_string()));
            }
            for (at, recipient, seq, id) in due_now {
                match t.record(&recipient, &id)? {
                    Some(Record::Queued {
                        message, due_ms, ..
                    }) => {
                        if message.attempt >= MAX_ATTEMPTS {
                            let reason = exhausted(message.attempt);
                            t.bury(message, due_ms, reason, now_ms)?;
                            expired.dead += 1;
                        }
                    }
                    // #13158 M2: an entry naming no queued message is dropped,
                    // not failed on: an error here would stop the timer for
                    // every recipient. take_due and release still fail closed.
                    _ => {
                        tracing::error!(
                            %recipient,
                            message_id = %id,
                            "due index names a message that is not queued; dropping the entry"
                        );
                        t.due
                            .remove((at, recipient.as_str(), seq))
                            .context("drop stale due entry")?;
                    }
                }
            }
            // #13150 P1b: a receipt is kept seven days, then dropped.
            let cutoff = now_ms.saturating_sub(DELIVERED_RETENTION_MS);
            let mut old = Vec::new();
            for entry in t
                .delivered
                .range(..(cutoff, "", ""))
                .context("read receipt ages")?
            {
                let (key, _) = entry.context("read receipt age")?;
                let (at, r, id) = key.value();
                old.push((at, r.to_string(), id.to_string()));
            }
            for (at, recipient, id) in old {
                t.delivered
                    .remove((at, recipient.as_str(), id.as_str()))
                    .context("drop receipt age")?;
                if let Some(Record::Delivered { .. }) = t.record(&recipient, &id)? {
                    t.messages
                        .remove((recipient.as_str(), id.as_str()))
                        .context("drop receipt")?;
                    expired.pruned += 1;
                }
            }
            let next = t
                .due
                .range((after_now, "", 0)..)
                .context("read due index")?
                .next();
            if let Some(entry) = next {
                expired.next_due_ms = Some(entry.context("read due key")?.0.value().0);
            }
        }
        tx.commit().context("commit expiry")?;
        Ok(expired)
    }

    /// See [`QueueStore::list`].
    pub(super) fn list_at(
        &self,
        only: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<RecipientState>, QueueError> {
        let tx = self.0.begin_read().context("begin list")?;
        let messages = tx.open_table(MESSAGES).context("open messages")?;
        let mut states: BTreeMap<String, RecipientState> = BTreeMap::new();
        for (table, dead) in [(PENDING, false), (DEAD, true)] {
            let index = tx.open_table(table).context("open index")?;
            if index.len().context("count index")? == 0 {
                continue;
            }
            let range = match only {
                Some(r) => index.range((r, 0)..=(r, u64::MAX)),
                None => index.range::<(&str, u64)>(..),
            }
            .context("read index")?;
            for entry in range {
                let (key, id) = entry.context("read index key")?;
                let recipient = key.value().0;
                let row = messages
                    .get((recipient, id.value()))
                    .context("read message")?
                    .context("missing indexed message")?;
                let record: Record =
                    serde_json::from_slice(row.value()).context("decode message")?;
                let state = states
                    .entry(recipient.to_string())
                    .or_insert_with(|| RecipientState {
                        recipient: recipient.to_string(),
                        pending: 0,
                        oldest_pending_age_secs: None,
                        queued: Vec::new(),
                        dead_count: 0,
                        dead: Vec::new(),
                    });
                listed(state, record, dead, now_ms)?;
            }
        }
        Ok(states.into_values().collect())
    }
}

/// Add one indexed record to `state`.
fn listed(
    state: &mut RecipientState,
    record: Record,
    dead: bool,
    now_ms: i64,
) -> anyhow::Result<()> {
    match (record, dead) {
        (
            Record::Queued {
                message,
                due_ms,
                last_error,
            },
            false,
        ) => {
            state.pending += 1;
            // Sendable since its publish or its `not_before`, whichever is later.
            let since = message
                .not_before_unix
                .map_or(message.published_at_ms, |at| {
                    at.saturating_mul(1_000).max(message.published_at_ms)
                });
            if since <= now_ms {
                let age = (now_ms - since) / 1_000;
                state.oldest_pending_age_secs =
                    Some(state.oldest_pending_age_secs.map_or(age, |a| a.max(age)));
            }
            if state.queued.len() < LIST_LIMIT {
                state.queued.push(ListedMessage {
                    message_id: message.message_id,
                    attempts: message.attempt,
                    last_error,
                    at_unix: due_ms.map(|ms| ms.div_euclid(1_000)),
                });
            }
        }
        (
            Record::Dead {
                message,
                last_error,
                dead_at_ms,
            },
            true,
        ) => {
            state.dead_count += 1;
            if state.dead.len() < LIST_LIMIT {
                state.dead.push(ListedMessage {
                    message_id: message.message_id,
                    attempts: message.attempt,
                    last_error,
                    at_unix: Some(dead_at_ms.div_euclid(1_000)),
                });
            }
        }
        _ => anyhow::bail!("an index names a record in another state"),
    }
    Ok(())
}

impl QueueStore for RedbStore {
    fn publish(
        &self,
        recipient: &str,
        id: &str,
        payload: serde_json::Value,
        not_before_unix: Option<i64>,
        now_ms: i64,
    ) -> Result<Published, QueueError> {
        self.publish_at(recipient, id, payload, not_before_unix, now_ms)
    }

    fn take_due(
        &self,
        recipient: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<QueuedMessage>, QueueError> {
        self.take_due_at(recipient, now_ms, limit)
    }

    fn release(&self, recipient: &str, now_ms: i64) -> Result<(), QueueError> {
        self.release_at(recipient, now_ms)
    }

    fn ack(&self, recipient: &str, id: &str, now_ms: i64) -> Result<AckOutcome, QueueError> {
        self.ack_at(recipient, id, now_ms)
    }

    fn redrive(
        &self,
        recipient: &str,
        id: &str,
        now_ms: i64,
    ) -> Result<RedriveOutcome, QueueError> {
        self.redrive_at(recipient, id, now_ms)
    }

    fn expire(&self, now_ms: i64) -> Result<Expired, QueueError> {
        self.expire_at(now_ms)
    }

    fn list(
        &self,
        recipient: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<RecipientState>, QueueError> {
        self.list_at(recipient, now_ms)
    }
}

#[cfg(test)]
impl RedbStore {
    /// Every queued message for `recipient`, in store order, without sending.
    pub(super) fn queued(&self, recipient: &str) -> Vec<QueuedMessage> {
        let tx = self.0.begin_read().expect("begin read");
        let pending = tx.open_table(PENDING).expect("pending");
        let messages = tx.open_table(MESSAGES).expect("messages");
        let mut out = Vec::new();
        for entry in pending
            .range((recipient, 0)..=(recipient, u64::MAX))
            .expect("range")
        {
            let (_, id) = entry.expect("entry");
            let row = messages
                .get((recipient, id.value()))
                .expect("read")
                .expect("indexed");
            if let Ok(Record::Queued { message, .. }) = serde_json::from_slice(row.value()) {
                out.push(message);
            }
        }
        out
    }

    /// Whether a receipt-age entry exists for (recipient, id).
    pub(super) fn has_receipt_age(&self, recipient: &str, id: &str) -> bool {
        let tx = self.0.begin_read().expect("begin read");
        let ages = tx.open_table(super::database::DELIVERED).expect("ages");
        ages.iter()
            .expect("iter")
            .filter_map(Result::ok)
            .any(|(k, _)| {
                let (_, r, i) = k.value();
                r == recipient && i == id
            })
    }
}
