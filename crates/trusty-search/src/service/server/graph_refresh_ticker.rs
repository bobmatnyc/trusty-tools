//! The deferred symbol-graph rebuild ticker (#8959, #9179).
//!
//! Why: `index_file`, `remove_file` and the excluded-path purge mark an
//! index's symbol graph stale instead of rebuilding the whole graph per call.
//! Something has to run the rebuild those writes owe.
//! What: once a second, visit each resident index whose graph is stale and run
//! `CodeIndexer::refresh_symbol_graph_if_due`, which rebuilds once the index
//! has been quiet for `GRAPH_REFRESH_QUIET` or stale for
//! `GRAPH_REFRESH_MAX_WAIT`. The rebuild persists to redb, so it runs under
//! the #3049 teardown read guard, like every other write. A tick that rebuilt
//! trims the heap afterwards, at most once per `GRAPH_REFRESH_MAX_WAIT`
//! (#10159).
//! Test: `graph_refresh_tick_rebuilds_a_stale_index_once`,
//! `only_a_tick_that_rebuilt_trims_the_heap`,
//! `post_rebuild_trim_is_limited_to_once_per_window`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::state::SearchAppState;
use crate::core::indexer::graph_refresh::{GRAPH_REFRESH_MAX_WAIT, GRAPH_REFRESH_QUIET};
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, StageStatus};

/// How often the ticker looks for a stale graph.
const TICK: Duration = Duration::from_secs(1);

/// Spawn the graph-refresh ticker; it stops when the daemon drops its state.
pub(super) fn spawn_graph_refresh_ticker(state: Arc<SearchAppState>) {
    let weak = Arc::downgrade(&state);
    drop(state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_trim: Option<Instant> = None;
        loop {
            interval.tick().await;
            let Some(state) = weak.upgrade() else {
                break;
            };
            let rebuilt =
                run_graph_refresh_tick(&state, GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT).await;
            drop(state);
            // #10159: a rebuild frees its snapshot and old graph; hand the pages
            // back, but at most once per window: malloc_trim(0) on a multi-GB
            // heap can stall allocating threads.
            if rebuilt > 0 {
                let now = Instant::now();
                if post_rebuild_trim_due(last_trim, now, GRAPH_REFRESH_MAX_WAIT) {
                    last_trim = Some(now);
                    trim_heap_after_rebuild(rebuilt).await;
                } else {
                    tracing::debug!(
                        "graph-refresh: post-rebuild heap trim skipped (rate limit, #10159)"
                    );
                }
            }
        }
    });
}

/// One ticker pass. Returns how many indexes it rebuilt.
///
/// Why: split from the spawn loop so a test drives one pass with a zero
/// debounce instead of waiting on the real clock.
/// What: skips an index whose indexer lock is held for writing (a reindex
/// commit; the next tick retries) or whose graph is fresh, then takes the
/// teardown read guard and the indexer read lock and refreshes if due.
/// Test: `graph_refresh_tick_rebuilds_a_stale_index_once`.
pub(super) async fn run_graph_refresh_tick(
    state: &SearchAppState,
    quiet: Duration,
    max_wait: Duration,
) -> usize {
    let mut rebuilt = 0;
    for id in state.registry.list() {
        let Some(handle) = state.registry.get(&id) else {
            continue;
        };
        let due = handle
            .indexer
            .try_read()
            .is_ok_and(|indexer| indexer.symbol_graph_is_stale() || indexer.symbol_graph_lost());
        if !due {
            continue;
        }
        let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&id).await;
        let indexer = handle.indexer.read().await;
        let restored = restore_lost_graph(&handle, &indexer).await;
        if indexer.refresh_symbol_graph_if_due(quiet, max_wait).await || restored {
            rebuilt += 1;
        }
    }
    rebuilt
}

/// Load a graph a failed corpus load lost, and mark its stage ready (#5917).
///
/// What: [`CodeIndexer::restore_lost_symbol_graph`], then moves a graph stage
/// the failed load left `Pending` to `Ready` when the graph holds nodes.
/// Test: `a_graph_search_is_refused_until_the_lost_graph_is_loaded`.
pub(super) async fn restore_lost_graph(handle: &IndexHandle, indexer: &CodeIndexer) -> bool {
    if !indexer.restore_lost_symbol_graph().await {
        return false;
    }
    if indexer.snapshot_symbol_graph().await.node_count() > 0 {
        let mut stages = handle.stages.write().await;
        if stages.graph.status == StageStatus::Pending {
            stages.graph.status = StageStatus::Ready;
        }
    }
    true
}

/// Whether a rebuild tick at `now` may trim the heap (#10159).
///
/// Why: `malloc_trim(0)` on a multi-GB glibc heap can stall allocating
/// threads, and a rebuild tick can recur every second.
/// What: true for the first trim (`last_trim` is `None`) and once `window`
/// has elapsed since the last one; false inside the window.
/// Test: `post_rebuild_trim_is_limited_to_once_per_window`.
pub(super) fn post_rebuild_trim_due(
    last_trim: Option<Instant>,
    now: Instant,
    window: Duration,
) -> bool {
    last_trim.is_none_or(|last| now.saturating_duration_since(last) >= window)
}

/// Return the heap a deferred rebuild freed to the OS (#10159).
///
/// Why: a full rebuild clones the corpus snapshot and builds the new graph
/// beside the old one. glibc keeps the freed pages, so RSS grew with the
/// rebuild count; `trim_heap` ran only after idle eviction or a pressure sweep.
/// What: a no-op when nothing rebuilt. Otherwise runs `trim_heap` on the
/// blocking pool, as the idle-eviction sweep does, samples RSS just before
/// and after it in the same closure, and logs both at info. A failed blocking
/// task is logged at warn and the ticker goes on. Returns whether it trimmed.
/// Test: `only_a_tick_that_rebuilt_trims_the_heap`.
pub(super) async fn trim_heap_after_rebuild(rebuilt: usize) -> bool {
    if rebuilt == 0 {
        return false;
    }
    let sampled = tokio::task::spawn_blocking(|| {
        let before = crate::core::memguard::current_rss_mb();
        crate::core::memguard::trim_heap();
        (before, crate::core::memguard::current_rss_mb())
    })
    .await;
    match sampled {
        Ok((rss_before, rss_after)) => {
            tracing::info!(
                rebuilt,
                rss_before_mb = rss_before,
                rss_after_mb = rss_after,
                "graph-refresh: heap trimmed after deferred rebuild (#10159)"
            );
            true
        }
        Err(e) => {
            tracing::warn!("graph-refresh: heap trim task failed ({e}); ticker continues (#10159)");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::RwLock;

    use super::{post_rebuild_trim_due, run_graph_refresh_tick, trim_heap_after_rebuild};
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use crate::service::server::state::SearchAppState;

    /// #8959: the ticker runs the rebuild a write deferred, once, and a
    /// second pass finds nothing to do. Fails with the ticker's refresh call
    /// removed: the graph stays empty after `index_file`.
    #[tokio::test]
    async fn graph_refresh_tick_rebuilds_a_stale_index_once() {
        let indexer = CodeIndexer::new("graph-refresh-tick", "/tmp/graph-refresh-tick");
        indexer
            .index_file("src/lib.rs", "fn callee() {}\nfn caller() { callee(); }\n")
            .await
            .expect("index_file");
        assert!(indexer.symbol_graph_is_stale(), "the write is deferred");
        assert_eq!(indexer.snapshot_symbol_graph().await.node_count(), 0);

        let registry = IndexRegistry::new();
        let indexer = Arc::new(RwLock::new(indexer));
        registry.register(IndexHandle::bare(
            IndexId::new("graph-refresh-tick"),
            Arc::clone(&indexer),
            "/tmp/graph-refresh-tick".into(),
        ));
        let state = SearchAppState::new(registry);

        let first = run_graph_refresh_tick(&state, Duration::ZERO, Duration::MAX).await;
        assert_eq!(first, 1, "one stale index, one rebuild");
        let idx = indexer.read().await;
        assert!(!idx.symbol_graph_is_stale());
        assert!(
            idx.snapshot_symbol_graph().await.node_count() >= 2,
            "the deferred rebuild installed caller and callee"
        );
        drop(idx);

        let second = run_graph_refresh_tick(&state, Duration::ZERO, Duration::MAX).await;
        assert_eq!(second, 0, "a fresh graph is not rebuilt again");
    }

    /// #10159: a tick that rebuilt trims the heap; an idle tick does not.
    #[tokio::test]
    async fn only_a_tick_that_rebuilt_trims_the_heap() {
        assert!(!trim_heap_after_rebuild(0).await, "nothing rebuilt");
        assert!(trim_heap_after_rebuild(1).await, "a rebuild is trimmed");
    }

    /// #10159: the first rebuild trims, one inside the window does not, one
    /// at or after the window does. Fails with the limit removed (the second
    /// case would be true).
    #[test]
    fn post_rebuild_trim_is_limited_to_once_per_window() {
        let window = Duration::from_secs(60);
        let t0 = std::time::Instant::now();
        assert!(
            post_rebuild_trim_due(None, t0, window),
            "first rebuild trims"
        );
        let at = |s| t0 + Duration::from_secs(s);
        assert!(!post_rebuild_trim_due(Some(t0), at(1), window));
        assert!(!post_rebuild_trim_due(Some(t0), at(59), window));
        assert!(post_rebuild_trim_due(Some(t0), at(60), window));
        assert!(post_rebuild_trim_due(Some(t0), at(61), window));
    }
}
