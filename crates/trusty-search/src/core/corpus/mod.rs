//! redb-backed durable chunk corpus (issue #28).
//!
//! Why: prior to this module the chunk corpus was persisted as a single
//! `chunks.json` file rewritten in full after every committed batch. On a
//! 200k-chunk corpus that JSON blob is ~400 MB; serializing it on every batch
//! commit (a reindex emits one commit per 128 files) caused the
//! memory-explosion documented in `PersistState` and forced a full re-read of
//! the entire file into a `HashMap` on every daemon restart. redb gives us:
//!   * crash-safe, atomic per-batch commits (no half-written file window),
//!   * O(batch) incremental writes instead of O(corpus) full rewrites,
//!   * the option to stream chunks back at startup without holding two copies
//!     (the JSON `Vec<RawChunk>` plus the live `HashMap`) in RAM at once.
//!
//! What: [`CorpusStore`] wraps a `redb::Database` with two tables — one keyed
//! by `chunk_id` holding the serialized [`RawChunk`](crate::core::chunker::RawChunk),
//! one keyed by file path holding the serialized per-file
//! [`RawEntity`](crate::core::entity::RawEntity) list. Values are serialized
//! with `serde_json` (already a workspace dependency; no new crate, and the
//! human-readable form keeps `redb` dumps debuggable).
//!
//! Test: see the `tests` submodule — `roundtrip` writes chunks + entities and
//! reads them back into a fresh store; `missing_db_is_empty` covers the
//! first-run / post-upgrade fallback; `delete_removes_chunk` covers eviction.

// #14194: the change number the Tantivy word index is compared with.
mod change_stamp;
pub mod contrib;
mod corpus_ops;
// #14269: a file's hash is stored only over the rows it names.
mod hash_claim;
// #10664: which embedder produced this corpus's vectors.
mod embedder_stamp;
// #10738: the identity stamp and pending-bump marker in `_meta`.
mod identity_meta;
// #10110: range reads and one-transaction deletes for a batch removal.
mod batch_remove_ops;
// #8959: durable "persisted symbol graph is stale" mark.
mod kg_dirty_ops;
mod kg_ops;
mod meta_ops;
// #4333: typed classification of *why* a corpus open failed, so a transient
// timeout is never reported as a corrupted on-disk format.
pub mod open_failure;
pub(crate) mod open_guard;
// #12819: a refused reopen logs once per index per minute, not per query.
pub(crate) mod refusal_log;
// #8884: the durable record of refused embeddings, read at restore.
mod refusal_ops;
// #9169: when a reindex last committed the corpus, read by project.resolve.
mod reindex_stamp;
// #12819: an open running redb's repair tells the open gate to wait for it.
pub(crate) mod repair_watch;
mod store_impl;
mod tables;
// #5357: `_meta` fault injectors for the fail-closed regression tests. Kept out
// of `impl CorpusStore` so the production type carries no test-only surface.
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod types;

// #7923: single-transaction path rewrite types used by M002/M004.
pub(crate) use self::batch_remove_ops::SelectedRows;
pub use self::change_stamp::ChangeStamp;
pub(crate) use self::change_stamp::{ChangeState, ChangeStep};
pub use self::corpus_ops::{PathRewrite, PathRewriteOutcome};
pub(crate) use self::hash_claim::HashClaim;
#[cfg(test)]
pub(crate) use self::hash_claim::TEST_FAIL_HASH_SAVE;
pub use self::open_failure::CorpusOpenFailure;
pub(crate) use self::open_guard::{open_refused, open_serialized};
pub(crate) use self::reindex_stamp::read_reindexed_unix_at;
pub use self::store_impl::CorpusStore;
// #6171: the KG load gate lives in `core::symbol_graph` and needs the format
// version this crate stamps into `_meta`.
pub(crate) use self::tables::KG_GRAPH_FORMAT_VERSION;
pub use self::types::PersistedKgNode;
