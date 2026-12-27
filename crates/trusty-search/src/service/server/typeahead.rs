//! The `search.typeahead` core.
//!
//! Why: typeahead/autocomplete needs a dedicated method that is (1) fast
//! enough for per-keystroke use in lexical mode (<30 ms, no ONNX call) and
//! (2) richer in blended mode for debounced invocations (semantic + KG).
//! A separate core keeps the main search body uncomplicated.
//! What: [`typeahead_report`] takes `q`, `limit` and `mode`, runs
//! `CodeIndexer::search` with the appropriate `SearchStage`, and maps the
//! results to `TypeaheadHit` slices via the shared `TypeaheadHit::from_chunk`
//! constructor. #9535 deleted the HTTP handler that wrapped it.
//! Test: `typeahead_tests.rs`.

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::core::indexer::{
    typeahead::{TypeaheadHit, TypeaheadMode, TypeaheadResponse},
    SearchQuery, SearchStage,
};
use crate::core::registry::IndexId;

use super::state::SearchAppState;

/// Maximum number of typeahead hits a caller may request.
///
/// Why: autocomplete UIs rarely need more than 10 items; clamping at 25
/// prevents callers from accidentally running a full search through the
/// typeahead endpoint.
/// What: hard upper bound applied after parsing `?limit=`.
/// Test: `typeahead_limit_clamped_to_max`.
pub(super) const MAX_TYPEAHEAD_LIMIT: usize = 25;

/// Default number of typeahead hits returned when `?limit=` is absent.
const DEFAULT_TYPEAHEAD_LIMIT: usize = 6;

/// Parameters for `search.typeahead`.
///
/// What: `q` (required prefix), `limit` (clamped to 1–25, default 6), `mode`
/// (`lexical` default or `blended`).
/// Test: `typeahead_respects_smaller_limit`.
#[derive(Debug, Deserialize)]
pub struct TypeaheadParams {
    /// The prefix to search for. Empty or whitespace → empty response.
    #[serde(default)]
    pub q: String,
    /// Maximum hits to return. Clamped to `[1, MAX_TYPEAHEAD_LIMIT]`.
    pub limit: Option<usize>,
    /// Retrieval mode: `"lexical"` (default) or `"blended"`.
    pub mode: Option<TypeaheadMode>,
}

/// [`TypeaheadResponse`] plus what the word lane could not give (#14194,
/// #14545).
///
/// Why: suggestions without the word lane look like a prefix nothing matches.
/// The flags are not fields of the public struct, which callers can build.
/// What: each flag is in the reply only when it is `true`.
/// `word_lane_degraded`: Tantivy gave no answer, or one with older words.
/// `bm25_lane_degraded`, the name search uses: a lane that needs the in-memory
/// maps was cut short while an evicted corpus is read back (either engine).
/// Test: `every_reply_without_the_word_lane_says_so`,
/// `typeahead_during_a_slow_refill_says_that_it_is_degraded`.
#[derive(Debug, Serialize)]
pub(crate) struct TypeaheadReply {
    #[serde(flatten)]
    response: TypeaheadResponse,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    word_lane_degraded: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    bm25_lane_degraded: bool,
}

impl std::ops::Deref for TypeaheadReply {
    type Target = TypeaheadResponse;

    fn deref(&self) -> &TypeaheadResponse {
        &self.response
    }
}

/// The body `search.typeahead` serves (#6285 slice 3).
///
/// Why: per-keystroke autocomplete needs a sub-30 ms answer in lexical mode
/// (no embedding call); blended mode adds the vector lane for richer
/// suggestions when the client debounces input.
/// What: short-circuits on empty/whitespace `q`, clamps `limit`, calls
/// `CodeIndexer::search` with the lexical stage or, for blended, the unpinned
/// hybrid stage without KG expansion (#13406), and maps chunks to
/// `TypeaheadHit`s. A refusal keeps its status beside its body, because that
/// status is what [`crate::service::rpc::error::rpc_error_from_http`] turns
/// into the JSON-RPC code.
/// Test: `typeahead_over_the_socket_matches_the_http_body`,
/// `an_unknown_index_reports_not_found_on_every_query_method`,
/// `typeahead_unknown_index_returns_404`,
/// `typeahead_on_an_unloaded_handle_never_answers_empty`,
/// `repeating_typeahead_loads_a_parked_index`,
/// `typeahead_blended_keeps_the_hybrid_ranking_and_lexical_tags`.
pub(crate) async fn typeahead_report(
    state: &Arc<SearchAppState>,
    id: &str,
    params: TypeaheadParams,
) -> Result<TypeaheadReply, (StatusCode, serde_json::Value)> {
    let q = params.q.trim();
    if q.is_empty() {
        return Ok(TypeaheadReply {
            response: TypeaheadResponse {
                hits: vec![],
                mode: "lexical".to_string(),
                latency_ms: 0,
            },
            word_lane_degraded: false,
            bm25_lane_degraded: false,
        });
    }

    let limit = params
        .limit
        .unwrap_or(DEFAULT_TYPEAHEAD_LIMIT)
        .clamp(1, MAX_TYPEAHEAD_LIMIT);

    let mode = params.mode.unwrap_or_default();

    let index_id = IndexId::new(id.to_string());
    // #14545: loads a parked index, so a repeated call succeeds.
    let handle = super::index_resolve::index_for_read(state, &index_id).await?;
    // #14528: a real use; an index that was only opened starts watching.
    super::project_open::settle_opened(state, &handle).await;

    // Build the SearchQuery. Lexical mode skips the ONNX embedding call
    // entirely; blended runs the hybrid pipeline.
    // #13406: the semantic stage is now vector-only, so blended runs the
    // unpinned hybrid stage. `expand_graph: false` keeps KG expansion off, as
    // the semantic stage did before #13406.
    let stage = match mode {
        TypeaheadMode::Lexical => Some(SearchStage::Lexical),
        TypeaheadMode::Blended => None,
    };

    let query = SearchQuery {
        text: q.to_owned(),
        top_k: limit,
        expand_graph: false,
        compact: true,
        stage,
        ..SearchQuery::default()
    };

    // Acquire the read lock first, then start the latency timer so `latency_ms`
    // measures search execution time rather than search + lock-acquisition wait
    // (issue #1560 nit 2). Under contention the lock-wait could dominate and
    // mislead callers who use `latency_ms` to budget ONNX / BM25 time.
    let indexer = handle.indexer.read().await;
    let started = std::time::Instant::now();
    let found = indexer.search_with_outcome(&query).await.map_err(|e| {
        tracing::warn!(index_id = %id, err = %e, "typeahead search error");
        // #14545: an unloaded or unreadable corpus is a retryable 503.
        if let Some((status, body)) = super::degraded::corpus_read_failure_from(&e) {
            return (status, body.0);
        }
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            // #14338: the cause names what the caller can do.
            serde_json::json!({ "error": "internal search error", "message": format!("{e:#}") }),
        )
    })?;
    // #14545: read under the search's guard; an empty lane is then not complete.
    let bm25_lane_degraded = indexer.lane_degraded();
    drop(indexer);

    let latency_ms = started.elapsed().as_millis() as u64;
    let mode_str = match mode {
        TypeaheadMode::Lexical => "lexical",
        TypeaheadMode::Blended => "blended",
    };

    let hits: Vec<TypeaheadHit> = found
        .results
        .iter()
        .take(limit)
        .map(|chunk| {
            let source = TypeaheadHit::classify_source(&chunk.match_reason);
            TypeaheadHit::from_chunk(chunk, source)
        })
        .collect();

    tracing::debug!(
        index_id = %id,
        q = %q,
        mode = %mode_str,
        hits = hits.len(),
        latency_ms = latency_ms,
        "typeahead"
    );

    Ok(TypeaheadReply {
        response: TypeaheadResponse {
            hits,
            mode: mode_str.to_owned(),
            latency_ms,
        },
        word_lane_degraded: found.word_lane_degraded,
        bm25_lane_degraded,
    })
}
