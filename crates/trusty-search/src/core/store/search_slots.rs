//! usearch search slots, shared by queries and the live-graph sweep (#14095).
//!
//! Why: every usearch search and add holds one slot of a pool fixed by the
//! last reserve. A call that finds the pool empty fails with the pool's mutex
//! still locked, so every later search of that index blocks. usearch's own
//! `reserve(n)` sizes the pool to the CPU count, which the end-of-build sweep
//! and the queries running beside it can exceed together.
//! What: the pool holds [`query_slots`] + [`SWEEP_SLOTS`] slots. [`reserve`] is
//! the only way this store reserves; `load` and `view` keep the pool size when
//! they succeed, and [`restore`] puts it back when they fail.
//! [`SearchSlots`] admits at most [`query_slots`] queries (filtered ones
//! included) and one sweep to a store's graph, whatever the daemon's request
//! limit is; further queries wait for a slot. A query's traversal keeps its
//! slot to its end, also when the caller gave up (#10193). Adds to the live
//! graph hold its write lock, so they never overlap a search. A graph being
//! rebuilt is private to at most [`SWEEP_SLOTS`] threads.
//! Test: `super::repair_races_14095_tests`, `super::tests_10193`.

use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Result};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use usearch::Index;

/// Most threads of one sweep, and of one rebuild.
pub(super) const SWEEP_SLOTS: usize = 8;

/// Most queries inside one graph at a time: one per CPU, at least 8. Read
/// once, so every pool and every [`SearchSlots`] agree on it.
pub(super) fn query_slots() -> usize {
    static SLOTS: OnceLock<usize> = OnceLock::new();
    *SLOTS.get_or_init(|| {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .max(8)
    })
}

/// Reserve room for `capacity` vectors and the whole slot pool.
/// Precondition: nothing else uses `index`, as for usearch's own `reserve`.
/// Test: `super::repair_races_14095_tests::the_search_slots_survive_every_graph_change`.
pub(super) fn reserve(index: &Index, capacity: usize) -> Result<()> {
    index
        .reserve_capacity_and_threads(capacity, query_slots() + SWEEP_SLOTS)
        .map_err(|e| anyhow!("usearch reserve of {capacity} vectors failed: {e}"))
}

/// Put the slot pool back after a failed `view` or `load`.
///
/// Why: usearch empties the graph and the pool before it opens or reads the
/// file, so a failure leaves no slot and the next search blocks the index.
/// What: a no-op while `index` still holds vectors. A failure logs an ERROR.
/// Test: `super::repair_races_14095_tests::the_search_slots_survive_every_graph_change`.
pub(super) fn restore(index: &Index) {
    if index.size() > 0 {
        return;
    }
    if let Err(e) = reserve(index, 1) {
        tracing::error!("usearch: an emptied index has no search slots ({e:#}) (#14095)");
    }
}

/// Admission to the search slots of one store's graph.
/// Test: `super::repair_races_14095_tests::a_sweep_and_a_raised_query_load_fit_the_search_slots`.
pub(super) struct SearchSlots {
    queries: Arc<Semaphore>,
    sweep: Arc<Semaphore>,
}

impl SearchSlots {
    pub(super) fn new() -> Self {
        Self {
            queries: Arc::new(Semaphore::new(query_slots())),
            sweep: Arc::new(Semaphore::new(1)),
        }
    }

    /// One query's slot. Take it before any store lock. Owned, so the blocking
    /// traversal keeps it to its end when the query is dropped (#10193).
    /// Test: `super::tests_10193::abandoned_traversals_never_exceed_the_search_slots`.
    pub(super) async fn query(&self) -> Result<OwnedSemaphorePermit> {
        Arc::clone(&self.queries)
            .acquire_owned()
            .await
            .map_err(|e| anyhow!("search slots closed: {e}"))
    }

    /// The sweep's slots. Owned, so the blocking task keeps them when the
    /// repair that started it is cancelled and another one begins.
    pub(super) async fn sweep(&self) -> Result<OwnedSemaphorePermit> {
        Arc::clone(&self.sweep)
            .acquire_owned()
            .await
            .map_err(|e| anyhow!("sweep slots closed: {e}"))
    }
}
