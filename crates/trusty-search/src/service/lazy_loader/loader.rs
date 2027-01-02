//! `get_or_load_index` — hot-path resolver with lazy cold-index loading (#993).
//!
//! Why: all per-index HTTP handlers need to resolve an `IndexHandle`. With
//! selective warm-boot, the handle may not be in the hot `IndexRegistry` yet.
//! This module implements the full load-on-demand flow without exposing the
//! double-checked-lock details to callers.
//! What: one async function (`get_or_load_index`) and one error type
//! (`LazyLoadError`). Generic over the restore function so tests inject fakes.
//!
//! PR #1103 TOCTOU fix: between the `entries.get(id)` cold-check (step 2) and
//! `loading_gate(id)` (step 3), a concurrent `mark_loaded` can remove the entry
//! from the cold store so `loading_gate` returns `None`. The previous code
//! returned `LazyLoadError::NotFound` in that case — a spurious 404 for an
//! index that just became hot. The fix: when `loading_gate` returns `None`,
//! re-check the hot registry; if the index is now there, return it (the
//! concurrent load raced us and won).
//!
//! Test: `get_or_load_index_*` in the parent module's `tests` block;
//!       `get_or_load_index_gate_none_but_index_just_became_hot` for the race path.

use std::sync::Arc;
use std::time::Duration;

use crate::core::registry::{IndexId, IndexRegistry};
use crate::service::persistence::PersistedIndex;
use crate::service::warm_boot::BoundedRestoreOutcome;

use super::store::ColdIndexStore;

/// Look up an index from the hot registry, loading it lazily if it is cold.
///
/// Why (issue #993): all per-index HTTP handlers need to resolve a handle.
/// With lazy warm-boot, the handle may not be in the hot registry yet. This
/// helper implements the full load-on-demand flow: (1) hot fast-path via
/// `registry.get(id)`; (2) cold check — `NotFound` if absent from both stores;
/// (3) acquire per-index loading gate; if gate returns `None` (concurrent
/// `mark_loaded` raced us), re-check hot registry and return it or `NotFound`;
/// (4a) re-check hot registry after gate acquired; (4b) re-check `is_failed`
/// after gate acquired — if a concurrent thread just called `mark_failed(id)`,
/// short-circuit with `RestoreFailed` instead of calling `restore_fn` a second
/// time for the same first-failure event (TOCTOU fix, issue #1125); (5) load
/// via `restore_fn(entry)` inside `tokio::time::timeout`; (6) `mark_loaded(id)`;
/// (7) return `Err(LazyLoadError::Loading)` on timeout for `503 index_loading`.
///
/// #12810: `restore_fn` returns anything `Into<LazyRestoreOutcome>`; a
/// `StillRunning` outcome is `Loading` and never marks the id failed.
///
/// Issue #1106: when `restore_fn` reports `Failed` (a panic), call `cold_store.mark_failed(id)` to evict the entry from
/// `entries` (so `indexes_lazy` decreases and `contains()` returns `false`)
/// and return `LazyLoadError::RestoreFailed` instead of re-returning `Loading`.
/// Subsequent calls for the same id go through the search handler's residency
/// check, which since #5061 tests `is_failed` BEFORE `contains` and reports
/// `503 index_restore_failed` with `retryable: false`. The 404 this paragraph
/// used to describe — "acceptable — the index exists in the registry sense but
/// cannot be served" — is no longer what any endpoint returns for a failed
/// entry; a 404 now means absent from every store. Both paths that produce
/// `RestoreFailed` guarantee `is_failed(id)`, which is what lets the handler
/// route this variant through the shared residency builder.
///
/// What: generic over the restore function so tests can inject a fake restore.
///
/// Test: `get_or_load_index_hot_path`, `get_or_load_index_loads_cold_index`,
/// `get_or_load_index_returns_loading_on_timeout`,
/// `get_or_load_index_gate_none_but_index_just_became_hot`,
/// `get_or_load_index_restore_false_marks_failed`,
/// `get_or_load_index_gate_recheck_is_failed_short_circuits`,
/// `still_running_restore_is_loading_never_ok_nor_failed`.
pub async fn get_or_load_index<F, Fut>(
    id: &IndexId,
    registry: &IndexRegistry,
    cold_store: &ColdIndexStore,
    timeout: Duration,
    restore_fn: F,
) -> Result<Arc<crate::core::registry::IndexHandle>, LazyLoadError>
where
    F: FnOnce(PersistedIndex) -> Fut,
    Fut: std::future::Future,
    Fut::Output: Into<LazyRestoreOutcome>,
{
    get_or_load_index_with_gate_wait(
        id,
        registry,
        cold_store,
        timeout,
        GateWait::Unbounded,
        restore_fn,
    )
    .await
}

/// How the loading-gate wait relates to `timeout` (#13392).
///
/// Why: a caller with a query deadline must not wait on the gate past it.
/// What: `Unbounded` waits for the gate, then gives the restore the whole
/// `timeout` (writes, reloads). `SharesTimeout` makes the gate wait and the
/// restore share one `timeout`, so the call answers `Loading` within it.
/// Test: `query_behind_a_gate_holding_write_answers_loading_not_timeout_13392`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateWait {
    /// Wait for the gate however long its holder takes.
    Unbounded,
    /// The gate wait counts against `timeout`.
    SharesTimeout,
}

/// [`get_or_load_index`] with an explicit [`GateWait`] policy (#13392).
///
/// What: on `SharesTimeout`, a gate not acquired within `timeout` answers
/// `Loading` without calling `restore_fn`; once acquired, the restore gets
/// the time the gate wait left.
/// Test: `query_behind_a_gate_holding_write_answers_loading_not_timeout_13392`.
pub async fn get_or_load_index_with_gate_wait<F, Fut>(
    id: &IndexId,
    registry: &IndexRegistry,
    cold_store: &ColdIndexStore,
    timeout: Duration,
    gate_wait: GateWait,
    restore_fn: F,
) -> Result<Arc<crate::core::registry::IndexHandle>, LazyLoadError>
where
    F: FnOnce(PersistedIndex) -> Fut,
    Fut: std::future::Future,
    Fut::Output: Into<LazyRestoreOutcome>,
{
    // 1. Hot fast-path.
    if let Some(handle) = registry.get(id) {
        return Ok(handle);
    }

    // 2. Cold check: if not in cold store either, it's a genuine 404.
    let entry = match cold_store.get_persisted(id) {
        Some(e) => e,
        None => return Err(LazyLoadError::NotFound),
    };

    // 3. Acquire loading gate (prevent double-load).
    //
    // PR #1103 TOCTOU: between step 2 and here, a concurrent `mark_loaded(id)`
    // may have removed the entry from the cold store, so `loading_gate` returns
    // `None`. That means the index just became hot — re-check the registry
    // before returning NotFound.
    let gate = match cold_store.loading_gate(id) {
        Some(g) => g,
        None => {
            // The cold entry vanished: a concurrent load raced us and won.
            // If the index is now in the hot registry, return it. Only if it
            // is absent from both places is this a genuine NotFound.
            return registry.get(id).ok_or(LazyLoadError::NotFound);
        }
    };
    // #13392: a query's gate wait counts against its timeout. Dropping the
    // `lock()` future on expiry leaves the queue; no guard, no load started.
    let gate_started = tokio::time::Instant::now();
    let _guard = match gate_wait {
        GateWait::Unbounded => gate.lock().await,
        GateWait::SharesTimeout => match tokio::time::timeout(timeout, gate.lock()).await {
            Ok(guard) => guard,
            Err(_elapsed) => {
                tracing::warn!(
                    "lazy-load: index '{}' loading gate still held after {:.1}s — \
                     returning 503 index_loading (issue #13392)",
                    id.0,
                    timeout.as_secs_f32()
                );
                return Err(LazyLoadError::Loading {
                    retry_after_secs: timeout.as_secs(),
                });
            }
        },
    };

    // 4a. Re-check hot registry after acquiring the gate.
    if let Some(handle) = registry.get(id) {
        return Ok(handle);
    }

    // 4b. Re-check failed set after acquiring the gate.
    //
    // TOCTOU fix (issue #1125): between step 2 (cold-store lookup) and here,
    // a concurrent thread may have been inside `restore_fn`, had it return
    // `false`, and called `mark_failed(id)`. That thread now holds the gate
    // before us (step 3 serializes them), and by the time we acquire it the
    // entry has already been moved to `failed_entries`. Without this re-check
    // we would call `restore_fn` a second time for the same first-failure
    // event — potentially hitting a blocked volume or deleted root_path twice.
    // Mirroring the hot-registry re-check in step 4a, we short-circuit here.
    if cold_store.is_failed(id) {
        return Err(LazyLoadError::RestoreFailed);
    }

    // 5. Load with timeout. #13392: a shared budget gives the restore only
    // what the gate wait left. A zero wait still polls the restore once, as a
    // zero `timeout` always has, so a short deadline still starts the load.
    let restore_wait = match gate_wait {
        GateWait::Unbounded => timeout,
        GateWait::SharesTimeout => timeout.saturating_sub(gate_started.elapsed()),
    };
    tracing::info!(
        "lazy-load: index '{}' not yet warm-booted — loading on demand (issue #993)",
        id.0
    );
    let outcome = match tokio::time::timeout(restore_wait, restore_fn(entry)).await {
        Ok(outcome) => outcome.into(),
        Err(_elapsed) => {
            tracing::warn!(
                "lazy-load: index '{}' timed out after {:.0}s — returning 503 (issue #993)",
                id.0,
                timeout.as_secs_f32()
            );
            return Err(LazyLoadError::Loading {
                retry_after_secs: timeout.as_secs(),
            });
        }
    };

    // #12810: a restore still running past its deadline is slow, not broken.
    // Only `Failed` may latch the permanent mark; the cold entry stays and the
    // detached restore registers the index when it finishes.
    if outcome == LazyRestoreOutcome::StillRunning {
        tracing::warn!(
            "lazy-load: index '{}' restore is still running past its deadline — \
             returning 503 index_loading, not marking it failed (issue #12810)",
            id.0
        );
        return Err(LazyLoadError::Loading {
            retry_after_secs: timeout.as_secs(),
        });
    }
    if outcome == LazyRestoreOutcome::Failed {
        // Issue #1106: evict the entry from the cold store immediately so that
        // (a) `indexes_lazy` decreases and stays honest, (b) subsequent queries
        // skip the expensive restore path, and (c) the health metric correctly
        // reflects this as a failed index rather than a pending one.
        //
        // Policy: failure is permanent for the daemon's lifetime — the operator
        // must restart the daemon or re-register the index to retry. This avoids
        // unbounded restore storms caused by a blocked volume or missing root_path.
        cold_store.mark_failed(id);
        tracing::warn!(
            "lazy-load: index '{}' restore returned false (blocked volume, \
             missing root_path, or panic) — marking permanently failed and \
             returning 503 (issue #1106)",
            id.0
        );
        return Err(LazyLoadError::RestoreFailed);
    }

    // 6. Mark loaded ONLY when the restore actually registered a handle.
    //
    // #4253: `mark_loaded` used to run unconditionally, and the handle lookup
    // that followed mapped its own miss to `NotFound`. `restore_index_on_demand`
    // has several arms that return WITHOUT registering anything and without
    // reporting failure — the loudest being a corpus open that lost a race
    // (`DatabaseAlreadyOpen`) during a ~20 s cold-start open. Those arms leave
    // `restore_fn` reporting `Completed`, so the old code evicted the cold entry
    // for an index that was never loaded. `contains()` then returned false, the
    // search handler answered 404, and nothing ever put the entry back: one
    // client retry against a slow cold open permanently deregistered a live
    // index with no self-heal. Registration is the only evidence a restore
    // succeeded; consult it before consuming the entry.
    //
    // Failing to `Loading` (not `NotFound`) is what makes this recoverable: the
    // cold entry survives, the caller gets a retryable 503, and the next query
    // re-enters the restore path once the competing open has released the file.
    match registry.get(id) {
        Some(handle) => {
            cold_store.mark_loaded(id);
            Ok(handle)
        }
        // #4253 review HIGH-2: a restore arm that judged the failure PERMANENT
        // marks the entry failed on its way out (deleted root, indexer build
        // failure). Honour that verdict — reporting `Loading` for it would
        // promise a retry that can never succeed and would re-enter the
        // expensive restore path on every query.
        None if cold_store.is_failed(id) => Err(LazyLoadError::RestoreFailed),
        // #13752: a delete removed the entry during this load, so no retry can
        // succeed. Asked again, as in step 3: a registration removes it too.
        None if !cold_store.contains(id) => registry.get(id).ok_or(LazyLoadError::NotFound),
        None => {
            tracing::warn!(
                "lazy-load: index '{}' restore reported success but registered no \
                 handle and did not mark the entry failed — treating as transient \
                 (corpus-open contention); keeping the cold entry so a retry can \
                 recover it, and returning 503 (issue #4253)",
                id.0
            );
            Err(LazyLoadError::Loading {
                retry_after_secs: timeout.as_secs(),
            })
        }
    }
}

/// What a lazy `restore_fn` reports to [`get_or_load_index`] (#12810).
///
/// Why: a bare `bool` folded "the deadline expired while the restore still
/// runs" into "the restore failed", and the latter is permanent. The detached
/// restore then registered the index while the id stayed marked failed.
/// What: `Finished` (the restore returned; the registry says whether it
/// registered), `StillRunning` (deadline expired or another restore of the id
/// is running — retryable `Loading`), `Failed` (permanent: `mark_failed`).
/// Test: `restore_outlasting_the_deadline_answers_loading_then_serves`,
/// `still_running_restore_is_loading_never_ok_nor_failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LazyRestoreOutcome {
    /// The restore returned within its deadline.
    Finished,
    /// The restore is still running (detached past its deadline, or another
    /// caller's restore of the same id).
    StillRunning,
    /// The restore failed for a reason no retry fixes (a panic).
    Failed,
}

/// `true` is `Finished` and `false` is `Failed`, the pre-#12810 contract.
impl From<bool> for LazyRestoreOutcome {
    fn from(finished: bool) -> Self {
        if finished {
            Self::Finished
        } else {
            Self::Failed
        }
    }
}

/// `TimedOut` is `StillRunning`: the blocking task is detached, not cancelled.
impl From<BoundedRestoreOutcome> for LazyRestoreOutcome {
    fn from(outcome: BoundedRestoreOutcome) -> Self {
        match outcome {
            BoundedRestoreOutcome::Completed => Self::Finished,
            BoundedRestoreOutcome::TimedOut => Self::StillRunning,
            BoundedRestoreOutcome::Panicked => Self::Failed,
        }
    }
}

/// Error returned by [`get_or_load_index`].
///
/// Why: callers need to distinguish a genuine 404 (unknown id) from a
/// transient 503 (cold index still loading / timed out) and a permanent 503
/// (cold index restore failed — issue #1106).
/// What: three variants — `NotFound` (emit 404), `Loading` (emit 503 with
/// `retry_after_secs` — transient), and `RestoreFailed` (emit 503 — permanent,
/// `restore_fn` returned `false`; operator must restart or re-register).
/// Test: variant-level assertions in `get_or_load_index_*` tests.
#[derive(Debug)]
pub enum LazyLoadError {
    /// The index id is not in the hot registry, not in the cold store, and not
    /// in the failed-entries set. Genuine unknown index — emit 404.
    NotFound,
    /// The index was found in the cold store but timed out before loading.
    /// Transient: the caller may retry after `retry_after_secs`.
    Loading { retry_after_secs: u64 },
    /// The index was found in the cold store but `restore_fn` returned `false`
    /// (blocked volume, deleted root_path, or panic — issue #1106).
    /// Permanent for the daemon's lifetime: the operator must restart the
    /// daemon or re-register the index. The cold store entry has already been
    /// moved to `failed_entries` so this variant is returned on subsequent
    /// calls without re-attempting the restore.
    RestoreFailed,
}
