//! Global (cross-project) fan-out search handler (`POST /search`).
//!
//! Why: extracted from `search.rs` to keep both files under the 500-line cap
//! (issue #993 added ~82 lines to `search.rs`; the global handler is an
//! independent concern with no shared state with the per-index path).
//! What: `GlobalSearchRequest` and `global_search_report`. Per-index search
//! lives in `search.rs`; routing helpers live in `routing.rs`.
//! Test: `test_global_search_fans_out_and_merges` in `server.rs#tests`.
use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::Arc;

use crate::core::{classifier::QueryClassifier, indexer::SearchQuery, registry::IndexId};

use super::routing::{compute_context_weights, RoutingMode};
use super::state::SearchAppState;

/// Body for the global `POST /search` endpoint (issue #10 — cross-project
/// search fan-out).
///
/// Why: callers (LLM agents, the UI search bar) often don't know which
/// project an answer lives in. A single fan-out search across every
/// registered index, with results re-ranked via Reciprocal Rank Fusion, lets
/// them ask one question and get one merged answer.
///
/// `deny_unknown_fields` (issue #3401 code review MEDIUM finding): this is
/// one of the two public request surfaces that now carry `path_prefix` /
/// `repos` (the other, `SearchQuery`, already derives this) — a misspelled
/// filter field must be rejected here too, or the fan-out endpoint reopens
/// the exact silently-ignored-filter trap the per-index endpoint just closed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalSearchRequest {
    pub query: String,
    #[serde(default = "default_global_top_k")]
    pub top_k: usize,
    /// When true, response chunks include the full `content` field. When
    /// false (default), the daemon still returns chunks with content — clients
    /// that want compact responses can read `compact_snippet`.
    #[serde(default)]
    pub full_content: bool,
    /// Optional allow-list of index ids to fan out to (issue #110). When
    /// present, only the named indexes are searched; unknown ids are
    /// silently skipped (logged at debug). When absent / empty, the daemon
    /// fans out to every registered index (legacy behaviour).
    #[serde(default)]
    pub indexes: Option<Vec<String>>,

    /// Fan-out routing strategy (issue #112). Controls how the daemon
    /// weights or filters the per-index lanes by cosine similarity between
    /// the query embedding and each index's stored `context_embedding`.
    ///
    /// - `"all"` (default): every index is searched; each index's RRF lane
    ///   is multiplied by its cosine similarity weight (indexes with no
    ///   context embedding use the neutral 1.0).
    /// - `"top_n"`: only the top-N indexes (by cosine similarity) are
    ///   searched; `routing_n` controls N (default 3).
    /// - `"threshold"`: indexes with cosine similarity below
    ///   `routing_threshold` (default 0.3) are skipped.
    #[serde(default)]
    pub routing: Option<String>,
    /// Number of indexes to keep for `routing = "top_n"`. Default 3.
    #[serde(default)]
    pub routing_n: Option<usize>,
    /// Cosine-similarity cutoff for `routing = "threshold"`. Default 0.3.
    #[serde(default)]
    pub routing_threshold: Option<f32>,

    /// Per-request cap on how many per-index searches run concurrently within
    /// this fan-out (issue #2845). Overrides the daemon-wide
    /// `TRUSTY_SEARCH_FANOUT_CONCURRENCY` default for this call only. Clamped
    /// to `>= 1`. Ignored when `serial` is `true`.
    #[serde(default)]
    pub max_fanout_concurrency: Option<usize>,
    /// When `true`, execute this fan-out's per-index searches strictly one at
    /// a time (concurrency 1) — a safety valve for memory/CPU-constrained
    /// hosts or when the admission limiter is being tripped (issue #2845).
    /// Takes precedence over `max_fanout_concurrency`.
    #[serde(default)]
    pub serial: bool,

    /// Path/repo scoping forwarded to every per-index search (issue #3401).
    /// See `SearchQuery::path_prefix` / `SearchQuery::repos` for the
    /// pre-truncation guarantee; identical semantics here, just applied
    /// per-index before this handler's own cross-index RRF fusion.
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub repos: Vec<String>,

    /// Fan-out deadline in milliseconds for this call (#9027): one instant,
    /// taken when the per-index searches start, that every one of them must
    /// answer by. Not a per-index budget, despite the name (kept for
    /// compatibility). Overrides `TRUSTY_SEARCH_FANOUT_INDEX_DEADLINE_MS`
    /// (default 3000). An index that misses it is skipped and counted in
    /// `deadline_indexes_skipped`. Clamped to `>= 1`.
    #[serde(default)]
    pub per_index_deadline_ms: Option<u64>,

    /// Forwarded to every per-index search (#9258); see
    /// `SearchQuery::ripgrep_fallback` / `SearchQuery::lexical_limit`.
    #[serde(default)]
    pub ripgrep_fallback: Option<bool>,
    #[serde(default)]
    pub lexical_limit: Option<usize>,
}

fn default_global_top_k() -> usize {
    10
}

/// The body `POST /search` serves, without the transport (#6285 slice 3):
/// fan-out hybrid search across every registered index.
///
/// Why: `search.query.all` answers the same question over the socket. The
/// fan-out's incompleteness counters — `cold_indexes_skipped`,
/// `corpus_failed_indexes_skipped`, `corpus_read_failed_indexes_skipped` — are
/// the fields a caller reads to know the sweep was partial, so a second
/// implementation that omitted one would report a complete answer over a
/// missing corpus. `partial` (#9027) folds them, plus a degraded query embed,
/// into one flag. See [`GlobalSearchRequest`] doc. Distinct from
/// `POST /indexes/:id/search`, which targets a single index.
/// What: runs per-index search with *bounded* concurrency (issue #2845 — at
/// most `fanout_concurrency` in flight, or strictly serial when `serial` is
/// set), tags each result with its
/// `index_id`, then re-runs RRF (k=60) over the per-index ranked lists
/// (each index treated as an equally-weighted lane) and returns the top-k
/// merged results. Indexes that error during search are skipped (logged) so
/// one bad index doesn't take down the whole fan-out. Order (#9027): embed
/// under its own timeout, route, kick rehydrates for the routed indexes, then
/// take the one fan-out deadline and search.
///
/// PR #1103 correctness: with selective warm-boot, `registry.list()` returns
/// only HOT (eagerly loaded) indexes. Cold indexes parked in `ColdIndexStore`
/// are NOT searched, and the response now carries `cold_indexes_skipped` so
/// callers know the fan-out is incomplete. Lazy-loading all cold indexes during
/// fan-out is deliberately avoided (too expensive); callers that need full
/// coverage should trigger per-index loads first or wait for selective warm-boot
/// to complete. A follow-up issue should track "opt-in load-all on global
/// search" as a deeper semantic decision.
///
/// Residual limitation (issue #2845): the fan-out concurrency cap is
/// **per-request**, not process-global. It bounds how many per-index
/// searches one `POST /search` call issues at once — it does NOT bound how
/// many concurrent `POST /search` calls the daemon serves. N concurrent
/// global searches can still issue up to `N × fanout_concurrency` in-process
/// per-index searches, and more than ~40 concurrent `search_all` HTTP calls
/// (at the default `TRUSTY_MAX_CONCURRENT_REQUESTS=8` admission limit) can
/// still trip the HTTP-layer 503 limiter regardless of this cap. This PR
/// fixes the single-large-fan-out incident (one request touching ~150+
/// indexes); it does not add a process-global fan-out semaphore. If 503s
/// recur under high *client* concurrency (many simultaneous `search_all`
/// callers) rather than fan-out breadth, a process-global semaphore shared
/// across all in-flight fan-outs is the natural follow-up — deliberately not
/// built here to keep this fix scoped to the reported incident.
///
/// Test: `test_global_search_fans_out_and_merges` registers two indexes,
/// indexes a file into each, and asserts both contribute results tagged with
/// the right `index_id`. `test_global_search_surfaces_cold_indexes_skipped`
/// asserts the count is > 0 when cold indexes exist.
/// `global_search_over_the_socket_matches_the_http_body`,
/// `a_slow_embed_degrades_to_lexical_and_still_searches_every_index`,
/// `the_fan_out_deadline_starts_after_the_query_embed`,
/// `global_search_skips_an_index_that_misses_the_deadline`,
/// `an_index_whose_search_errors_marks_the_fan_out_partial`,
/// `fan_out_reports_bm25_truncation_over_the_cap` (#12809).
pub(crate) async fn global_search_report(
    state: &Arc<SearchAppState>,
    req: GlobalSearchRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    // Issue #882: reject empty / whitespace-only queries before fan-out.
    if req.query.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "query must not be empty" }),
        ));
    }

    use crate::core::search::rrf::{rrf_fuse, RRF_K};

    // PR #1103: `registry.list()` returns only HOT indexes. Cold indexes parked
    // in `cold_store` are NOT searched. Count them so callers know the fan-out
    // may be incomplete when `cold_indexes_skipped > 0`.
    let cold_indexes_skipped: usize = if let Some(requested) = req.indexes.as_ref() {
        // Restricted fan-out: count cold entries whose id was requested.
        state
            .cold_store
            .count_matching(requested.iter().map(|s| s.as_str()))
    } else {
        // Global fan-out: every cold entry is implicitly requested but skipped.
        state.cold_store.len()
    };

    // #9169: a parked index is never part of the fan-out.
    let all_ids = super::project_park::without_parked(state, state.registry.list());
    // Issue #110: when caller supplies `indexes`, restrict fan-out to that
    // set. Unknown ids are dropped here (the per-index branch below would
    // emit a 404; we'd rather silently skip so a stale caller doesn't
    // poison an otherwise-good fan-out).
    let index_ids: Vec<IndexId> = if let Some(requested) = req.indexes.as_ref() {
        let allow: std::collections::HashSet<&str> = requested.iter().map(|s| s.as_str()).collect();
        all_ids
            .into_iter()
            .filter(|id| allow.contains(id.0.as_str()))
            .collect()
    } else {
        all_ids
    };
    let total_indexes = index_ids.len();
    let per_index_deadline =
        super::fanout_deadline::resolve_index_deadline(req.per_index_deadline_ms);
    let per_index_deadline_ms = per_index_deadline.as_millis() as u64;
    if index_ids.is_empty() {
        return Ok(serde_json::json!({
            "results": Vec::<crate::core::indexer::CodeChunk>::new(),
            "indexes_searched": Vec::<String>::new(),
            "total_indexes": 0_usize,
            "cold_indexes_skipped": cold_indexes_skipped,
            // #4087 / #5917: no index was searched at all, so none could be
            // corpus-failed or corpus-unreadable. Both keys are present on
            // every response so a caller never has to treat absent as zero.
            "corpus_failed_indexes_skipped": 0_usize,
            "corpus_read_failed_indexes_skipped": 0_usize,
            // #6581: same contract — present on every response, never absent.
            "migration_in_progress_indexes_skipped": 0_usize,
            // #9027: same contract — present on every response.
            "rehydrating_indexes_skipped": 0_usize,
            "deadline_indexes_skipped": 0_usize,
            "deadline_skipped_index_ids": Vec::<String>::new(),
            // #12809: same contract — present on every response.
            "bm25_truncated": false,
            "index_changing": false,
            "bm25_docs_dropped": 0_u64,
            "bm25_truncated_index_ids": Vec::<String>::new(),
            // #14425: same contract — present on every response.
            "bm25_lane_degraded": false,
            "bm25_lane_degraded_index_ids": Vec::<String>::new(),
            "per_index_deadline_ms": per_index_deadline_ms,
            "query_embed": "not_run",
            "embed_degraded": false,
            "partial": cold_indexes_skipped > 0,
            // #9970: the fan-out's `meta.embedder`; it has no `meta` block.
            "embedder": super::search_meta::embedder_entry(state),
            "latency_ms": 0_u64,
            "intent": format!("{:?}", QueryClassifier::classify(&req.query)),
        }));
    }

    let started = std::time::Instant::now();
    // #10195: a fan-out the deadline drops logs its query and stage.
    let cancel_guard = super::search_log::CancelGuard::new("*", &req.query, started);
    crate::core::indexer::query_timings::mark(crate::core::indexer::QueryPhase::Embed);
    let intent = QueryClassifier::classify(&req.query);

    // Issue #112: compute per-index context weights, then apply the routing
    // strategy to decide which indexes participate in the fan-out.
    let routing_mode = RoutingMode::from_request(&req);
    // #9027: embed once, under its own timeout; the routing weights and every
    // per-index search reuse it. A timeout degrades every index to lexical.
    let embed = super::fanout_deadline::embed_query_once(
        &state.registry,
        &index_ids,
        &req.query,
        super::fanout_deadline::resolve_embed_timeout(),
    )
    .await;
    let embed_ms = super::search_log::ms_since(started);
    let query_vector = embed.vector;
    let routing_vector = query_vector
        .as_deref()
        .and_then(|r| r.as_ref().ok())
        .map(|v| v.as_slice());
    let weights = compute_context_weights(&state.registry, &index_ids, routing_vector).await;
    let (mut active_ids, mut weight_map) = routing_mode.apply(&index_ids, &weights);

    // Issue #404 — nested-index fan-out (MVP):
    // 1. Derive the index hierarchy from root_path prefix containment.
    // 2. For `threshold` routing: include any sub-index whose parent is active,
    //    even if the sub-index's own cosine similarity falls below the threshold.
    //    This prevents small-subtree indexes from being silently excluded when
    //    the parent is clearly relevant.
    //
    // Note: when the caller supplies an explicit `indexes: [...]` restriction,
    // the set is treated as flat peers (no hierarchy applied) to preserve the
    // existing precision-override semantics.
    let hierarchy = if req.indexes.is_none() {
        let h = crate::core::search::hierarchy::IndexHierarchy::from_registry(
            &state.registry,
            &index_ids,
        );
        if matches!(routing_mode, RoutingMode::Threshold(_)) && !h.parent_of.is_empty() {
            let inactive_ids: Vec<IndexId> = index_ids
                .iter()
                .filter(|id| !weight_map.contains_key(id))
                .cloned()
                .collect();
            crate::core::search::hierarchy::apply_threshold_child_inclusion(
                &inactive_ids,
                &mut active_ids,
                &mut weight_map,
                &h,
            );
        }
        h
    } else {
        crate::core::search::hierarchy::IndexHierarchy::default()
    };

    let routing_label = routing_mode.label().to_string();
    let routing_decisions: Vec<serde_json::Value> = index_ids
        .iter()
        .map(|id| {
            let w = weights.get(id).copied().unwrap_or(1.0);
            let included = weight_map.contains_key(id);
            serde_json::json!({
                "index_id": id.0,
                "cosine_similarity": w,
                "included": included,
            })
        })
        .collect();

    // Build the same SearchQuery shape every per-index search uses. We
    // oversample per-index by passing the user's top_k unchanged: each lane
    // contributes up to top_k candidates, then RRF picks the best top_k
    // overall.
    let mut per_index_query = SearchQuery {
        text: req.query.clone(),
        top_k: req.top_k,
        expand_graph: true,
        compact: !req.full_content,
        branch_files: None,
        branch_boost: SearchQuery::default_branch_boost(),
        branch: None,
        // #11349: the fan-out takes no `mode`, so it runs as `All` (no
        // file-type penalty), as an unset per-index query does. Per-tool
        // search_text / search_data callers use the per-index endpoint
        // directly and carry their own `mode` in the request body.
        mode: crate::core::indexer::SearchMode::All,
        // Cross-project fan-out keeps the downrank default (issue #74); a
        // caller that wants archived chunks gone uses the per-index endpoint
        // with `exclude_archived: true`.
        exclude_archived: false,
        // Cross-project fan-out leaves stage selection up to each index's
        // own capability surface — the per-index loop below downshifts to
        // lexical when the semantic lane isn't ready (issue #109 Phase 1).
        stage: None,
        refine_query: None,
        // Issue #3401: forward path/repo scoping to every per-index search.
        path_prefix: req.path_prefix.clone(),
        repos: req.repos.clone(),
        ripgrep_fallback: req.ripgrep_fallback,
        lexical_limit: req.lexical_limit,
    };
    // #9258: same config defaults and refusal as the per-index route.
    super::lexical_lane::resolve(state, &mut per_index_query)?;

    // Run the per-index searches with *bounded* concurrency (issue #2845).
    // An unbounded `join_all` over ~150+ indexes issued every per-index search
    // near-simultaneously; the resulting CPU/memory pressure and long-tail
    // latency drove the 503 `server_busy` storm (the per-index searches here
    // are in-process and never themselves cross the HTTP admission limiter in
    // `service::concurrency` — see the rationale on `fanout::DEFAULT_FANOUT_CONCURRENCY`
    // for why bounding this fan-out only *indirectly* relieves that limiter).
    // `buffer_unordered(limit)` keeps at most `limit` searches in flight at
    // once so a large fan-out drains in bounded waves and still returns
    // results. `serial: true` / `--serial` collapses the cap to 1. Any index
    // that errors is skipped with a log line so a single broken index doesn't
    // 500 the whole fan-out.
    //
    // NOTE — this cap is per-request only: it does not bound how many
    // concurrent `POST /search` calls the daemon serves at once (see the
    // "Residual limitation" doc on `global_search_report` above).
    use futures::stream::StreamExt;
    let fanout_concurrency =
        super::fanout::resolve_fanout_concurrency(req.serial, req.max_fanout_concurrency);
    tracing::debug!(
        active_indexes = active_ids.len(),
        fanout_concurrency,
        serial = req.serial,
        "global search: bounded fan-out"
    );
    // #9027: rehydrate only what routing kept, all at once, then start the
    // deadline. Taking it any earlier let a slow embed spend it before a single
    // index was searched.
    super::fanout_deadline::kick_evicted_rehydrates(&state.registry, &active_ids);
    crate::core::indexer::query_timings::mark(crate::core::indexer::QueryPhase::Fanout);
    // #10195: the targets, captured for the one `info` line below.
    let targets = active_ids.clone();
    // #10534: every routed index records the read for the retention clock.
    for id in &targets {
        super::query_stamp::record_query_stamp(state, id).await;
    }
    let deadline_at = tokio::time::Instant::now() + per_index_deadline;
    // #4087 / #5917 / #6581 / #9027: every way an index can contribute no lane
    // is classified by `search_one_index` and counted below, so a partial
    // fan-out is visible in the payload rather than only in the daemon log.
    let outcomes: Vec<super::fanout_deadline::LaneOutcome> =
        futures::stream::iter(active_ids.into_iter().map(|id| {
            super::fanout_deadline::search_one_index(
                state.registry.clone(),
                id,
                per_index_query.clone(),
                query_vector.clone(),
                deadline_at,
            )
        }))
        .buffer_unordered(fanout_concurrency)
        .collect()
        .await;
    let (mut per_index_results, skips) = super::fanout_deadline::split_outcomes(outcomes);
    // `buffer_unordered` yields in completion order; sort by index id so the
    // fused output is deterministic regardless of which lanes finished first
    // (RRF is a per-lane rank sum, but stable lane ordering keeps score ties
    // and the `indexes_searched` list reproducible).
    per_index_results.sort_by(|(a, _), (b, _)| a.0.cmp(&b.0));

    // Build a flat lookup table from "namespaced" chunk_id
    // ({index_id}::{chunk.id}) back to the tagged CodeChunk, plus per-index
    // ranked id lists for RRF. Namespacing is required because different
    // indexes can produce colliding chunk_ids (same relative file path in
    // two projects).
    let mut chunk_lookup: std::collections::HashMap<String, crate::core::indexer::CodeChunk> =
        std::collections::HashMap::new();
    let mut lanes: Vec<Vec<(String, f32)>> = Vec::with_capacity(per_index_results.len());
    let mut indexes_searched: Vec<String> = Vec::with_capacity(per_index_results.len());
    for (id, results) in per_index_results {
        indexes_searched.push(id.0.clone());
        // Issue #112: in `"all"` mode, multiply each lane's scores by the
        // index's cosine-similarity weight; in `"top_n"` / `"threshold"`
        // modes the weight is always 1.0 (selection has already happened).
        // Issue #404: also apply the sub-index priority boost so sub-index
        // hits rank above the parent's duplicate coverage after RRF fusion.
        let cosine_weight = weight_map.get(&id).copied().unwrap_or(1.0);
        let weight = crate::core::search::hierarchy::effective_weight_for_index(
            &id,
            cosine_weight,
            &hierarchy,
        );
        let mut lane: Vec<(String, f32)> = Vec::with_capacity(results.len());
        for mut chunk in results {
            let namespaced = format!("{}::{}", id.0, chunk.id);
            // Tag the chunk with its origin index before storing it so the
            // returned CodeChunks know where they came from.
            chunk.index_id = Some(id.0.clone());
            let weighted_score = chunk.score * weight;
            lane.push((namespaced.clone(), weighted_score));
            chunk_lookup.insert(namespaced, chunk);
        }
        lanes.push(lane);
    }

    // RRF fuse across lanes. `rrf_fuse` takes exactly two lanes, so we fold
    // pairwise: start with empty + lane0, then merge each subsequent lane.
    // Each fold step uses alpha=1, beta=1 — every index lane contributes
    // equally. The output is sorted by fused score desc.
    let mut fused: Vec<(String, f32)> = Vec::new();
    let oversample = req.top_k.saturating_mul(4).max(req.top_k).max(10);
    for lane in lanes {
        fused = rrf_fuse(&fused, &lane, 1.0, 1.0, RRF_K, oversample);
    }

    // Issue #404: post-RRF dedup for nested indexes.
    // When a parent index and one of its sub-indexes both contain a chunk for
    // the same `(canonical_absolute_path, start_line, end_line)`, drop the
    // parent's copy (lower-scored after boost) and keep the sub-index's copy.
    // Flat peers that merely share files are NOT deduped.
    let (fused, hierarchy_dedup_count) = crate::core::search::hierarchy::dedup_nested_results(
        fused,
        &chunk_lookup,
        &state.registry,
        &hierarchy,
    );

    let mut fused = fused;
    fused.truncate(req.top_k);

    let results: Vec<crate::core::indexer::CodeChunk> = fused
        .into_iter()
        .filter_map(|(id, fused_score)| {
            let mut chunk = chunk_lookup.remove(&id)?;
            chunk.score = fused_score;
            Some(chunk)
        })
        .collect();

    let latency_ms = started.elapsed().as_millis() as u64;
    let deadline_skipped = skips.deadline_ids.len();
    // #9027: one flag for "this is not the full answer over every index".
    let partial = cold_indexes_skipped
        + skips.corpus_failed
        + skips.corpus_read_failed
        + skips.migration_in_progress
        + skips.errored
        + deadline_skipped
        > 0
        || embed.status.degraded()
        // #14425: such an index was searched without its word lane.
        || !skips.word_lane_degraded_ids.is_empty();
    let n_searched = indexes_searched.len();
    super::search_log::log_fanout(
        &targets,
        n_searched,
        deadline_skipped,
        embed_ms,
        latency_ms,
        &req.query,
    );
    cancel_guard.done();
    Ok(serde_json::json!({
        "results": results,
        "indexes_searched": indexes_searched,
        "total_indexes": total_indexes,
        // PR #1103: callers must check this field — when > 0, the fan-out is
        // incomplete because selective warm-boot has not yet loaded all indexes.
        // Cold indexes are NOT lazy-loaded during fan-out (too expensive). Use
        // per-index `POST /indexes/:id/search` to trigger a cold-index load, or
        // wait until the index appears in `registry.list()`.
        "cold_indexes_skipped": cold_indexes_skipped,
        // #4087: indexes excluded from the fan-out because their durable corpus
        // failed to open — they can only contribute an empty lane, so folding
        // them in silently reported a complete fan-out over a missing corpus.
        "corpus_failed_indexes_skipped": skips.corpus_failed,
        // #5917: the sibling count for a corpus that opened and then failed a
        // read. Non-zero means those indexes contributed no lane at all, so
        // this result set is not the complete answer over the fan-out.
        "corpus_read_failed_indexes_skipped": skips.corpus_read_failed,
        // #6581: indexes whose corpus is mid-rebuild by a schema migration.
        // Non-zero means this result set is not the complete answer over the
        // fan-out and the missing lanes are transient — retry once they settle.
        "migration_in_progress_indexes_skipped": skips.migration_in_progress,
        // #9027: indexes whose search failed for any other reason (logged).
        "errored_indexes_skipped": skips.errored,
        // #9027: indexes that missed the fan-out deadline (often rehydrating
        // after idle eviction; a held lock or a slow search counts too). Any
        // rehydrate keeps running in the background. `rehydrating_…` is the
        // original name of the same count, kept for compatibility.
        "rehydrating_indexes_skipped": deadline_skipped,
        "deadline_indexes_skipped": deadline_skipped,
        "deadline_skipped_index_ids": skips.deadline_ids,
        // #12809: the fan-out's form of `meta.bm25_truncated` /
        // `meta.bm25_docs_dropped`: some searched index's BM25 corpus cap kept
        // chunks out of its lexical lane; those chunks can only match
        // semantically. The ids name which indexes.
        "bm25_truncated": !skips.bm25_truncated_ids.is_empty(),
        "bm25_docs_dropped": skips.bm25_docs_dropped,
        "bm25_truncated_index_ids": skips.bm25_truncated_ids,
        // #14425: the fan-out's form of `meta.bm25_lane_degraded`: these
        // indexes were searched, but their word lane gave up waiting for a
        // reload, so their matches are incomplete or missing.
        "bm25_lane_degraded": !skips.word_lane_degraded_ids.is_empty(),
        "bm25_lane_degraded_index_ids": skips.word_lane_degraded_ids,
        // #14411: the fan-out's form of `meta.dropped.index_changing`.
        "index_changing": skips.index_changing,
        // One deadline for the whole fan-out, not a per-index budget.
        "per_index_deadline_ms": per_index_deadline_ms,
        // #9027: how the one query embed ended — `embedded`, `failed`,
        // `timed_out` or `per_index` (`not_run` when there was nothing to
        // search). `embed_degraded` is true when every
        // index answered from the lexical lane because the embed failed.
        "query_embed": embed.status.label(),
        "embed_degraded": embed.status.degraded(),
        // #9027: true when any index was skipped, the embed degraded, or an
        // index answered without its word lane (#14425).
        "partial": partial,
        // #9970: the active/intended embedder and the agent note.
        "embedder": super::search_meta::embedder_entry(state),
        "latency_ms": latency_ms,
        "intent": format!("{:?}", intent),
        "routing": routing_label,
        "routing_decisions": routing_decisions,
        "hierarchy_dedup_count": hierarchy_dedup_count,
        // Issue #2845: the effective concurrency cap applied to this fan-out,
        // so callers/operators can confirm bounding (or serial mode) took hold.
        "fanout_concurrency": fanout_concurrency,
    }))
}
