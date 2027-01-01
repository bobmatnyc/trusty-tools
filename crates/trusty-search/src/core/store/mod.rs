//! Vector store module — HNSW-backed ANN store behind an async trait.
//!
//! Why: provides a seam between the code-indexer pipeline and the concrete
//! usearch HNSW implementation so tests can swap in mock backends without
//! touching production call sites.
//! What: re-exports `VectorHit`, `VectorStore` (trait), and `UsearchStore`
//! (the primary concrete impl).
//! Test: see `tests` submodule for async unit tests.

// #14345: exact vector search on an index small enough to scan.
mod exact_search;
#[cfg(test)]
mod exact_small_14345_tests;
// #9414: the search beam and query floor, scaled with index size.
mod hnsw_tuning;
// #12108: the cold vector-lane split the search log reports.
pub(crate) mod path_match;
pub(crate) mod search_split;
// #14095: queries and the live-graph sweep share usearch's search slots.
mod search_slots;
// #2936: reaps staging files a SIGKILLed process left behind. Its own file so
// `usearch_store.rs` stays under the 500-SLOC production cap.
mod staging_reap;
#[cfg(test)]
mod tests;
// #2936: staging-file reaping and the abort-race guarantee against a real save.
mod snapshot_publish;
#[cfg(test)]
mod snapshot_tests;
// #14484: checks a snapshot file before usearch maps it.
mod snapshot_view;
#[cfg(test)]
mod tests_2936;
// #14484: a snapshot that cannot be opened leaves descriptor 0 alone.
#[cfg(all(test, unix))]
mod fd0_14484_tests;
#[cfg(test)]
mod tests_9414;
// #9450: survivors of heavy remove churn stay reachable.
#[cfg(test)]
mod clustered_vectors;
#[cfg(test)]
mod tests_9450;
// #9450 fix round: writes during a compaction, queued callers, crash safety.
#[cfg(test)]
mod compact_9450_tests;
// #9450: the post-rebuild reachability sweep, with forced strandings.
#[cfg(test)]
mod relink_9450_tests;
// #11891: the re-link warnings name the index's snapshot path.
#[cfg(test)]
mod relink_warn_11891_tests;
// #11891: duplicate ties read as reachable; real strands still re-link.
#[cfg(test)]
mod relink_dup_11891_tests;
// #12235: f16 near-duplicate ties read as reachable; real strands still re-link.
#[cfg(test)]
mod relink_near_dup_12235_tests;
#[cfg(test)]
mod tests_close_8232;
// #8778: a rewrite that collapses ids leaves no orphan vector.
#[cfg(test)]
mod tests_rewrite_8778;
mod types;
// #8167/#8232: releasing the snapshot mapping when its index is deleted.
mod usearch_close;
// #9450: graph compaction after remove churn, and the one-time load heal.
mod usearch_compact;
// #9450: the vector copy a compaction builds from, so writers never wait
// for the build.
mod usearch_compact_snapshot;
// #6826: the whole view↔heap demotion state machine (the #2164 clean-store
// demote and the write-cooldown demote), in its own file so
// `usearch_store.rs` stays under the 500-SLOC production cap.
mod usearch_demote;
mod usearch_impl;
// #10301: drops sidecar entries the graph lacks when a snapshot loads.
mod usearch_reconcile;
// Issue #4707: snapshot-adoption recovery for the #1711 guard. Kept in its own
// file so `usearch_store.rs` stays under the 500-SLOC production cap.
mod usearch_recover;
// #14095: end-of-build repair of the live graph.
#[cfg(test)]
mod build_repair_14095_tests;
// #14095: a sweep beside full query load, and writes during the last sweep.
#[cfg(test)]
mod repair_races_14095_tests;
// #14338: queries after a failed open emptied the graph.
#[cfg(test)]
mod lost_graph_14338_tests;
mod usearch_build_repair;
// #9450: reachability sweep after a parallel rebuild.
mod usearch_relink;
// #6822: the in-place scalar-precision backfill. Its own file so
// `usearch_store.rs` stays under the 500-SLOC production cap.
mod usearch_requant;
mod usearch_store;
// #10303: tombstones for copy-free removal from a view-mode index.
#[cfg(test)]
mod tombstones_10303_tests;
mod usearch_tombstones;

pub use self::types::{
    relative_key, CompactMode, CompactReport, DemoteStats, ReindexProbe, RequantizeReport,
    StagedSwapOutcome, VectorHit, VectorStore,
};
pub use self::usearch_store::UsearchStore;
pub use self::usearch_tombstones::{tombstones_path, TombstoneError};
