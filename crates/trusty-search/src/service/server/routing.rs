//! Fan-out routing strategy and code-similarity search handler.
//!
//! Why: Routing-mode logic (All / TopN / Threshold) determines which indexes
//! receive a `POST /search` fan-out; separating it from the handler body
//! keeps `search.rs` focused on per-request dispatch.
//! What: `RoutingMode` enum + `compute_context_weights` helper +
//! `SearchSimilarRequest` + `search_similar_report`.
//! Test: `routing_mode_all_preserves_every_index_with_weights` and siblings.
use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::Arc;

use crate::core::registry::IndexId;

use super::search_global::GlobalSearchRequest;
use super::state::SearchAppState;

#[derive(Debug, Clone, Copy)]
pub(super) enum RoutingMode {
    /// Search every index; multiply each lane's RRF scores by the index's
    /// context cosine similarity (indexes with no context use 1.0).
    All,
    /// Search only the top-N indexes by cosine similarity. Weights are not
    /// applied to lane scores (selection already encodes relevance).
    TopN(usize),
    /// Search only indexes whose cosine similarity ≥ threshold. Weights are
    /// not applied to lane scores.
    Threshold(f32),
}

impl RoutingMode {
    pub(super) const DEFAULT_TOP_N: usize = 3;
    const DEFAULT_THRESHOLD: f32 = 0.3;

    pub(super) fn from_request(req: &GlobalSearchRequest) -> Self {
        match req.routing.as_deref() {
            Some("top_n") => Self::TopN(req.routing_n.unwrap_or(Self::DEFAULT_TOP_N).max(1)),
            Some("threshold") => {
                Self::Threshold(req.routing_threshold.unwrap_or(Self::DEFAULT_THRESHOLD))
            }
            // "all" or anything else (or absent) defaults to All.
            _ => Self::All,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::TopN(_) => "top_n",
            Self::Threshold(_) => "threshold",
        }
    }

    /// Filter `index_ids` according to the strategy and return the active
    /// id list plus the per-id weight map the lane builder will consult.
    ///
    /// - `All`: every id is active; weight = its cosine similarity.
    /// - `TopN`: top N by cosine similarity; weight = 1.0 for selected ids.
    /// - `Threshold`: cosine ≥ threshold; weight = 1.0 for selected ids.
    pub(super) fn apply(
        self,
        index_ids: &[IndexId],
        weights: &std::collections::HashMap<IndexId, f32>,
    ) -> (Vec<IndexId>, std::collections::HashMap<IndexId, f32>) {
        match self {
            Self::All => {
                let active: Vec<IndexId> = index_ids.to_vec();
                let map: std::collections::HashMap<IndexId, f32> = index_ids
                    .iter()
                    .map(|id| (id.clone(), weights.get(id).copied().unwrap_or(1.0)))
                    .collect();
                (active, map)
            }
            Self::TopN(n) => {
                let mut ranked: Vec<(&IndexId, f32)> = index_ids
                    .iter()
                    .map(|id| (id, weights.get(id).copied().unwrap_or(1.0)))
                    .collect();
                ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let active: Vec<IndexId> =
                    ranked.iter().take(n).map(|(id, _)| (*id).clone()).collect();
                let map: std::collections::HashMap<IndexId, f32> =
                    active.iter().map(|id| (id.clone(), 1.0)).collect();
                (active, map)
            }
            Self::Threshold(t) => {
                let active: Vec<IndexId> = index_ids
                    .iter()
                    .filter(|id| weights.get(id).copied().unwrap_or(1.0) >= t)
                    .cloned()
                    .collect();
                let map: std::collections::HashMap<IndexId, f32> =
                    active.iter().map(|id| (id.clone(), 1.0)).collect();
                (active, map)
            }
        }
    }
}

/// Compute cosine similarity between the query embedding and every index's
/// stored `context_embedding` (issue #112).
///
/// Why: the fan-out router needs a single relevance score per index. Indexes
/// without a context embedding (no recognised metadata, embedder unavailable
/// during last reindex) default to a neutral 1.0 so they participate
/// normally — the absence of a fingerprint is not a relevance signal.
/// What: returns a `HashMap<IndexId, f32>` where every id in `index_ids` has
/// an entry; the value is either `cosine_similarity(query, context)` or
/// `1.0` for indexes with no context. `query_embedding` is the fan-out's one
/// embed (#9027 — this function used to embed the text itself, and every
/// per-index search embedded it again); `None` (no embedder, or the embed
/// failed) falls back to 1.0 across the board so the global search keeps
/// working as a plain fan-out.
/// Test: `routing_mode_all_preserves_every_index_with_weights`,
/// `global_search_embeds_the_query_once_for_every_index`.
pub(super) async fn compute_context_weights(
    registry: &crate::core::registry::IndexRegistry,
    index_ids: &[IndexId],
    query_embedding: Option<&[f32]>,
) -> std::collections::HashMap<IndexId, f32> {
    use crate::core::mmr::cosine_similarity;

    let mut out = std::collections::HashMap::with_capacity(index_ids.len());
    let Some(q) = query_embedding else {
        // Couldn't embed at all — fall back to neutral weights everywhere.
        for id in index_ids {
            out.insert(id.clone(), 1.0);
        }
        return out;
    };

    for id in index_ids {
        let Some(handle) = registry.get(id) else {
            out.insert(id.clone(), 1.0);
            continue;
        };
        let ctx_guard = handle.context_embedding.read().await;
        let weight = match ctx_guard.as_ref() {
            Some(ctx) if ctx.len() == q.len() => cosine_similarity(q, ctx).max(0.0),
            _ => 1.0,
        };
        out.insert(id.clone(), weight);
    }
    out
}

/// Body for `POST /indexes/:id/search_similar`.
///
/// Why: code-to-code similarity (issue #31). The caller knows the *file +
/// optional function name* of the chunk they want to find neighbours of, not
/// its synthetic chunk id.
#[derive(Deserialize)]
pub struct SearchSimilarRequest {
    pub file: String,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default = "default_similar_top_k")]
    pub top_k: usize,
}

fn default_similar_top_k() -> usize {
    10
}

/// The body `POST /indexes/{id}/search_similar` serves, without the transport
/// (#6285 slice 3).
///
/// Why: `search.similar` answers the same question over the socket. One body is
/// what stops the two transports resolving a different seed chunk, or one
/// re-embedding on a cache miss while the other 404s.
/// What: the retired HTTP handler's whole former body, with each bare
/// `StatusCode` refusal given the wording that says WHICH of the four misses it
/// was — an unknown index, an unknown seed, an index with no embedder, or a
/// failed embed. The socket carries that wording. #10664: a vector-blocked
/// index answers [`vector_lane_blocked`] before any embed or HNSW read.
/// Test: `search_similar_over_the_socket_matches_the_http_body`,
/// `an_unknown_index_reports_not_found_on_every_query_method`,
/// `search_similar_refuses_a_vector_blocked_index`,
/// `similar_on_an_unloaded_handle_never_answers_no_seed_chunk`,
/// `similar_during_a_slow_refill_is_retryable`,
/// `repeating_similar_loads_a_parked_index`.
pub(crate) async fn search_similar_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: SearchSimilarRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    /// One refusal, as `(status, body)`.
    fn refuse(status: StatusCode, error: &str) -> (StatusCode, serde_json::Value) {
        (status, serde_json::json!({ "error": error }))
    }
    /// The retryable `503` of an unreadable corpus, else a `500` (#14545).
    fn unreadable(e: &anyhow::Error, otherwise: &str) -> (StatusCode, serde_json::Value) {
        match super::degraded::corpus_read_failure_from(e) {
            Some((status, body)) => (status, body.0),
            None => refuse(StatusCode::INTERNAL_SERVER_ERROR, otherwise),
        }
    }

    let index_id = IndexId::new(id.to_string());
    // #14545: loads a parked index, so a repeated call succeeds.
    let handle = super::index_resolve::index_for_read(state, &index_id).await?;
    // #14528: a real use; an index that was only opened starts watching.
    super::project_open::settle_opened(state, &handle).await;
    let started = std::time::Instant::now();
    let indexer = handle.indexer.read().await;
    // #10664: a blocked index's HNSW holds another embedder's vectors; refuse
    // before any seed embed or vector search.
    if indexer.vector_gate.is_blocked() {
        return Err(vector_lane_blocked(
            id,
            &indexer.vector_gate,
            "search_similar",
        ));
    }
    // #14545: while the chunk map is not the whole corpus this is a retryable
    // 503; the seed would look unknown.
    let seed = indexer
        .seed_chunk(&req.file, req.function.as_deref())
        .await
        .map_err(|e| {
            unreadable(
                &e,
                "internal search error: the seed chunk could not be read",
            )
        })?
        .ok_or_else(|| {
            refuse(
                StatusCode::NOT_FOUND,
                &format!("no seed chunk for file '{}' in index '{id}'", req.file),
            )
        })?;
    // Issue #484: the LRU embedding cache misses for skip_kg=true indexes
    // (entries are only written at reindex time and are evicted under memory
    // pressure).  When the cache misses, fetch the chunk's text and re-embed
    // it so search_similar works on any index regardless of KG mode.
    let chunk_id = seed.id;
    let embedding = if let Some(cached) = indexer.get_embedding(&chunk_id) {
        cached
    } else {
        indexer
            .embed_text(&seed.content)
            .await
            .map_err(|e| {
                tracing::warn!(index_id = %id, error = %e, "search_similar: seed embed failed");
                refuse(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal search error: could not embed the seed chunk",
                )
            })?
            // BM25-only: no embedder wired.
            .ok_or_else(|| {
                refuse(
                    StatusCode::NOT_FOUND,
                    &format!("index '{id}' has no embedder, so it has no similar-code lane"),
                )
            })?
    };
    let results = indexer
        .similar_by_embedding(&embedding, req.top_k, Some(&chunk_id))
        .await
        .map_err(|e| {
            tracing::warn!(index_id = %id, error = %e, "search_similar: neighbour lookup failed");
            // #14338: the cause names what the caller can do.
            unreadable(
                &e,
                &format!("internal search error: the vector lane could not be queried: {e:#}"),
            )
        })?;
    let latency_ms = started.elapsed().as_millis() as u64;
    Ok(serde_json::json!({
        "results": results,
        "seed_chunk_id": chunk_id,
        "latency_ms": latency_ms,
    }))
}

/// The 503 a vector-only lane answers for an embedder-mismatched index (#10664).
///
/// Why: the similar-code lane and the semantic stage (#13406) are vector-only,
/// so a blocked index has nothing they can answer from until the automatic
/// rebuild re-enables the lane.
/// What: `{error: "vector_lane_blocked", message, retryable, vector_lane,
/// vector_lane_block}`; `retryable` is `false` once the rebuild has failed.
/// `surface` names the refused query in `message`.
/// Test: `search_similar_refuses_a_vector_blocked_index`,
/// `search_semantic_refuses_a_vector_blocked_index`.
pub(super) fn vector_lane_blocked(
    id: &str,
    gate: &crate::core::indexer::vector_gate::VectorGate,
    surface: &str,
) -> (StatusCode, serde_json::Value) {
    let (lane, block) = gate.status_json();
    // #10664: a failed rebuild never retries, so the refusal will not clear.
    let retryable = block["rebuild"] != "rebuild_failed";
    let body = serde_json::json!({
        "error": "vector_lane_blocked",
        "message": format!(
            "index '{id}' was embedded by another model or dimension; its vector lane \
             is off until the automatic rebuild finishes, so {surface} cannot answer"
        ),
        "retryable": retryable,
        "vector_lane": lane,
        "vector_lane_block": block,
    });
    (StatusCode::SERVICE_UNAVAILABLE, body)
}
