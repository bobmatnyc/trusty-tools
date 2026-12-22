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
//! Test: `resident_budget_14094_tests`.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Json;

use super::idle_budget_sweep::{evict_index, never_evict, resident_entries_lrq, EvictReason};
use super::resident_budget::{
    CapacityError, Reservation, Reserve, BYTES_PER_INDEX, CAPACITY_RETRY_AFTER_SECS,
};
use super::state::SearchAppState;
use crate::core::registry::IndexId;

/// Rounds of evict-then-retry before a load is refused as `Full`.
const MAX_ADMIT_ROUNDS: usize = 4;

/// Who is asking for the load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoadAdmission {
    /// A request (query, write, warm): may evict LRQ indexes to make room.
    Request,
    /// An active-set pre-wake: loads only into free budget, evicts nothing.
    Prewake,
}

/// An admitted load: the claim, and the bytes it claimed.
pub(super) struct Admitted {
    pub(super) reservation: Reservation,
    pub(super) needed_bytes: u64,
}

/// The bytes a cold load of `id` is expected to need.
///
/// What: the last charge this process recorded for `id` (exact: the
/// hydrated-ceiling formula over its durable chunk count). Otherwise the
/// on-disk size of its stores plus [`BYTES_PER_INDEX`]: the corpus, vectors
/// and graph a hydrated index holds in heap are loaded from those stores, so
/// their size is the available proxy before the corpus is open. A store that
/// cannot be measured counts as [`BYTES_PER_INDEX`] alone.
/// Test: `pre_load_estimate_prefers_the_last_known_charge`.
pub(super) async fn pre_load_estimate(state: &SearchAppState, id: &IndexId) -> u64 {
    if let Some(known) = state.resident_budget.known_bytes(&id.0) {
        return known;
    }
    let Some(entry) = state.cold_store.get_persisted(id) else {
        return BYTES_PER_INDEX;
    };
    let index_id = id.0.clone();
    let disk = tokio::task::spawn_blocking(move || {
        super::status::index_disk_and_mtime(&index_id, &entry.root_path).0
    })
    .await;
    match disk {
        Ok(bytes) => bytes.unwrap_or(0).saturating_add(BYTES_PER_INDEX),
        Err(e) => {
            tracing::warn!(
                "budget-admit: could not measure '{}' on disk ({e}); estimating the \
                 per-index floor only",
                id.0
            );
            BYTES_PER_INDEX
        }
    }
}

/// Claim budget for a cold load of `id`, evicting LRQ indexes if needed.
///
/// What: `Ok(Some(_))` holds a reservation the caller must keep until the
/// load ends and then commit; `Ok(None)` means another load of the same id
/// holds one (the caller then waits on that load's gate). Every refusal is an
/// `Err`, so a caller written with `?` cannot load over the budget.
/// Test: `two_simultaneous_loads_over_budget_admit_one_and_refuse_the_other`,
/// `admission_evicts_the_least_recently_queried_index_to_fit`,
/// `an_index_larger_than_the_budget_is_refused_as_too_large`,
/// `a_prewake_never_evicts_to_fit`.
pub(super) async fn admit_cold_load(
    state: &Arc<SearchAppState>,
    id: &IndexId,
    mode: LoadAdmission,
) -> Result<Option<Admitted>, CapacityError> {
    let budget = Arc::clone(&state.resident_budget);
    let Some(budget_bytes) = budget.budget_bytes() else {
        return Ok(None);
    };
    let needed = pre_load_estimate(state, id).await;
    for _ in 0..MAX_ADMIT_ROUNDS {
        match budget.try_reserve(&id.0, needed) {
            Reserve::Admitted(reservation) => {
                return Ok(Some(Admitted {
                    reservation,
                    needed_bytes: needed,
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
                if mode == LoadAdmission::Prewake || evict_for(state, id, deficit).await == 0 {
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

/// Evict LRQ resident indexes other than `target` until `deficit` bytes are
/// released; answers the charged bytes actually released.
async fn evict_for(state: &Arc<SearchAppState>, target: &IndexId, deficit: u64) -> u64 {
    let mut freed = 0u64;
    for entry in resident_entries_lrq(state) {
        if freed >= deficit {
            break;
        }
        if entry.id == target.0 || never_evict(state, &IndexId::new(entry.id.clone())).is_some() {
            continue;
        }
        let Some(charge) = state.resident_budget.charged_bytes(&entry.id) else {
            continue;
        };
        if evict_index(state, entry, EvictReason::BudgetAdmission, None).await {
            freed = freed.saturating_add(charge);
        }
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
