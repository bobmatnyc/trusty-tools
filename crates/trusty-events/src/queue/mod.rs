//! The durable per-recipient queue: `events.queue.publish`,
//! `events.queue.stream` and `events.queue.ack` on the bus socket (#13151,
//! epic #13150 phase P1a).
//!
//! Why: `events.subscribe` is a live, loss-tolerant feed. Work that must not be
//! lost — a scheduled prompt for one assistant — needs a message that waits
//! for its recipient and leaves only when the recipient accepts it. The queue
//! is opt-in: nothing about the live feed changes.
//! What: a publisher stores a message for a named recipient under its own
//! stable message id; a second publish of the same (recipient, id) is a no-op
//! answering the stored state. A recipient opens a stream and gets every
//! message it has not acked, in store order, then each new one as it is
//! published. It acks each on a separate connection, which marks it
//! `delivered` (accepted). A message sent and not acked is sent again on the
//! next stream the recipient opens; one stream sends each message once. A
//! recipient has at most one open stream: a second is refused until the first
//! closes, so two streams never hold the same unacked message. A
//! store error is an RPC error, never a success. Backoff, dead letters and
//! `not_before` are later phases.
//! Retention: an ack drops the payload; the acked id and a digest of its
//! content stay for dedup and are not pruned yet (#13151).
//! Test: `super::queue::tests`, `tests/daemon_queue.rs`.

mod database;
mod store;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use trusty_common::uds::server::{RpcError, RpcRouter, RpcStreamItems};

pub use store::QueueError;
pub(crate) use store::{AckOutcome, QueueStore};
use wire::{
    AckParams, AckReply, METHOD_QUEUE_ACK, METHOD_QUEUE_PUBLISH, METHOD_QUEUE_STREAM,
    MessageStatus, PublishParams, PublishReply, StreamParams, validate_key,
};

/// Largest number of open `events.queue.stream` connections.
///
/// Why: a stream holds a connection slot for its life; with
/// `serve::MAX_SUBSCRIBERS` this leaves most of the 256 slots to producers.
pub(crate) const MAX_QUEUE_STREAMS: usize = 64;

/// Messages read from the store per step of a stream.
const STREAM_BATCH: usize = 64;

/// The queue's store and the signal that a message was published.
pub(crate) struct Queue {
    store: Arc<dyn QueueStore>,
    published: watch::Sender<u64>,
    streams: Arc<Semaphore>,
    /// Recipients with an open stream.
    active: Arc<Mutex<HashSet<String>>>,
}

impl Queue {
    /// A queue over `store`, allowing `max_streams` open streams.
    pub(crate) fn new(store: Arc<dyn QueueStore>, max_streams: usize) -> Self {
        Self {
            store,
            published: watch::Sender::new(0),
            streams: Arc::new(Semaphore::new(max_streams)),
            active: Arc::default(),
        }
    }

    /// Open the redb store in `dir` (created 0700, file 0600).
    ///
    /// # Errors
    ///
    /// Any [`QueueError`] from opening the database.
    pub(crate) fn open(dir: &Path) -> Result<Self, QueueError> {
        let store = database::RedbStore::open(dir)?;
        Ok(Self::new(Arc::new(store), MAX_QUEUE_STREAMS))
    }
}

/// Register the three queue methods on `router`.
///
/// Test: `super::queue::tests::publish_then_stream_then_ack_leaves_nothing_pending`.
pub(crate) fn register(router: RpcRouter, queue: Arc<Queue>) -> RpcRouter {
    let publishing = Arc::clone(&queue);
    let acking = Arc::clone(&queue);
    router
        .typed(METHOD_QUEUE_PUBLISH, move |params: PublishParams| {
            let queue = Arc::clone(&publishing);
            async move { publish(&queue, params).await }
        })
        .typed(METHOD_QUEUE_ACK, move |params: AckParams| {
            let queue = Arc::clone(&acking);
            async move { ack(&queue, params).await }
        })
        .typed_stream(METHOD_QUEUE_STREAM, move |params: StreamParams| {
            let opened = open_stream(&queue, params);
            async move { opened }
        })
}

/// Run `call` on the store from the blocking pool.
async fn blocking<T, F>(queue: &Queue, method: &str, call: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce(&dyn QueueStore) -> Result<T, QueueError> + Send + 'static,
{
    let store = Arc::clone(&queue.store);
    match tokio::task::spawn_blocking(move || call(store.as_ref())).await {
        Ok(Ok(value)) => Ok(value),
        // #13151: a store failure is the caller's error, never a success.
        Ok(Err(QueueError::Conflict)) => Err(RpcError::invalid_params(
            "message ID already used for different content",
        )),
        Ok(Err(QueueError::Full)) => Err(RpcError::internal(
            "queue_full: retry after capacity becomes available",
        )),
        Ok(Err(e)) => {
            tracing::error!(error = %e, method, "queue store failed");
            Err(RpcError::internal(format!(
                "{method}: the queue store failed: {e}"
            )))
        }
        Err(e) => Err(RpcError::internal(format!(
            "{method}: the queue store task ended: {e}"
        ))),
    }
}

/// Store one message, or answer the stored state of a duplicate.
async fn publish(queue: &Queue, params: PublishParams) -> Result<PublishReply, RpcError> {
    validate_key("recipient", &params.recipient)?;
    validate_key("message_id", &params.message_id)?;
    let PublishParams {
        recipient,
        message_id,
        payload,
    } = params;
    let (r, m) = (recipient.clone(), message_id.clone());
    let published = blocking(queue, METHOD_QUEUE_PUBLISH, move |store| {
        store.publish(&r, &m, payload)
    })
    .await?;
    if !published.duplicate {
        queue.published.send_modify(|n| *n = n.wrapping_add(1));
    }
    Ok(PublishReply {
        recipient,
        message_id,
        status: published.status,
        duplicate: published.duplicate,
    })
}

/// Mark one message delivered.
///
/// # Errors
///
/// `invalid_params` for an id never published to that recipient; nothing is
/// written.
async fn ack(queue: &Queue, params: AckParams) -> Result<AckReply, RpcError> {
    validate_key("recipient", &params.recipient)?;
    validate_key("message_id", &params.message_id)?;
    let AckParams {
        recipient,
        message_id,
    } = params;
    let (r, m) = (recipient.clone(), message_id.clone());
    let outcome = blocking(queue, METHOD_QUEUE_ACK, move |store| store.ack(&r, &m)).await?;
    let already_delivered = match outcome {
        AckOutcome::Delivered => false,
        AckOutcome::AlreadyDelivered => true,
        AckOutcome::Unknown => {
            return Err(RpcError::invalid_params(format!(
                "no message {message_id:?} was published to {recipient:?}"
            )));
        }
    };
    Ok(AckReply {
        recipient,
        message_id,
        status: MessageStatus::Delivered,
        already_delivered,
    })
}

/// A recipient's one open stream; dropping it lets the next stream open.
struct RecipientClaim {
    active: Arc<Mutex<HashSet<String>>>,
    recipient: String,
}

impl RecipientClaim {
    /// Claim `recipient`, or `None` when a stream for it is already open.
    fn take(active: &Arc<Mutex<HashSet<String>>>, recipient: &str) -> Option<Self> {
        let mut set = active.lock().unwrap_or_else(PoisonError::into_inner);
        set.insert(recipient.to_string()).then(|| Self {
            active: Arc::clone(active),
            recipient: recipient.to_string(),
        })
    }
}

impl Drop for RecipientClaim {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.recipient);
    }
}

/// Open one stream, or refuse it.
///
/// One open stream per recipient: a second is refused, retryably, until the
/// first closes, so two streams never both hold the same unacked message.
///
/// # Errors
///
/// `invalid_params` for a bad recipient; `internal` when every stream slot is
/// in use or a stream for this recipient is already open.
///
/// Test: `super::queue::tests::second_stream_for_one_recipient_is_refused`.
fn open_stream(queue: &Arc<Queue>, params: StreamParams) -> Result<RpcStreamItems, RpcError> {
    validate_key("recipient", &params.recipient)?;
    // #13151 (support-operator review 5a): refuse, never replace.
    let claim = RecipientClaim::take(&queue.active, &params.recipient).ok_or_else(|| {
        RpcError::internal(format!(
            "{STREAM_BUSY}: {:?}; retry after it closes",
            params.recipient
        ))
    })?;
    let slot = Arc::clone(&queue.streams)
        .try_acquire_owned()
        .map_err(|_| {
            RpcError::internal("events.queue.stream: every stream slot is in use; retry later")
        })?;
    let (tx, items) = mpsc::channel(STREAM_BATCH);
    // Subscribe before the first read, so a publish between the read and the
    // wait is not missed.
    let published = queue.published.subscribe();
    tokio::spawn(pump(
        Arc::clone(queue),
        params.recipient,
        tx,
        published,
        (slot, claim),
    ));
    Ok(items)
}

/// The start of the refusal a second stream for one recipient gets.
pub(crate) const STREAM_BUSY: &str = "events.queue.stream: a stream is already open for recipient";

/// Send the recipient's queued messages, then each new one, until the reader
/// leaves. A store error ends the stream with an error frame.
async fn pump(
    queue: Arc<Queue>,
    recipient: String,
    tx: mpsc::Sender<Result<serde_json::Value, RpcError>>,
    mut published: watch::Receiver<u64>,
    _held: (OwnedSemaphorePermit, RecipientClaim),
) {
    let mut after = 0u64;
    loop {
        published.mark_unchanged();
        let r = recipient.clone();
        let batch = blocking(&queue, METHOD_QUEUE_STREAM, move |store| {
            store.pending(&r, after, STREAM_BATCH)
        })
        .await;
        let batch = match batch {
            Ok(batch) => batch,
            Err(e) => {
                let _ = tx.send(Err(e)).await;
                return;
            }
        };
        let full = batch.len() == STREAM_BATCH;
        for message in batch {
            after = message.seq;
            let value = match serde_json::to_value(&message) {
                Ok(value) => Ok(value),
                Err(e) => Err(RpcError::internal(format!("encode a queued message: {e}"))),
            };
            let failed = value.is_err();
            if tx.send(value).await.is_err() || failed {
                return;
            }
        }
        if full {
            continue;
        }
        tokio::select! {
            changed = published.changed() => if changed.is_err() { return },
            () = tx.closed() => return,
        }
    }
}
