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
//! [`VectorLaneBlocked`] instead of an empty page.
//! Test: `semantic_stage_ranks_by_vector_similarity_only`,
//! `semantic_stage_differs_from_hybrid_search`,
//! `search_semantic_refuses_a_vector_blocked_index`.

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

impl CodeIndexer {
    /// Answer a semantic-stage query from the vector lane alone.
    ///
    /// Why: a caller that picked the semantic stage asked for ranking by
    /// meaning; lexical lanes and the literal floor answer another question.
    /// What: runs the path-scoped vector lane for `top_k × HNSW_OVERSAMPLE`
    /// candidates, sorts them by similarity (descending, stable), and
    /// materialises them with `filters` (mode file type, docstrings, `exclude_archived`). No BM25,
    /// grep, RRF, entity injection, MMR, KG expansion, score multiplier or
    /// exact-literal floor runs, so every row's `score` is its similarity and
    /// its `match_reason` is `vector`. `None` for `embedding` (no embedder)
    /// yields an empty page.
    /// Errors with [`VectorLaneBlocked`] when the vector gate is blocked, and
    /// when the vector lane or the durable corpus read fails.
    /// Test: `semantic_stage_ranks_by_vector_similarity_only`,
    /// `semantic_stage_differs_from_hybrid_search`,
    /// `search_semantic_stage_skips_kg_expansion`,
    /// `search_semantic_refuses_a_vector_blocked_index`.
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
        // The same oversample the hybrid lanes use, so filters can backfill.
        let want = query.top_k.saturating_mul(HNSW_OVERSAMPLE).max(query.top_k);
        clock.enter(QueryPhase::Vector);
        let mut hits = match &embedding {
            Some(v) => self.vector_search_timed(v, want, query, &mut clock).await?,
            None => Vec::new(),
        };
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
            vector_lane_error: None,
            timings: clock.finish(self.hnsw_promotions(), query_rehydrate_waited_ms()),
        })
    }
}
