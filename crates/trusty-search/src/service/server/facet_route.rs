//! Resolve a declared semantic lane to the facet of the same repo that holds
//! its vectors (#5069).
//!
//! Why: #5060 registers every `tm` session worktree `skip_vector`, and #5068
//! turned a pinned `stage: semantic` against such an index into a permanent
//! `503`. #5579 then registered the repo's base checkout with the vector lane
//! on — but nothing sent the query there, so semantic search was unreachable
//! from any worktree even once the vectors existed.
//!
//! What: on that refusal only, find the sibling index carrying the same
//! `PersistedIndex::repo_identity` whose vector lane can actually answer, and
//! hand it back so `search_report` runs the caller's own query against it.
//!
//! Scope, deliberately narrow. This resolves WHERE a lane the caller DECLARED
//! runs; it never substitutes one lane for another, and it never fires for an
//! undeclared query — an unpinned search still degrades to lexical exactly as
//! before. That is the line ADR-0046 draws between resolving a request and
//! inferring what the caller meant, and it is why cross-repo routing is
//! refused outright: `repo_identity` is the whole reason the base checkout is
//! a facet of the caller's repo rather than an unrelated index.
//!
//! Test: `pinned_semantic_on_a_worktree_routes_to_the_base_facet`,
//! `semantic_routing_does_not_cross_repo_identities`,
//! `an_unpinned_query_is_not_routed_to_the_base_facet`.

use std::sync::Arc;

use crate::core::registry::{IndexHandle, IndexId};
use crate::service::persistence::PersistedIndex;

use super::state::SearchAppState;

/// How many sibling facets to probe before giving up.
///
/// A repo has one vector-carrying facet in the shape #5579 registers, so this
/// bounds a pathological registry (many facets, all unloadable) rather than a
/// real one — each probe can drive a cold load.
const MAX_FACET_CANDIDATES: usize = 4;

/// The persisted registry, honouring the test override; `None` if unreadable.
pub(super) fn registry_entries(state: &SearchAppState) -> Option<Vec<PersistedIndex>> {
    match &state.registry_path_override {
        Some(path) => crate::service::persistence::load_index_registry_at(path),
        None => crate::service::persistence::load_index_registry(),
    }
    .ok()
}

/// The siblings of `requested` built with vectors, in probe order: by id, at
/// most [`MAX_FACET_CANDIDATES`]. Empty without a stored repo identity.
/// Test: `pinned_semantic_on_a_worktree_routes_to_the_base_facet`,
/// `semantic_routing_does_not_cross_repo_identities`.
fn facet_candidates(entries: &[PersistedIndex], requested: &IndexId) -> Vec<IndexId> {
    let Some(identity) = entries
        .iter()
        .find(|e| e.id == requested.0)
        .and_then(|e| e.repo_identity.as_deref())
    else {
        return Vec::new();
    };
    let mut ids: Vec<IndexId> = entries
        .iter()
        .filter(|e| {
            e.id != requested.0 && !e.skip_vector && e.repo_identity.as_deref() == Some(identity)
        })
        .map(|e| IndexId::new(e.id.clone()))
        .collect();
    ids.sort_by(|a, b| a.0.cmp(&b.0));
    ids.truncate(MAX_FACET_CANDIDATES);
    ids
}

/// The sibling a semantic query on `pin` would use, found without loading
/// anything (#14194).
///
/// Why: a session warm readies what will be searched, so it follows the
/// routing rule of [`resolve_semantic_facet`]; but that function loads each
/// candidate it probes, past the warm's limits.
/// What: `None` when `pin` has vectors. Otherwise the first candidate that is
/// resident and can answer, or is cold-parked and not refused by a failed
/// restore or a deliberate park.
/// Test: `a_vectorless_pin_warms_its_sibling_and_no_third_index`,
/// `a_pin_with_vectors_warms_no_sibling`.
pub(super) async fn sibling_to_warm(state: &Arc<SearchAppState>, pin: &IndexId) -> Option<IndexId> {
    let entries = registry_entries(state)?;
    let has_vectors = match state.registry.get(pin) {
        // Stage and flags only: a busy pin's indexer lock is not waited on.
        Some(handle) => {
            let stages = handle.stages.read().await.clone();
            super::degraded::vector_lane_unavailable(&pin.0, &handle, &stages).is_none()
        }
        None => entries
            .iter()
            .find(|e| e.id == pin.0)
            .is_some_and(|e| !e.skip_vector && !e.lexical_only),
    };
    if has_vectors {
        return None;
    }
    for id in facet_candidates(&entries, pin) {
        if super::project_park::parked_refusal(state, &id.0)
            .await
            .is_some()
        {
            continue;
        }
        let usable = match state.registry.get(&id) {
            Some(handle) => can_answer(&id, &handle).await,
            None => state.cold_store.contains(&id) && !state.cold_store.is_failed(&id),
        };
        if usable {
            return Some(id);
        }
    }
    None
}

/// Does resident `handle` have a readable corpus and a ready vector lane?
async fn can_answer(id: &IndexId, handle: &Arc<IndexHandle>) -> bool {
    // #4087: a facet whose durable corpus failed to open holds no chunks,
    // so routing to it would answer with an empty result set instead of the
    // refusal the caller can act on.
    if super::degraded::corpus_failure_response(&id.0, handle)
        .await
        .is_some()
    {
        return false;
    }
    let stages = handle.stages.read().await.clone();
    super::degraded::vector_lane_unavailable(&id.0, handle, &stages).is_none()
}

/// Find the facet of `requested`'s repo that can serve a semantic query.
///
/// Why: see the module doc. Called only after
/// [`super::degraded::vector_lane_unavailable`] has already refused the
/// requested index, so the cost here is paid on an error path, never on a
/// query the target could answer itself.
/// What: reads the persisted registry (honouring
/// [`SearchAppState::registry_path_override`], so tests need no env mutation),
/// takes `requested`'s `repo_identity`, and returns the first sibling — by id,
/// for determinism — that shares it, was built with the vector component
/// enabled, loads, has a readable corpus, and whose vector lane is Ready.
/// `None` when the requested index has no stored identity, when no sibling
/// qualifies, or when the registry cannot be read: every one of those leaves
/// the caller's original `503` intact.
/// Test: `pinned_semantic_on_a_worktree_routes_to_the_base_facet`,
/// `semantic_routing_does_not_cross_repo_identities`.
pub(super) async fn resolve_semantic_facet(
    state: &Arc<SearchAppState>,
    requested: &IndexId,
) -> Option<(IndexId, Arc<IndexHandle>)> {
    let entries = registry_entries(state)?;
    for id in facet_candidates(&entries, requested) {
        let Ok(handle) = super::index_resolve::resolve_or_load_index(state, &id).await else {
            continue;
        };
        if can_answer(&id, &handle).await {
            return Some((id, handle));
        }
    }
    None
}
