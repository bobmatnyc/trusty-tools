//! The queue store interface and its error type (#13151).
//!
//! Why: the RPC handlers see only [`QueueStore`], so a test can inject a store
//! whose writes fail and prove a store error never reaches a caller as success.
//! What: a synchronous trait over [`super::database::RedbStore`]. Every write
//! commits before it returns `Ok`; the async handlers call it on the blocking
//! pool.
//! Test: `super::tests::a_store_write_error_is_an_rpc_error_not_a_success`,
//! `super::tests::publish_returns_only_after_durable_commit`.

use std::path::PathBuf;

use trusty_common::uds::UdsSecurityError;

use super::wire::{MessageStatus, QueuedMessage};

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
    /// The message moved from queued to delivered.
    Delivered,
    /// An earlier ack had already delivered it; nothing changed.
    AlreadyDelivered,
    /// No message with that id was published to that recipient.
    Unknown,
}

/// A durable per-recipient message store.
///
/// Why/What: see the module docs. Implementations hold their own lock.
/// Test: `super::tests` over [`super::database::RedbStore`] and a failing
/// fake.
pub(crate) trait QueueStore: Send + Sync + 'static {
    /// Store `payload` for `recipient` under `message_id`, unless that pair is
    /// already stored, in which case nothing changes.
    fn publish(
        &self,
        recipient: &str,
        message_id: &str,
        payload: serde_json::Value,
    ) -> Result<Published, QueueError>;

    /// Up to `limit` queued messages for `recipient` with `seq > after`, in
    /// `seq` order.
    fn pending(
        &self,
        recipient: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<QueuedMessage>, QueueError>;

    /// Mark `message_id` for `recipient` delivered, keeping only a digest of
    /// its payload for dedup.
    fn ack(&self, recipient: &str, message_id: &str) -> Result<AckOutcome, QueueError>;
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
