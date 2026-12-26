//! `POST /indexes` on an id that is already registered: resident, parked
//! cold, or mid-restore (#13265).
//!
//! Why: the create checked only the live registry. For a cold-parked id, or
//! one whose restore was in flight, it built a second indexer that raced the
//! lazy load for the single redb open. Split out of `indexes`, which sits at
//! the 500-SLOC cap; the resident answer moved here with it so the create can
//! give it twice (before and after the parked check).
//! What: [`parked_answer`] and [`registered_answer`].
//! Test: `parked_create_13265_tests`, `tests_same_id_root_mismatch`.

use crate::core::registry::{IndexHandle, IndexId};

use super::create_layout::Refusal;
use super::helpers::{identifies_same_root, root_path_mismatch_response};
use super::router::CreateIndexRequest;
use super::state::SearchAppState;

/// The create's answer for an id that is registered but not resident.
///
/// Why (#13265): see the module doc. The caller reads this BEFORE the live
/// registry: a restore registers its handle before it reaps the cold entry,
/// so either the cold entry or the live handle is always visible.
/// What: `created: false` only for a pending, not-failed cold entry at the
/// same root, and only when the request asks for no registration option the
/// live answer would check (see [`asks_for_registration_options`]); with one,
/// the `503 index_not_resident` refusal (`retryable`, `restore_via`), so the
/// option is checked once the index is loaded, never dropped. A restore in
/// flight with no cold entry has no root to compare, so it answers the
/// retryable `503 index_loading`. `None` (today's path) for a failed id, a
/// cold entry at another root (the #3993 reap), or an id in neither store.
/// `is_failed` is read after the cold entry, so a restore failing between
/// the reads takes today's path. Reads in-memory maps only; writes nothing:
/// no `register`, `mark_loaded_if` or `purge`.
/// Test: `create_on_a_parked_id_answers_created_false_and_opens_no_second_indexer`,
/// `create_with_an_option_on_a_parked_id_is_refused_retryably_not_dropped`,
/// `create_while_a_restore_is_in_flight_answers_retryable_loading`,
/// `create_at_another_root_while_a_restore_is_in_flight_never_answers_created_false`,
/// `create_over_a_cold_entry_at_another_root_still_reaps_it`,
/// `create_over_a_failed_cold_entry_still_registers`.
pub(super) fn parked_answer(
    state: &SearchAppState,
    id: &IndexId,
    req: &CreateIndexRequest,
) -> Option<Result<serde_json::Value, Refusal>> {
    let Some(parked_root) = state.cold_store.pending_root(id) else {
        // #13265: a restore with no cold entry cannot be checked against this
        // root, and may still fail; never claim the id exists.
        if state.cold_store.is_restore_in_flight(id) && !state.cold_store.is_failed(id) {
            let retry = crate::service::lazy_loader::cold_reload_timeout().as_secs();
            let (status, body) = super::index_resolve::index_loading_response(
                id,
                retry,
                super::index_resolve::RESTORE_RUNNING,
            );
            return Some(Err((status, body.0)));
        }
        return None;
    };
    // #13265: re-read after the cold entry; a failed id keeps the re-create path.
    if !identifies_same_root(&parked_root, &req.root_path) || state.cold_store.is_failed(id) {
        return None;
    }
    if asks_for_registration_options(req) {
        // #13265: refused, never dropped; a search loads it, then the live
        // answer checks the options against the real registration.
        let (status, body) = super::degraded::residency_miss_response(&state.cold_store, id);
        return Some(Err((status, body.0)));
    }
    tracing::info!(
        "create_index: '{}' is registered and parked at {} — answering created:false \
         without opening a second indexer (#13265)",
        id,
        parked_root.display(),
    );
    Some(Ok(serde_json::json!({
        "id": id.0,
        "created": false,
        "reason": "already exists",
        "parked": true,
        // Lossy for a non-UTF-8 path, as the resident answer is (#5827).
        "root_path": parked_root.display().to_string(),
    })))
}

/// Does `req` carry an option [`registered_answer`] checks against the index?
///
/// What: `colocated: false` (#8147), any `roots` (#7434), a size cap
/// (#11655) or `extra_extensions` (#12936).
/// Test: `create_with_an_option_on_a_parked_id_is_refused_retryably_not_dropped`.
fn asks_for_registration_options(req: &CreateIndexRequest) -> bool {
    req.colocated == Some(false)
        || req.roots.as_ref().is_some_and(|r| !r.is_empty())
        || req.source_file_max_bytes.is_some()
        || req.office_file_max_bytes.is_some()
        || req.extra_extensions.as_ref().is_some_and(|e| !e.is_empty())
}

/// The answer for an id that already has a live handle.
///
/// Why: an index identifies one tree, so a request naming a different root is
/// refused rather than silently joined to the old one; the same root is an
/// idempotent `created: false`.
/// What: `409` root mismatch (#2336, #3993), the #8147 layout and #7434 roots
/// refusals, else `{id, created: false, reason, root_path}` plus the #11655,
/// #12936 and #12587 notes. Moved from `create_index_report` (#13265).
/// Test: `create_index_same_id_different_root_is_refused`,
/// `create_index_same_id_same_root_still_reports_already_exists`.
pub(super) async fn registered_answer(
    req: &CreateIndexRequest,
    registered: &IndexHandle,
) -> Result<serde_json::Value, (axum::http::StatusCode, serde_json::Value)> {
    let id = IndexId::new(req.id.clone());
    let registered_root = registered.root_path.clone();
    if !identifies_same_root(&registered_root, &req.root_path) {
        tracing::warn!(
            "create_index: refusing to re-register '{}' at {} — that id already \
             identifies the tree at {}",
            req.id,
            req.root_path.display(),
            registered_root.display(),
        );
        return Err(root_path_mismatch_response(
            &id,
            &registered_root,
            &req.root_path,
        ));
    }
    // #8147: `colocated: false` never silently joins a colocated index.
    super::create_layout::refuse_layout_change(req, Some(registered)).await?;
    // #7434: `roots` the index does not hold are refused, never dropped.
    super::indexes_roots::refuse_unapplied_roots(req, registered)?;
    let mut body = serde_json::json!({
        "id": req.id,
        "created": false,
        "reason": "already exists",
        // Reported so the caller can verify which tree it was joined to
        // rather than inferring success from a 2xx alone. Lossy for the
        // same reason as `root_path_mismatch_response` — serializing a raw
        // `Path` through `json!` panics on a non-UTF-8 path (#5827).
        "root_path": registered_root.display().to_string(),
    });
    // #11655: caps apply at registration; say so when these were ignored.
    super::create_size_caps::report_unapplied(req, registered, &mut body);
    // #12936: so do the extra extensions.
    super::create_extra_extensions::report_unapplied(req, registered, &mut body);
    // #12587: Full Disk Access is named only for an external root.
    crate::service::warm_boot::fda::attach_notice(&registered_root, &mut body);
    Ok(body)
}
