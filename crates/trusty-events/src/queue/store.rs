//! The queue store interface and its error type (#13151).
//!
//! Why: the backend is an open question (epic #13150, plan section F3). The
//! RPC handlers see only [`QueueStore`], so a later backend replaces
//! [`super::journal::JournalStore`] without touching them, and a test can
//! inject a store whose writes fail.
//! What: a synchronous trait. Every write is durable before it returns `Ok`;
//! the async handlers call it on the blocking pool.
//! Test: `super::tests::a_store_write_error_is_an_rpc_error_not_a_success`.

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
/// Test: `super::tests` over [`super::journal::JournalStore`] and a failing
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

    /// Mark `message_id` for `recipient` delivered.
    fn ack(&self, recipient: &str, message_id: &str) -> Result<AckOutcome, QueueError>;
}

/// Why the queue store could not be opened or written.
///
/// Why: the daemon refuses to start on an open error, like the event log, and
/// a write error must reach the publisher as an RPC error (#13151).
/// What: one arm per operator action: the directory, an I/O step on a named
/// path, a corrupt record, or a store that stopped accepting writes.
/// Test: `super::tests::a_corrupt_record_before_the_last_fails_the_open`,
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
    /// A record other than the last does not decode; the store fails closed.
    #[error("queue journal {path} line {line} does not decode: {source}")]
    Corrupt {
        /// The journal.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// The decode error.
        #[source]
        source: serde_json::Error,
    },
    /// The journal path is not a regular file.
    #[error("queue journal {path} is not a regular file")]
    NotAFile {
        /// The path.
        path: PathBuf,
    },
    /// A record could not be encoded.
    #[error("encode a queue record: {0}")]
    Encode(#[source] serde_json::Error),
    /// An earlier append failed and could not be rolled back; the store takes
    /// no more writes until the daemon restarts and replays it.
    #[error("the queue journal {path} refused writes after a failed append")]
    Broken {
        /// The journal.
        path: PathBuf,
    },
}
