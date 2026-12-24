//! Admission of a cold load against the resident byte budget (#14094 C2).
//!
//! Why: without admission, a query against a cold index loaded it whatever
//! the daemon already held, and the budget would be enforced only after the
//! fact. Admission claims the bytes BEFORE the load, evicting
//! least-recently-queried indexes to make room, and refuses with a retryable
//! capacity error when no room can be made, so a load never lands over the
//! cap.
//! What: [`admit_cold_load`] estimates the load ([`pre_load_estimate`]), then
//! loops on [`super::resident_budget::ResidentBudget::try_reserve`]: admitted
//! returns the reservation; a deficit evicts LRQ victims
//! ([`super::idle_budget_sweep::evict_index`]) and retries; nothing evictable
//! is `CapacityError::Full`. A pre-wake ([`LoadAdmission::Prewake`]) never
//! evicts: a pin is not a query. [`capacity_response`] renders the error as
//! the retryable `503 index_capacity` both transports carry.
//! [`admit_at_register`] re-checks every restore at its measured size just
//! before the registry insert, so a low estimate never lands over the cap.
//! Test: `resident_budget_14094_tests`.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Json;

use super::idle_budget_sweep::{
    drop_stale_charges, evict_detached, evict_index, held_summary, never_evict, refresh_charges,
    resident_entries_lrq, EvictReason,
};
use super::resident_budget::{
    estimate_resident_bytes, CapacityError, Fit, Reservation, Reserve, BYTES_PER_INDEX,
    CAPACITY_RETRY_AFTER_SECS,
};
use super::state::SearchAppState;
use crate::core::registry::IndexId;
use crate::service::persistence::PersistedIndex;

/// Rounds of evict-then-retry before a load is refused as `Full`.
const MAX_ADMIT_ROUNDS: usize = 4;

/// Bound on the on-disk size walk of a never-charged index.
///
/// Why (#14094 review): the walk is a recursive `stat` of the index stores;
/// on a stalled volume it never returns, and admission must not hang on it.
const DISK_MEASURE_TIMEOUT: Duration = Duration::from_secs(5);

/// Who is asking for the load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadAdmission {
    /// A request (query, write, warm): may evict LRQ indexes to make room.
    Request,
    /// A pre-wake or background recovery: loads only into free budget,
    /// evicts nothing.
    Prewake,
}

/// An admitted load's claim on budget bytes; dropping it releases them.
pub(crate) struct Admitted {
    // #14094: held only for its `Drop`, which releases the reservation.
    _reservation: Reservation,
}

/// The bytes a cold load of `id` is expected to need.
///
/// What: [`measure_entry`] over the cold store's entry for `id`, or
/// [`BYTES_PER_INDEX`] when `id` has none.
/// Test: `pre_load_estimate_prefers_the_last_known_charge`,
/// `pre_load_estimate_uses_the_persisted_chunk_count`.
pub(super) async fn pre_load_estimate(state: &SearchAppState, id: &IndexId) -> u64 {
    if let Some(known) = state.resident_budget.known_bytes(&id.0) {
        return known;
    }
    match state.cold_store.get_persisted(id) {
        Some(entry) => measure_entry(state, &entry).await,
        None => BYTES_PER_INDEX,
    }
}

/// The charge `entry` is expected to need when loaded.
///
/// What, in order (#14094 review, one measure): the last charge this process
/// saw; else the charge formula over the persisted `resident_chunks`; else,
/// for an index never charged anywhere, its on-disk store size plus
/// [`BYTES_PER_INDEX`], walked under [`DISK_MEASURE_TIMEOUT`]. A walk that
/// fails or times out counts [`BYTES_PER_INDEX`] alone. The answer is cached
/// as the id's known estimate; [`admit_at_register`] re-measures the load.
/// Test: `pre_load_estimate_uses_the_persisted_chunk_count`.
pub(super) async fn measure_entry(state: &SearchAppState, entry: &PersistedIndex) -> u64 {
    let budget = &state.resident_budget;
    if let Some(known) = budget.known_bytes(&entry.id) {
        return known;
    }
    if let Some(chunks) = entry.resident_chunks {
        let bytes = estimate_resident_bytes(chunks);
        budget.note_known(&entry.id, bytes);
        return bytes;
    }
    let (index_id, root) = (entry.id.clone(), entry.root_path.clone());
    let walk = tokio::task::spawn_blocking(move || {
        super::status::index_disk_and_mtime(&index_id, &root).0
    });
    let bytes = match tokio::time::timeout(DISK_MEASURE_TIMEOUT, walk).await {
        Ok(Ok(disk)) => disk.unwrap_or(0).saturating_add(BYTES_PER_INDEX),
        Ok(Err(e)) => {
            tracing::warn!(
                "budget-admit: could not measure '{}' on disk ({e}); estimating the \
                 per-index floor only",
                entry.id
            );
            BYTES_PER_INDEX
        }
        Err(_) => {
            tracing::warn!(
                "budget-admit: measuring '{}' on disk took over {}s; estimating the \
                 per-index floor only",
                entry.id,
                DISK_MEASURE_TIMEOUT.as_secs()
            );
            BYTES_PER_INDEX
        }
    };
    budget.note_known(&entry.id, bytes);
    bytes
}

/// Claim budget for a cold load of `id`, evicting LRQ indexes if needed.
///
/// What: first re-syncs the ledger with the registry ([`refresh_charges`]):
/// every resident index is charged, including ones loaded with no admission
/// (warm boot, create, timeout recovery), and charges of ids no longer
/// resident are dropped. `Ok(Some(_))` holds a reservation the caller must
/// keep until the load ends and then commit; `Ok(None)` means another load of
/// the same id holds one (the caller then waits on that load's gate). Every
/// refusal is an `Err`, so a caller written with `?` cannot load over the
/// budget.
/// Test: `two_simultaneous_loads_over_budget_admit_one_and_refuse_the_other`,
/// `admission_evicts_the_least_recently_queried_index_to_fit`,
/// `an_index_larger_than_the_budget_is_refused_as_too_large`,
/// `a_prewake_never_evicts_to_fit`,
/// `a_warm_booted_set_over_budget_then_a_cold_load_never_overshoots`.
pub(crate) async fn admit_cold_load(
    state: &Arc<SearchAppState>,
    id: &IndexId,
    mode: LoadAdmission,
) -> Result<Option<Admitted>, CapacityError> {
    let budget = Arc::clone(&state.resident_budget);
    let Some(budget_bytes) = budget.budget_bytes() else {
        return Ok(None);
    };
    // #14094 review: charge uncharged residents before deciding.
    refresh_charges(state, &registry_entries()).await;
    // #14094 N1: a refusal from an earlier, orphaned restore is stale now.
    budget.take_refusal(&id.0);
    let needed = pre_load_estimate(state, id).await;
    for _ in 0..MAX_ADMIT_ROUNDS {
        drop_stale_charges(state);
        match budget.try_reserve(&id.0, needed) {
            Reserve::Admitted(reservation) => {
                // #14094 N1: the registration check may evict for a request.
                if mode == LoadAdmission::Request {
                    budget.allow_evict(&id.0);
                }
                return Ok(Some(Admitted {
                    _reservation: reservation,
                }));
            }
            Reserve::Shared => return Ok(None),
            Reserve::TooLarge => {
                return Err(CapacityError::TooLarge {
                    index_id: id.0.clone(),
                    needed_bytes: needed,
                    budget_bytes,
                });
            }
            Reserve::Deficit(deficit) => {
                if mode == LoadAdmission::Prewake
                    || evict_for(state, Some(state), id, deficit).await == 0
                {
                    break;
                }
            }
        }
    }
    Err(CapacityError::Full {
        index_id: id.0.clone(),
        needed_bytes: needed,
        available_bytes: budget.available(),
        budget_bytes,
    })
}

/// Charge a restored index at its measured size, before it is registered.
///
/// Why (#14094 N1): the pre-load estimate can be low, and a restore that
/// outlives its caller's wait (or a recovery's deadline) registers with no
/// caller left to check it. Every restore path calls this just before its
/// registry insert: the lazy restore (requests, pre-wakes, timeout recovery)
/// and the eager warm-boot restore, whose eager cut measured from disk or a
/// stale count. So an over-budget load is never resident.
/// What: the charge formula over `chunks`, committed under one lock
/// ([`super::resident_budget::ResidentBudget::commit_at_register`]). A
/// deficit evicts LRQ indexes only while a request's reservation still holds
/// leave to evict; a lazy restore that outlives its caller keeps that
/// reservation until it ends, so it may evict too. A pre-wake, a timeout
/// recovery or a warm-boot restore fits only into free budget. A refusal is
/// recorded for the next caller of `id` (`take_refusal`) and returned; the
/// caller must not register. Evictions run inline: no restore path runs on a
/// request's own future.
/// Test: `a_restore_over_the_budget_is_never_registered`,
/// `a_restore_that_outlasts_its_wait_is_never_resident_over_the_budget`,
/// `an_eager_warm_boot_index_over_the_free_budget_stays_cold`.
pub async fn admit_at_register(
    state: &SearchAppState,
    id: &IndexId,
    chunks: u64,
) -> Result<(), CapacityError> {
    let budget = Arc::clone(&state.resident_budget);
    let bytes = estimate_resident_bytes(chunks);
    budget.note_known(&id.0, bytes);
    let may_evict = budget.may_evict(&id.0);
    let mut over = Fit::Deficit(0);
    for _ in 0..MAX_ADMIT_ROUNDS {
        drop_stale_charges(state);
        over = budget.commit_at_register(&id.0, bytes);
        match over {
            Fit::Committed => return Ok(()),
            Fit::TooLarge => break,
            Fit::Deficit(deficit) => {
                if !may_evict || evict_for(state, None, id, deficit).await == 0 {
                    break;
                }
            }
        }
    }
    let budget_bytes = budget.budget_bytes().unwrap_or(0);
    let err = match over {
        Fit::TooLarge => CapacityError::TooLarge {
            index_id: id.0.clone(),
            needed_bytes: bytes,
            budget_bytes,
        },
        Fit::Deficit(_) | Fit::Committed => CapacityError::Full {
            index_id: id.0.clone(),
            needed_bytes: bytes,
            available_bytes: budget.available(),
            budget_bytes,
        },
    };
    budget.note_refusal(&id.0, err.clone());
    Err(err)
}

/// The eager warm-boot set, cut to what fits the budget (#14094 review).
///
/// Why: warm-boot loads its eager set with no admission, so a set larger
/// than the budget overshot it from the first second.
/// What: walks `eager` in order, keeping each entry whose [`measure_entry`]
/// fits the bytes still free; the rest go to the second list, which the
/// caller registers cold (lazy-loaded through admission on first query).
/// With the budget off, everything stays eager.
/// Test: `warm_boot_defers_the_eager_entries_over_the_budget`.
pub async fn gate_eager_on_budget(
    state: &SearchAppState,
    eager: Vec<PersistedIndex>,
) -> (Vec<PersistedIndex>, Vec<PersistedIndex>) {
    let Some(budget_bytes) = state.resident_budget.budget_bytes() else {
        return (eager, Vec::new());
    };
    let sizes = futures::future::join_all(eager.iter().map(|e| measure_entry(state, e))).await;
    let mut used = 0u64;
    let (mut keep, mut defer) = (Vec::new(), Vec::new());
    for (entry, bytes) in eager.into_iter().zip(sizes) {
        if used.saturating_add(bytes) <= budget_bytes {
            used = used.saturating_add(bytes);
            keep.push(entry);
        } else {
            defer.push(entry);
        }
    }
    if !defer.is_empty() {
        tracing::info!(
            deferred = defer.len(),
            budget_bytes,
            "warm-boot: deferring eager indexes that do not fit the resident byte budget \
             (#14094); they lazy-load through admission"
        );
    }
    (keep, defer)
}

/// `indexes.toml`, or empty (warned) when it cannot be read.
fn registry_entries() -> Vec<PersistedIndex> {
    crate::service::persistence::load_index_registry().unwrap_or_else(|e| {
        tracing::warn!("budget-admit: could not read indexes.toml: {e}");
        Vec::new()
    })
}

/// Evict LRQ resident indexes other than `target` until `deficit` bytes are
/// released; answers the charged bytes actually released.
///
/// What: with `detach`, each eviction runs on its own task
/// ([`evict_detached`]), so a request dropped mid-eviction cannot leave a
/// half-done park behind. Without it (a restore, already detached from any
/// request) the eviction runs inline.
async fn evict_for(
    state: &SearchAppState,
    detach: Option<&Arc<SearchAppState>>,
    target: &IndexId,
    deficit: u64,
) -> u64 {
    let mut freed = 0u64;
    for entry in resident_entries_lrq(state) {
        if freed >= deficit {
            break;
        }
        if entry.id == target.0 || never_evict(state, &entry).is_some() {
            continue;
        }
        let Some(charge) = state.resident_budget.charged_bytes(&entry.id) else {
            continue;
        };
        let parked = match detach {
            Some(arc) => evict_detached(arc, entry, EvictReason::BudgetAdmission, None).await,
            None => evict_index(state, entry, EvictReason::BudgetAdmission, None).await,
        };
        if parked {
            freed = freed.saturating_add(charge);
        }
    }
    // #14094: name what the load could not unload; the caller may refuse it.
    if freed < deficit {
        tracing::warn!(
            index_id = %target.0,
            deficit_bytes = deficit,
            freed_bytes = freed,
            held = %held_summary(state),
            "budget-admit: could not free the bytes this load needs; an index with queued \
             or running embedding, a reindex, an in-flight query or a config pin is never \
             unloaded"
        );
    }
    if freed > 0 {
        super::idle_budget_sweep::purge_allocator_then_sample("budget-admit", None);
    }
    freed
}

/// The retryable `503 index_capacity` body for a capacity refusal.
///
/// What: `retryable: true` with `retry_after_secs`, so the socket maps it to
/// the retryable `CODE_UNAVAILABLE` and carries the body as `data`.
/// `reason` is `too_large` or `budget_full`.
/// Test: `capacity_error_renders_a_retryable_503`.
pub(super) fn capacity_response(err: &CapacityError) -> (StatusCode, Json<serde_json::Value>) {
    let (index_id, reason, needed, budget) = match err {
        CapacityError::TooLarge {
            index_id,
            needed_bytes,
            budget_bytes,
        } => (index_id, "too_large", needed_bytes, budget_bytes),
        CapacityError::Full {
            index_id,
            needed_bytes,
            budget_bytes,
            ..
        } => (index_id, "budget_full", needed_bytes, budget_bytes),
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_capacity",
            "reason": reason,
            "index_id": index_id,
            "retryable": true,
            "retry_after_secs": CAPACITY_RETRY_AFTER_SECS,
            "needed_bytes": needed,
            "budget_bytes": budget,
            "message": err.to_string(),
        })),
    )
}
