//! The queue store interface and its error type (#13151, #13150 P1b).
//!
//! Why: the RPC handlers and the timer see only [`QueueStore`], so a test can
//! inject a store whose writes fail and prove a store error never reaches a
//! caller as success.
//! What: a synchronous trait over [`super::database::RedbStore`]. Every write
//! commits before it returns `Ok`; the async handlers call it on the blocking
//! pool. Every method takes the caller's wall-clock time, so a test drives
//! the clock.
//! Test: `super::tests::a_store_write_error_is_an_rpc_error_not_a_success`,
//! `super::tests::publish_returns_only_after_durable_commit`,
//! `super::retry_tests::a_failing_store_never_reports_a_redrive_or_list_as_success`.

use std::path::PathBuf;

use trusty_common::uds::UdsSecurityError;

use super::wire::{MessageStatus, QueuedMessage, RecipientState};

/// What a publish did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Published {
    /// The stored state after the call.
    pub status: MessageStatus,
    /// `true` when the (recipient, message id) was already stored.
    pub duplicate: bool,
}

/// What an ack did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckOutcome {
    /// The message moved from queued or dead to delivered.
    Delivered,
    /// An earlier ack had already delivered it; nothing changed.
    AlreadyDelivered,
    /// No message with that id was published to that recipient.
    Unknown,
}

/// What a redrive did (#13150 P1b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedriveOutcome {
    /// A dead letter is queued again under its own id, due now.
    Redriven,
    /// Already queued; nothing changed.
    AlreadyQueued,
    /// Already acked; nothing changed and nothing is replayed.
    AlreadyDelivered,
    /// No record: never published, or its receipt aged out, so prior
    /// acceptance cannot be checked.
    Unknown,
}

/// What one timer step did (#13150 P1b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Expired {
    /// Messages dead-lettered: their last allowed send went unacked.
    pub dead: usize,
    /// Delivered receipts removed after their retention.
    pub pruned: usize,
    /// The earliest due time after now, if any.
    pub next_due_ms: Option<i64>,
}

/// A durable per-recipient message store.
///
/// Why/What: see the module docs. Implementations hold their own lock.
/// Test: `super::tests` and `super::retry_tests` over
/// [`super::database::RedbStore`] and a failing fake.
pub(crate) trait QueueStore: Send + Sync + 'static {
    /// Store `payload` for `recipient` under `message_id`, due at
    /// `not_before_unix` or now, unless that pair is already stored, in
    /// which case nothing changes.
    fn publish(
        &self,
        recipient: &str,
        message_id: &str,
        payload: serde_json::Value,
        not_before_unix: Option<i64>,
        now_ms: i64,
    ) -> Result<Published, QueueError>;

    /// Claim up to `limit` of `recipient`'s messages due at `now_ms`, in store
    /// order: each send is counted and its next due time committed before
    /// this returns. A due message already sent [`super::schedule::MAX_ATTEMPTS`]
    /// times is dead-lettered instead.
    fn take_due(
        &self,
        recipient: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<QueuedMessage>, QueueError>;

    /// A new stream opened for `recipient`: every message sent to an earlier
    /// stream and not acked is due now.
    fn release(&self, recipient: &str, now_ms: i64) -> Result<(), QueueError>;

    /// Mark `message_id` for `recipient` delivered, keeping only a digest of
    /// its payload for dedup.
    fn ack(&self, recipient: &str, message_id: &str, now_ms: i64)
    -> Result<AckOutcome, QueueError>;

    /// Queue a dead letter again under its own id.
    fn redrive(
        &self,
        recipient: &str,
        message_id: &str,
        now_ms: i64,
    ) -> Result<RedriveOutcome, QueueError>;

    /// One timer step: dead-letter exhausted messages, prune old receipts,
    /// and report the next due time.
    fn expire(&self, now_ms: i64) -> Result<Expired, QueueError>;

    /// Per-recipient state, for one recipient or all.
    fn list(&self, recipient: Option<&str>, now_ms: i64)
    -> Result<Vec<RecipientState>, QueueError>;
}

/// Why the queue store could not be opened or written.
///
/// Why: the daemon refuses to start on an open error, like the event log, and
/// a write error must reach the publisher as an RPC error (#13151).
/// What: one arm per operator action: the directory, an I/O step on a named
/// path, database operations and publisher errors.
/// Test: `super::tests::corrupt_database_is_refused`,
/// `super::tests::a_store_write_error_is_an_rpc_error_not_a_success`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum QueueError {
    /// The queue directory could not be created at 0700 or verified.
    #[error("prepare the queue directory {path}: {source}")]
    Dir {
        /// The directory.
        path: PathBuf,
        /// Why it was refused.
        #[source]
        source: UdsSecurityError,
    },
    /// A file operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },
    /// A database operation failed.
    #[error("{0:#}")]
    Database(#[from] anyhow::Error),
    /// The stable ID was used with different content.
    #[error("conflicting message ID")]
    Conflict,
    /// The recipient cannot accept more queued deliveries.
    #[error("recipient queue is full")]
    Full,
}
