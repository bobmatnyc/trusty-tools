//! The vector-only search path behind `SearchStage::Semantic` (#13406).
//!
//! Why: the semantic stage used to skip only KG expansion. BM25, the grep
//! lane, RRF fusion, entity exact-match injection, MMR and the #7675
//! exact-literal floor still ran, so `search_semantic` answered with the same
//! page as hybrid `search`. Architect ruling: semantic means vector only.
//! What: [`CodeIndexer::vector_only`] ranks the vector lane's hits by
//! similarity and materialises them with the caller's page filters. The
//! orchestrator in `search/mod.rs` dispatches here after the query embed.
//! An index whose vector lane is blocked (#10664) refuses with
//! [`VectorLaneBlocked`], and one whose lane cannot run (no store, no query
//! vector, no chunk vectors) with [`VectorLaneUnavailable`], instead of an
//! empty page.
//! Test: `semantic_stage_ranks_by_vector_similarity_only`,
//! `semantic_stage_differs_from_hybrid_search`,
//! `search_semantic_refuses_a_vector_blocked_index`,
//! `a_semantic_query_over_chunks_with_no_vectors_is_503_not_an_empty_page`.

use std::collections::{HashMap, HashSet};

use super::super::idle_evict::query_rehydrate_waited_ms;
use super::super::{CodeIndexer, SearchQuery, HNSW_OVERSAMPLE};
use super::exact::ExactMatchReport;
use super::materialize::PageFilters;
use super::timings::{QueryPhase, StageClock};
use super::{resolve_branch_set, SearchOutcome};

/// A semantic-stage query reached an index whose vector lane is blocked.
///
/// Why: the semantic stage is vector-only (#13406), so an embedder-mismatched
/// index (#10664) has nothing to answer from. An empty page would read as "no
/// matches"; the search handler must answer `503 vector_lane_blocked`, as
/// `search_similar` does, and it can only do that if it can recognise this
/// failure among every other `anyhow::Error` the pipeline raises.
/// What: carries the index the query was sent to.
/// Test: `search_semantic_refuses_a_vector_blocked_index`.
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': the vector lane is blocked by an embedder mismatch (#10664), so a \
     semantic search cannot be answered (#13406)"
)]
pub(crate) struct VectorLaneBlocked {
    /// The index the query was sent to.
    pub(crate) index_id: String,
}

/// A semantic-stage query reached an index whose vector lane cannot run.
///
/// Why: an empty page from a lane that never ran reads as "nothing matched"
/// (#13406). The handler answers `503 vector_unavailable`, the #5068 family
/// callers already branch on, with `reason` naming what is missing.
/// What: `reason` is `no_vector_store`, `no_query_vector` (no embedder wired,
/// so the query has no vector) or `no_vectors` (the store holds no vector and
/// the durable corpus holds chunks, or its count cannot be read).
/// Test: `a_semantic_query_with_no_vector_store_is_503_not_an_empty_page`,
/// `a_semantic_query_with_no_query_vector_is_503_not_an_empty_page`,
/// `a_semantic_query_over_chunks_with_no_vectors_is_503_not_an_empty_page`.
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': the vector lane cannot run ({reason}), so a semantic search \
     cannot be answered (#13406)"
)]
pub(crate) struct VectorLaneUnavailable {
    /// The index the query was sent to.
    pub(crate) index_id: String,
    /// What is missing: `no_vector_store`, `no_query_vector` or `no_vectors`.
    pub(crate) reason: &'static str,
}

impl CodeIndexer {
    /// The [`VectorLaneUnavailable`] refusal for this index.
    fn lane_unavailable(&self, reason: &'static str) -> anyhow::Error {
        anyhow::Error::new(VectorLaneUnavailable {
            index_id: self.index_id.clone(),
            reason,
        })
    }

    /// Whether the corpus holds a chunk; `None` when that cannot be read.
    ///
    /// Why: #13406 — the in-memory map reads empty after idle eviction, and
    /// `chunk_count`'s `try_read` reads 0 under a held write lock, so either
    /// let an index with chunks and no vectors answer an empty `200`.
    /// What: the durable corpus count (the source `bm25_truncation` and the
    /// status path read for an evicted index); `None` when the corpus failed
    /// to open or the count errors. With no corpus wired the map is the
    /// index, read under an awaited read lock.
    /// Test: `a_semantic_query_over_evicted_chunks_with_no_vectors_is_503_not_an_empty_page`,
    /// `a_semantic_query_over_an_empty_index_is_an_empty_200`.
    async fn corpus_has_chunks(&self) -> Option<bool> {
        if self.corpus_open_failed {
            return None;
        }
        let Some(corpus) = self.corpus.as_ref() else {
            return Some(!self.chunks.read().await.is_empty());
        };
        let count = corpus
            .chunk_count()
            .inspect_err(
                |e| tracing::warn!(index = %self.index_id, "vector_only: corpus count: {e:#}"),
            )
            .ok()?;
        Some(count > 0)
    }

    /// Answer a semantic-stage query from the vector lane alone.
    ///
    /// Why: a caller that picked the semantic stage asked for ranking by
    /// meaning; lexical lanes and the literal floor answer another question.
    /// What: runs the path-scoped vector lane for `top_k × HNSW_OVERSAMPLE`
    /// candidates, sorts them by similarity (descending, stable), and
    /// materialises them with `filters` (mode file type, docstrings, `exclude_archived`). No BM25,
    /// grep, RRF, entity injection, MMR, KG expansion, score multiplier or
    /// exact-literal floor runs, so every row's `score` is its similarity and
    /// its `match_reason` is `vector`.
    /// Errors with [`VectorLaneBlocked`] when the vector gate is blocked, with
    /// [`VectorLaneUnavailable`] when no store is wired, `embedding` is `None`,
    /// or the lane found nothing because the store holds no vector for a
    /// non-empty or unreadable durable corpus, and when the vector lane or the
    /// durable corpus read fails. An empty page means the lane ran and matched
    /// nothing.
    /// Test: `semantic_stage_ranks_by_vector_similarity_only`,
    /// `semantic_stage_differs_from_hybrid_search`,
    /// `search_semantic_stage_skips_kg_expansion`,
    /// `search_semantic_refuses_a_vector_blocked_index`,
    /// `a_semantic_query_over_chunks_with_no_vectors_is_503_not_an_empty_page`,
    /// `a_semantic_query_over_evicted_chunks_with_no_vectors_is_503_not_an_empty_page`.
    pub(super) async fn vector_only(
        &self,
        query: &SearchQuery,
        embedding: Option<Vec<f32>>,
        filters: PageFilters,
        mut clock: StageClock,
    ) -> anyhow::Result<SearchOutcome> {
        // #13406: a blocked lane is a refusal, never an empty page (#10664).
        if self.vector_gate.is_blocked() {
            return Err(anyhow::Error::new(VectorLaneBlocked {
                index_id: self.index_id.clone(),
            }));
        }
        // #13406: a lane that cannot run is a refusal, never an empty page.
        let Some(store) = self.store.as_ref() else {
            return Err(self.lane_unavailable("no_vector_store"));
        };
        let Some(vector) = embedding.as_deref() else {
            return Err(self.lane_unavailable("no_query_vector"));
        };
        // The same oversample the hybrid lanes use, so filters can backfill.
        let want = query.top_k.saturating_mul(HNSW_OVERSAMPLE).max(query.top_k);
        clock.enter(QueryPhase::Vector);
        let mut hits = self
            .vector_search_timed(vector, want, query, &mut clock)
            .await?;
        // #13406: no hit over a corpus the store holds no vector for means the
        // lane had nothing to search, not that nothing matched. An unknown
        // corpus count refuses too.
        if hits.is_empty()
            && store.len().await? == 0
            && self.corpus_has_chunks().await != Some(false)
        {
            return Err(self.lane_unavailable("no_vectors"));
        }
        clock.enter(QueryPhase::Fusion);
        // #13406: the page order is the similarity order.
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        // Branch context marks `on_branch` only; it boosts no score here.
        let (branch_set, _) = resolve_branch_set(query, &self.root_path);
        let (results, dropped) = self
            .materialize_search_results(
                hits.clone(),
                &hits,
                &[],
                &HashMap::new(),
                &HashSet::new(),
                branch_set.as_ref(),
                query,
                filters,
            )
            .await?;
        // #5917: an unreadable corpus is an error, never an empty page.
        if let Some(err) = self.corpus_read_fault.error(&self.index_id) {
            return Err(anyhow::Error::new(err));
        }
        Ok(SearchOutcome {
            results,
            dropped,
            exact_match: ExactMatchReport::default(),
            word_lane_degraded: false,
            vector_lane_error: None,
            timings: clock.finish(self.hnsw_promotions(), query_rehydrate_waited_ms()),
        })
    }
}
