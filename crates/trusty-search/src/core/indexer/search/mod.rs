//! Hybrid search pipeline for [`CodeIndexer`].
//!
//! Why: the search hot path (query classify → embed → HNSW + BM25 → RRF → KG
//! expand → MMR diversity → materialize) is the most-read code in this crate
//! and benefits from living in a dedicated module away from ingest/persist.
//! What: `search` (the main orchestrator), `apply_archive_downrank`,
//! `apply_score_adjustments`, `inject_entity_exact_match`, `apply_mmr_rerank`,
//! and the free-function helpers `merge_grep_lane` / `resolve_branch_set`.
//! Per-lane fetch/embed helpers live in `lanes`; KG expansion in `kg`;
//! result materialisation in `materialize`; the semantic stage's
//! vector-only path in `vector_only` (#13406).
//! Test: covered by every `test_search_*`, `test_kg_*`, and intent-routing
//! test in `indexer::tests`.

pub(crate) mod bm25_raw;
pub(crate) mod drops;
pub(crate) mod embed_deadline;
pub(crate) mod embed_degrade;
pub(crate) mod exact;
pub(crate) mod kg;
pub(crate) mod lanes;
pub(crate) mod lexical_lane;
pub(crate) mod materialize;
pub(crate) mod path_filter;
pub(crate) mod timings;
pub(crate) mod vector_only;

// #10195: moved to `lanes` to keep this file under the 500-SLOC cap.
pub(crate) use lanes::merge_grep_lane;

#[cfg(test)]
#[path = "lanes_tests.rs"]
mod lanes_tests;
#[cfg(test)]
mod tests_docstring_9404;
#[cfg(test)]
mod tests_keyword_9027;

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use crate::core::classifier::{QueryClassifier, QueryIntent};
use crate::core::git::{normalize_path, resolve_branch_files};
use crate::core::search::rrf::{rrf_fuse, RRF_K};

use super::archive::MarkerCache;
use super::docs_penalty;
use super::idle_evict::query_rehydrate_waited_ms;
use super::{
    definition_boost_query_tokens, file_type_score_multiplier, is_function_definition_chunk_type,
    is_struct_definition_chunk_type, CodeChunk, CodeIndexer, SearchQuery, HNSW_OVERSAMPLE,
    STRUCT_DEFINITION_BOOST,
};
use drops::SearchDrops;
use embed_degrade::PrecomputedQueryVector;
use exact::ExactMatchReport;
use materialize::PageFilters;
use timings::{QueryPhase, SearchTimings, StageClock};

/// #2203: a balanced intent (`Unknown`; `Keyword` since #9027) in `Code` mode
/// down-ranks non-code files instead of dropping them, so a short NL query can
/// never come back empty.
fn soft_doc_downrank(intent: &QueryIntent, mode: super::SearchMode) -> bool {
    intent.is_balanced() && matches!(mode, super::SearchMode::Code)
}

/// The mode whose file-type filter `materialize_search_results` applies, or
/// `None` when every file type is kept.
///
/// Why: #9404 — the filter must run while the page is filled, so the decision
/// of whether it applies lives with the caller rather than inside
/// `apply_archive_downrank`, where it used to run after the `top_k` cut.
/// What: `None` for `All` (it admits every file) and for the #2203 soft
/// down-rank pair; `Some(mode)` otherwise.
/// Test: `keyword_downranks_docs_in_code_mode_like_unknown`,
/// `bugdebt_query_backfills_code_past_doc_files_filling_top_k`.
fn hard_file_filter(intent: &QueryIntent, mode: super::SearchMode) -> Option<super::SearchMode> {
    let keeps_all = matches!(mode, super::SearchMode::All) || soft_doc_downrank(intent, mode);
    (!keeps_all).then_some(mode)
}

/// Everything one search produced: the page, the drop tally, and the
/// exact-match verdict.
///
/// Why: `search_with_drops` returned a 2-tuple, and #7675 adds a third piece of
/// per-query accounting the response `meta` block has to carry. A named struct
/// keeps the next addition from widening the tuple again.
/// What: the materialised results, the [`SearchDrops`] tally, and the
/// [`ExactMatchReport`] saying whether a literal floor decided the top hit.
/// Test: `search_meta_reports_the_exact_match_floor` in
/// `service::server::tests_search`.
#[derive(Debug)]
#[non_exhaustive]
pub struct SearchOutcome {
    /// The ranked page, already filtered and truncated to `top_k`.
    pub results: Vec<CodeChunk>,
    /// How many candidates were retrieved and then discarded, per site.
    pub dropped: SearchDrops,
    /// Whether an exact-match floor applied, and to which literal (#7675).
    pub exact_match: ExactMatchReport,
    /// #8348: the query embed failed and the vector lane was skipped; the
    /// embedder's error text. `None` when the lane ran or was never asked for.
    pub vector_lane_error: Option<String>,
    /// #10195: milliseconds per stage, for the search log line and `meta`.
    pub timings: SearchTimings,
}

/// Score assigned to grep-fallback hits (issue #75). Intentionally tiny so
/// fallback rows never out-rank a real BM25/vector hit — they only surface
/// when the primary lanes returned nothing.
///
/// Why: calibrated so fallback rows are visible but never displace real hits.
/// What: a tiny positive constant well below any realistic RRF score.
/// Test: `test_grep_fallback_returns_substring_hits`.
pub(crate) const GREP_FALLBACK_SCORE: f32 = 0.001;

/// Minimum cosine similarity a KG-expanded neighbour must have against the
/// `refine_query` embedding before it is kept (issue #147).
///
/// Why: 0.4 is empirically safe — unrelated concepts typically score < 0.3;
/// semantically related code clusters score 0.5–1.0.
/// What: applied as `>= KG_REFINE_THRESHOLD` so boundary values are kept.
/// Test: `test_kg_refine_query_filters_irrelevant_neighbours`.
pub(crate) const KG_REFINE_THRESHOLD: f32 = 0.4;

/// Lower bound for the branch-modified file score multiplier (issue #122).
/// `1.0` disables boosting and is the floor.
pub(crate) const BRANCH_BOOST_MIN: f32 = 1.0;
/// Upper bound for the branch-modified file score multiplier (issue #122).
/// `3.0` keeps the boost gentle enough that strong off-branch matches still
/// outrank weak on-branch ones.
pub(crate) const BRANCH_BOOST_MAX: f32 = 3.0;

/// Resolve the effective branch-modified file set + clamped multiplier.
///
/// Why: extracted from `search` so the resolution rules are easy to read
/// and unit-test independently.
/// What: returns `(Some(set), boost)` when there is a non-empty file list and
/// the resolved boost is strictly greater than `1.0`; `(None, _)` otherwise.
/// Test: `test_branch_boost_clamped_to_3x` and
/// `test_no_boost_when_branch_files_absent`.
pub(crate) fn resolve_branch_set(
    query: &SearchQuery,
    root_path: &std::path::Path,
) -> (Option<HashSet<String>>, f32) {
    let boost = query.branch_boost.clamp(BRANCH_BOOST_MIN, BRANCH_BOOST_MAX);

    let files: Option<Vec<String>> = match &query.branch_files {
        Some(v) if !v.is_empty() => Some(v.clone()),
        _ => match &query.branch {
            Some(name) => resolve_branch_files(root_path, name),
            None => None,
        },
    };

    let set = files.and_then(|v| {
        let s: HashSet<String> = v.iter().map(|p| normalize_path(p).to_owned()).collect();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    });

    // If the resolved multiplier is the no-op floor, drop the set so we skip
    // the per-chunk lookup work entirely in the hot path.
    if (boost - 1.0).abs() < f32::EPSILON {
        (None, boost)
    } else {
        (set, boost)
    }
}

impl CodeIndexer {
    /// Hybrid search: classify intent → route weights → HNSW + BM25 → RRF → KG.
    ///
    /// Why: the entry point for all search callers; orchestrates the full
    /// pipeline without doing any leaf-level data structure work itself.
    /// What: intent classification → lane selection → embed → BM25/HNSW
    /// dispatch → RRF fusion → MMR → KG expansion → score adjustments →
    /// materialisation → archive filter. Returns up to `query.top_k`
    /// `CodeChunk`s ranked by fused score, discarding the drop tally — call
    /// [`Self::search_with_drops`] when the caller needs to distinguish a short
    /// result set from a small one. One pass, with no #14411 wait: there is no
    /// tally here that could say files were being replaced.
    /// Test: covered by every `test_search_*` integration test.
    pub async fn search(&self, query: &SearchQuery) -> Result<Vec<CodeChunk>> {
        Ok(self.search_once(query, None).await?.results)
    }

    /// [`Self::search`], plus the count of candidates this query retrieved and
    /// then discarded.
    ///
    /// Why: every drop site downstream of fusion shortened `results` with
    /// nothing to distinguish it from a genuinely small match set, so a total
    /// outage (an unreadable corpus dropping every id) rendered exactly like
    /// "nothing matched" — #2203's reported symptom. The tally is what lets a
    /// caller tell the two apart.
    /// What: the full pipeline; returns the chunks alongside a [`SearchDrops`]
    /// tally. `search` is the tally-discarding wrapper.
    /// Test: `search_handler_meta_reports_rows_dropped_when_the_corpus_has_no_matching_row`
    /// and `search_handler_meta_reports_rows_dropped_by_the_mode_and_docstring_filters`
    /// in `service::server::tests_search`.
    pub async fn search_with_drops(
        &self,
        query: &SearchQuery,
    ) -> Result<(Vec<CodeChunk>, SearchDrops)> {
        let outcome = self.search_with_outcome(query).await?;
        Ok((outcome.results, outcome.dropped))
    }

    /// [`Self::search_with_drops`], plus the #7675 exact-match verdict.
    ///
    /// Why: the HTTP layer publishes `meta.exact_match_floor` so a caller can
    /// see WHY the top hit ranks first — a literal occurrence that was floored,
    /// or a semantic ranking. Only this entry point carries that verdict.
    /// What: the full pipeline; `search` and `search_with_drops` are the
    /// discarding wrappers.
    /// Test: `search_meta_reports_the_exact_match_floor`.
    pub async fn search_with_outcome(&self, query: &SearchQuery) -> Result<SearchOutcome> {
        self.search_with_outcome_vec(query, None).await
    }

    /// [`Self::search`], with the query vector computed by the caller (#9027).
    ///
    /// Why: the all-index fan-out embedded the same text once per index; one
    /// embedder call per request is enough when every index shares it.
    /// What: `query_vector` replaces this index's own query embed, a failed one
    /// included. `None`, or an index with no embedder wired (BM25-only), embeds
    /// as `search` does. #10193: answers the whole [`SearchOutcome`], so the
    /// fan-out sees a vector lane that missed its deadline.
    /// Test: `global_search_embeds_the_query_once_for_every_index`,
    /// `a_cold_vector_lane_marks_the_fan_out_partial`.
    pub async fn search_with_query_vector(
        &self,
        query: &SearchQuery,
        query_vector: Option<PrecomputedQueryVector<'_>>,
    ) -> Result<SearchOutcome> {
        self.search_with_outcome_vec(query, query_vector).await
    }

    async fn search_with_outcome_vec(
        &self,
        query: &SearchQuery,
        query_vector: Option<PrecomputedQueryVector<'_>>,
    ) -> Result<SearchOutcome> {
        self.search_settled(|| self.search_once(query, query_vector))
            .await
    }

    /// The search pipeline behind [`Self::search_with_outcome_vec`].
    async fn run_search(
        &self,
        query: &SearchQuery,
        query_vector: Option<PrecomputedQueryVector<'_>>,
    ) -> Result<SearchOutcome> {
        // #10193: an idle or just loaded mmap view reads its snapshot ahead, beside the embed.
        self.touch_and_prefault(query);
        // #8232: a handle that outlived DELETE must not answer from closed files.
        self.refuse_if_deleted()?;
        // #6581: M005 clears the corpus and re-chunks it in batches, so a query
        // landing in that window would read a cleanly-readable but empty corpus
        // and answer `results: []` — the same "outage rendered as nothing
        // matched" failure #5917 fixed for the unreadable case. Refuse instead.
        if self.is_migrating() {
            return Err(anyhow::Error::new(
                crate::core::indexer::IndexMigrationInProgress {
                    index_id: self.index_id.clone(),
                },
            ));
        }
        // #10193: start an evicted corpus's rehydrate now, so it overlaps the embed.
        let rehydrate_ran = self.begin_corpus_rehydrate().is_some();
        let intent = QueryClassifier::classify_with_domain(&query.text, &self.domain_terms);
        let (alpha, beta, use_kg_first) = intent.weights();

        // Issue #73: intent-aware effective mode. Conceptual and Definition
        // intents both need docs, so when the caller used the default Code mode,
        // upgrade to All. Explicit Code from the caller still wins.
        //
        // Issue #2203: `Unknown` intent (short 1-3 word NL queries — the
        // `multi_noun_re` classifier requires ≥4 tokens to reach Conceptual)
        // was NOT in this upgrade set, so it stayed `Code` and BM25's correct
        // `.md` / `.txt` hits were hard-dropped by the file-type filter
        // (then a retain in `apply_archive_downrank`), silently returning empty/irrelevant results
        // for exactly the queries the semantic/NL search tool is meant to
        // serve. Upgrading `Unknown` alongside `Conceptual`/`Definition` lets
        // those doc hits surface.
        let effective_mode = match (&intent, query.mode) {
            (QueryIntent::Conceptual, super::SearchMode::Code) => super::SearchMode::All,
            (QueryIntent::Definition, super::SearchMode::Code) => super::SearchMode::All,
            // #9027: `Keyword` upgrades exactly as `Unknown` does.
            (i, super::SearchMode::Code) if i.is_balanced() => super::SearchMode::All,
            _ => query.mode,
        };

        tracing::debug!(
            "search index={} query={:?} intent={:?} alpha={} beta={} \
             mode={:?} effective_mode={:?}",
            self.index_id,
            query.text,
            intent,
            alpha,
            beta,
            query.mode,
            effective_mode
        );

        // Staged-pipeline lane selector (issue #109, Phase 1; extended #138).
        let lexical_only = matches!(query.stage, Some(super::SearchStage::Lexical));
        let semantic_lane = matches!(query.stage, Some(super::SearchStage::Semantic));
        let force_kg = matches!(query.stage, Some(super::SearchStage::Graph));
        // #13406: semantic returns from `vector_only` below, so only the
        // lexical stage reaches the KG step below and skips it.

        // #10195: one clock read per stage change; `finish` totals them.
        let mut clock = StageClock::start(QueryPhase::Embed, rehydrate_ran, self.hnsw_promotions());
        // 1) Embed (cache-first).
        // #8348: an embed failure degrades an unpinned query to lexical.
        // #10664 D3b: an embedder-mismatched index answers from the text lanes only.
        let (embedding, mut vector_lane_error) = if lexical_only || self.vector_gate.is_blocked() {
            (None, None)
        } else if let (Some(pre), Some(_)) = (query_vector, self.embedder.as_ref()) {
            // #9027: the fan-out already embedded this text once.
            self.precomputed_or_degrade(pre, semantic_lane)?
        } else {
            self.embed_query_or_degrade(&query.text, semantic_lane)
                .await?
        };

        // 2) Run lanes (HNSW + BM25), then inject entity-exact-match.
        let want = query.top_k.saturating_mul(HNSW_OVERSAMPLE).max(query.top_k);
        // #9258: the lexical lanes' own depth, and whether a content scan may
        // add candidates. Both default to the behaviour before #9258.
        let lex_want = query.lexical_want(want)?;
        let ripgrep_on = query.ripgrep_lane_on();
        // #9404: the file-type, docstring and `exclude_archived` filters run
        // inside materialisation, before the `top_k` cut, so deeper candidates
        // backfill the page.
        let filters = PageFilters {
            file_mode: hard_file_filter(&intent, effective_mode),
            drop_docstrings: matches!(effective_mode, super::SearchMode::Code),
            drop_archived: query.exclude_archived,
        };
        // #13406: semantic means vector only — no BM25, grep, RRF, entity
        // injection, MMR, KG or exact-literal floor.
        if semantic_lane {
            return self.vector_only(query, embedding, filters, clock).await;
        }
        // Issue #3401: a single path/repo predicate, threaded into every lane
        // BEFORE that lane's own internal truncation/early-exit — not applied
        // as a `.retain()` afterward. `bm25_search` evaluates it inside
        // `Bm25Index::score_query_all_with_filter` ahead of its
        // `truncate(want)`; `grep_fallback_search` evaluates it ahead of its
        // `out.len() >= want` early-break; the vector lane pushes it into HNSW
        // traversal itself (`vector_search_scoped`). Filtering any of these
        // AFTER the lane returns cannot recover a genuinely in-scope,
        // otherwise-well-ranked candidate that the lane's own internal cutoff
        // already discarded in favour of `want` out-of-scope hits.
        // Issue #3401 code review HIGH finding: `path_prefix` is stored/
        // compared root-relative, but `CodeChunk::file` in results is always
        // absolute (issue #402) — normalize once so a caller-supplied
        // absolute prefix (the form callers actually see) still matches.
        let normalized_prefix = path_filter::normalized_path_prefix(query, &self.root_path);
        // BM25/grep candidates are chunk ids, not bare file paths — use
        // `matches_id` (accepts the chunk-id suffix grammar), never
        // `matches_file` (see `path_filter` module docs for why the two are
        // not interchangeable).
        // #6581: the suffix grammar the filter accepts is per index, so the
        // index's own policy travels with the call.
        let path_pred = |id: &str| {
            path_filter::matches_id(
                id,
                normalized_prefix.as_deref(),
                &query.repos,
                self.chunk_id_shapes(),
            )
        };
        let filter: Option<&(dyn Fn(&str) -> bool + Send + Sync)> = if path_filter::is_active(query)
        {
            Some(&path_pred)
        } else {
            None
        };
        // #7675: an identifier- or literal-shaped query earns an exact-match
        // lane whose hits the floor below ranks above every semantic guess. A
        // conceptual query extracts no literal and pays nothing. The lane
        // itself runs after fusion (#7775) — see below for why.
        let exact_literal = exact::extract_exact_literal(&query.text);
        let exact_re = exact_literal.as_ref().and_then(exact::literal_regex);
        let bm25_fut = self.bm25_search(&query.text, lex_want, filter);
        clock.enter(QueryPhase::Vector);
        let hnsw_results = match &embedding {
            // #12108; #10193: bounded by the vector-lane deadline.
            Some(v) => self.vector_lane_bounded(v, want, query, &mut clock).await?,
            None => Vec::new(),
        };
        clock.enter(QueryPhase::Lexical);
        let mut bm25_results = bm25_fut.await?;
        // #10498: the engine's scores, before the injection below.
        let bm25_raw = bm25_raw::snapshot(&bm25_results);
        self.inject_entity_exact_match(&intent, &query.text, beta, &mut bm25_results)
            .await;
        // The entity-exact-match injection above resolves its hit via a
        // direct name lookup (`entity_exact_match`), not through BM25's own
        // filtered scoring path, so it can't have honoured `filter` itself —
        // a cheap retain (at most one extra element) closes that gap.
        if path_filter::is_active(query) {
            bm25_results.retain(|(id, _)| path_pred(id));
        }
        // #9258: an explicit limit caps the lane, the injected row included.
        if query.lexical_limit.is_some() {
            bm25_results.truncate(lex_want);
        }

        // 2a) Issue #75: for Definition intent, run grep as a third RRF lane.
        clock.enter(QueryPhase::Ripgrep);
        let grep_lane: Vec<(String, f32)> =
            if ripgrep_on && matches!(intent, QueryIntent::Definition) {
                self.grep_fallback_search(&query.text, lex_want, filter)
                    .await
            } else {
                Vec::new()
            };

        // 3) RRF fuse, then MMR diversity pass.
        clock.enter(QueryPhase::Fusion);
        let fused_raw = rrf_fuse(&hnsw_results, &bm25_results, alpha, beta, RRF_K, want);
        let fused_raw = merge_grep_lane(fused_raw, &grep_lane, beta, want);
        bm25_raw::log_top(
            &self.index_id,
            &query.text,
            &bm25_raw,
            &bm25_results,
            &fused_raw,
        );

        // 3a) Issue #75: empty-result fallback — scan chunk corpus for literal
        // substring match.
        let fused_raw = if fused_raw.is_empty() && ripgrep_on {
            clock.enter(QueryPhase::Ripgrep);
            let hits = self
                .grep_fallback_search(&query.text, lex_want, filter)
                .await;
            clock.enter(QueryPhase::Fusion);
            hits
        } else {
            fused_raw
        };
        let fused = self.mmr_rerank_timed(fused_raw, want, &mut clock).await; // #11964

        // 4) KG expand (conditional). Issue #147: embed `refine_query` for
        // KG-neighbourhood reranking.
        let refine_embedding: Option<Vec<f32>> = if lexical_only {
            None
        } else {
            match &query.refine_query {
                // #8348: a refine embed failure drops the rerank, not the query.
                // #10664: the refine rerank compares against the same mismatched vectors.
                Some(rq) if !rq.is_empty() && !self.vector_gate.is_blocked() => {
                    // #10195: the refine embed is embed time, not fusion time.
                    clock.enter(QueryPhase::Embed);
                    let (v, err) = self.embed_query_or_degrade(rq, false).await?;
                    clock.enter(QueryPhase::Fusion);
                    vector_lane_error = vector_lane_error.or(err);
                    v
                }
                _ => None,
            }
        };
        let (all, kg_ids) = if lexical_only {
            (fused, HashSet::new())
        } else {
            self.expand_with_kg_timed(
                &mut clock, // #11964
                fused,
                &intent,
                use_kg_first || force_kg,
                query.expand_graph || force_kg,
                refine_embedding.as_deref(),
            )
            .await
        };

        // 4a–c) Score adjustments: file-type, docs-penalty, struct boost,
        // branch boost.
        let (branch_set, branch_boost) = resolve_branch_set(query, &self.root_path);
        let all = self
            .apply_score_adjustments(
                all,
                &intent,
                query,
                branch_set.as_ref(),
                branch_boost,
                effective_mode,
            )
            .await?;
        // #7775: the exact-match lane runs HERE rather than beside the other
        // lanes so it can see their verdict. A `Filename` literal's hits tie on
        // every ordering key the lane owns — the path-suffix tier and an
        // occurrence count that is always 1 — so before this the tie fell back
        // to chunk id and `FILENAME_HIT_CAP` floored an alphabetical 8 above the
        // whole fused page. Handing the lane `all`'s scores lets the cap keep
        // the 8 those lanes ranked best. Nothing between this and the old call
        // site read the lane, so only the tie order moves.
        let (exact_lane, exact_ids) = {
            let fused: HashMap<&str, f32> = all.iter().map(|(id, s)| (id.as_str(), *s)).collect();
            let tie_scores = |id: &str| fused.get(id).copied().unwrap_or(0.0);
            let mut lane = match (&exact_literal, &exact_re) {
                (Some(lit), Some(re)) => {
                    // #10195: the exact-lane scan and its rehydrate wait are
                    // content-scan time, not fusion time.
                    clock.enter(QueryPhase::Ripgrep);
                    let lane = self
                        .exact_match_lane(
                            lit,
                            re,
                            lex_want,
                            effective_mode,
                            filter,
                            Some(&tie_scores),
                        )
                        .await;
                    clock.enter(QueryPhase::Fusion);
                    lane
                }
                _ => exact::ExactLaneOutcome::default(),
            };
            // #9258: lane off — the floor may reorder candidates, never add one.
            if !ripgrep_on {
                lane.hits.retain(|h| fused.contains_key(h.id.as_str()));
            }
            let ids: Vec<String> = lane.hits.iter().map(|h| h.id.clone()).collect();
            (lane, ids)
        };
        // #7675: the floor is a ranking rule, so the chunks it ranks must first
        // survive `materialize_search_results`' `take(top_k)`.
        let all = exact::promote_candidates(all, &exact_ids);

        // 5) Materialise the top-k IDs into `CodeChunk`s.
        // #2203: every drop below is counted so the caller can tell a short
        // result set from a small one. `filters` is built above (#9404).
        let (mut result, dropped) = self
            .materialize_search_results(
                all,
                &hnsw_results,
                &bm25_results,
                &bm25_raw,
                &kg_ids,
                branch_set.as_ref(),
                query,
                filters,
            )
            .await?;

        // 6) Balanced-intent doc downrank + archive downrank.
        self.apply_archive_downrank(&mut result, &intent, effective_mode, &dropped);
        // #5917: every lane above answers from the in-memory view, which the
        // rehydrate leaves EMPTY when the durable read fails. Without this the
        // query returned `results: []` at HTTP 200 beside
        // `bm25_lane_degraded: true` — and that flag means "still warming up",
        // which is the one reading this state is not. The record is cleared by
        // any successful durable read (`fetch_chunks_for_ids`, or a rehydrate
        // that commits), so a query that DID read the corpus never lands here.
        if let Some(err) = self.corpus_read_fault.error(&self.index_id) {
            return Err(anyhow::Error::new(err));
        }
        // #7675: the LAST ranking step, after the archive/mode pass has done its
        // own score sort — otherwise that sort would undo the floor.
        let mut exact_match = ExactMatchReport {
            applied: false,
            literal: exact_literal.as_ref().map(|l| l.text.clone()),
            degraded: exact_lane.degraded,
            full_scan: exact_lane.full_scan,
        };
        if let (Some(lit), Some(re)) = (&exact_literal, &exact_re) {
            if !exact_ids.is_empty() {
                exact_match.applied = exact::apply_floor(&mut result, lit, re);
            }
        }
        Ok(SearchOutcome {
            results: result,
            dropped,
            exact_match,
            // #10193: a missed vector-lane deadline degrades like a failed embed.
            vector_lane_error: vector_lane_error.or_else(|| clock.vector_miss()),
            timings: clock.finish(self.hnsw_promotions(), query_rehydrate_waited_ms()),
        })
    }

    /// Apply the balanced-intent doc down-rank and the archive score penalty.
    ///
    /// Why: two distinct concerns share the post-materialisation step: (1) for
    /// a balanced intent in `Code` mode, chunks outside the allowed file-type
    /// set are down-ranked rather than dropped; (2) the archive penalty demotes
    /// archived/legacy/deprecated code. The hard file-type filter for every
    /// other intent, and the `exclude_archived` filter, run in
    /// `materialize_search_results` (#9404), so a dropped row never takes a
    /// `top_k` slot.
    /// What: (1) Issue #2203: for a balanced intent in `Code` mode, multiplies
    /// each score by `doc_score_penalty` — defense-in-depth alongside the
    /// balanced→`All` upgrade in `search()`, so a short NL query can never
    /// come back empty even if some other caller/path leaves `mode` at `Code`.
    /// (2) runs `archive::classify` per chunk, multiplies score by the penalty,
    /// stamps `archive_reason`. Under `exclude_archived` the only labelled rows
    /// left are `stale:` ones. Re-sorts by score desc, so a kept row's place
    /// reflects its penalty; logs the `dropped` tally at debug.
    /// Test: `test_archive_downrank_demotes_deprecated_chunks`,
    /// `test_exclude_archived_drops_archive_chunks`,
    /// `exclude_archived_backfills_code_past_archived_chunks_filling_top_k`,
    /// `tests_unknown_intent::test_unknown_intent_downranks_docs_instead_of_dropping_them`,
    /// `keyword_downranks_docs_in_code_mode_like_unknown`.
    fn apply_archive_downrank(
        &self,
        results: &mut [CodeChunk],
        intent: &QueryIntent,
        mode: super::SearchMode,
        dropped: &SearchDrops,
    ) {
        if dropped.total() > 0 {
            // Debug, not warn: unlike the unresolved-corpus drop in
            // `materialize`, these three are the requested `mode` and
            // `exclude_archived` working as asked. The count is what the caller
            // needs; a warning per query would be noise.
            tracing::debug!(
                index_id = %self.index_id,
                docstring_filtered = dropped.docstring_filtered,
                mode_filtered = dropped.mode_filtered,
                archived = dropped.archived,
                returned = results.len(),
                "search: post-fusion filters dropped rows"
            );
        }
        if results.is_empty() {
            return;
        }
        // #9404: every other intent's hard file-type filter, the docstring
        // filter and the `exclude_archived` drop moved into
        // `materialize_search_results`.
        let soft_downrank_unknown = soft_doc_downrank(intent, mode);

        let mut markers = MarkerCache::new();
        for chunk in results.iter_mut() {
            let (archive_mult, archive_reason_opt) =
                // #12809: a test report takes the stronger factor, not both.
                self.archive_multiplier(chunk, intent, mode, &mut markers);
            let (docs_mult, docs_reason_opt) = docs_penalty::doc_score_penalty(&chunk.file, mode);
            if archive_reason_opt.is_some() {
                chunk.score *= archive_mult;
            }
            if soft_downrank_unknown {
                chunk.score *= docs_mult;
            }
            if archive_reason_opt.is_some() || docs_reason_opt.is_some() {
                chunk.archive_reason = archive_reason_opt.or(docs_reason_opt);
            }
        }
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    /// Re-rank merged direct+KG candidates and apply file-type weighting.
    ///
    /// Why: (1) KG-expanded neighbours are appended after the RRF-fused list,
    /// so naïve `take(top_k)` in materialisation discards them (issue #94).
    /// (2) Issue #72: the mode-aware `doc_score_penalty` matrix must fire
    /// BEFORE `take(top_k)` so prose chunks can't crowd source matches out of
    /// the result list. (3) Issues #117/#122: struct/function definition boost.
    /// (4) Issue #3401: the path/repo filter is hard-applied here too — this
    /// is the single choke point every lane's candidates (BM25, HNSW, grep,
    /// KG-expanded) flow through before `materialize_search_results`'s
    /// `take(query.top_k)`, so filtering here (against the authoritative
    /// `RawChunk::file`, already fetched below for the other adjustments)
    /// guarantees no non-matching chunk can occupy a `top_k` slot — and,
    /// since it runs before that truncation, no matching chunk can be lost
    /// to it either. This complements (does not replace) the vector lane's
    /// own predicate-pushed retrieval (`vector_search_scoped`): that step is
    /// what lets a path-scoped match reach this point at all when it would
    /// otherwise rank outside the raw-similarity oversample window.
    /// What: adjusts every candidate's score in a single pass and re-sorts
    /// before truncation.
    /// Test: `test_definition_demotes_markdown_below_source`,
    /// `test_kg_results_survive_top_k_truncation`,
    /// `test_struct_definition_boost_surfaces_struct_over_usage`,
    /// `test_path_prefix_filter_survives_top_k_truncation` (issue #3401).
    async fn apply_score_adjustments(
        &self,
        candidates: Vec<(String, f32)>,
        intent: &QueryIntent,
        query: &SearchQuery,
        branch_files: Option<&HashSet<String>>,
        branch_boost: f32,
        effective_mode: super::SearchMode,
    ) -> Result<Vec<(String, f32)>> {
        let query_text = query.text.as_str();
        let demote_docs = matches!(intent, QueryIntent::Definition);
        // Issue #117: for Definition-intent queries, boost chunks that are the
        // declaration of a type whose `function_name` matches a literal query
        // token. Pre-compute the lowercased token set once.
        let struct_boost_tokens: Vec<String> = if matches!(intent, QueryIntent::Definition) {
            definition_boost_query_tokens(query_text)
        } else {
            Vec::new()
        };
        let candidate_ids: Vec<String> = candidates.iter().map(|(id, _)| id.clone()).collect();
        // #5917: a failed durable read propagates rather than yielding an empty
        // map — every candidate would otherwise fail the path filter below and
        // the query would report a total outage as "nothing matched".
        let chunks = self.fetch_chunks_for_ids(&candidate_ids).await?;

        // Issue #3401: hard path/repo filter against the real file path,
        // applied strictly before the sort/return below (and therefore
        // strictly before the final `top_k` truncation in
        // `materialize_search_results`). A candidate whose chunk failed to
        // resolve (race with a concurrent removal) is dropped rather than
        // kept — the existing materialize step would have skipped it anyway.
        // `path_prefix` is normalized against `root_path` here too (code
        // review HIGH finding) so this authoritative check applies the exact
        // same scope as the per-lane admission predicates above. This
        // candidate is `raw.file` — a bare file path, not a chunk id — so it
        // MUST go through `matches_file`, never `matches_id` (see
        // `path_filter` module docs: the two are not interchangeable).
        let candidates: Vec<(String, f32)> = if path_filter::is_active(query) {
            let normalized_prefix = path_filter::normalized_path_prefix(query, &self.root_path);
            candidates
                .into_iter()
                .filter(|(id, _)| {
                    chunks.get(id).is_some_and(|raw| {
                        path_filter::matches_file(
                            &raw.file,
                            normalized_prefix.as_deref(),
                            &query.repos,
                        )
                    })
                })
                .collect()
        } else {
            candidates
        };

        let mut adjusted: Vec<(String, f32)> = candidates
            .into_iter()
            .map(|(id, score)| {
                let mut multiplier = 1.0_f32;
                let raw = chunks.get(&id);
                if demote_docs {
                    if let Some(r) = raw {
                        multiplier *= file_type_score_multiplier(&r.file);
                    }
                }
                // Issue #72: apply the mode-aware doc/source penalty BEFORE
                // top_k truncation.
                if let Some(r) = raw {
                    // #12809: includes the test-report factor.
                    multiplier *= self.document_multiplier(&r.file, intent, effective_mode);
                }
                // Issues #117 / #122: Definition-intent structural/function boost.
                if !struct_boost_tokens.is_empty() {
                    if let Some(r) = raw {
                        let eligible = is_struct_definition_chunk_type(&r.chunk_type)
                            || is_function_definition_chunk_type(&r.chunk_type);
                        if eligible {
                            if let Some(name) = r.function_name.as_deref() {
                                let name_lower = name.to_ascii_lowercase();
                                if struct_boost_tokens
                                    .iter()
                                    .any(|t| name_lower.contains(t.as_str()))
                                {
                                    multiplier *= STRUCT_DEFINITION_BOOST;
                                }
                            }
                        }
                    }
                }
                // Branch-modified file boost (issue #122).
                if let (Some(set), Some(r)) = (branch_files, raw) {
                    if set.contains(normalize_path(&r.file)) {
                        multiplier *= branch_boost;
                    }
                }
                (id, score * multiplier)
            })
            .collect();
        adjusted.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(adjusted)
    }

    /// Issue #20: when intent is Definition, Unknown or Keyword, inject the
    /// exact-name entity hit as the rank-1 BM25 result.
    ///
    /// Why: keeps the RRF lane seeing a strong signal even when the literal
    /// token didn't tokenize (e.g. underscore-heavy names).
    /// What: scoped to three intents; when an entity match is found, dedupes
    /// any prior occurrence and prepends a synthetic `(id, beta * 1.5)` pair.
    /// Test: covered by `test_entity_exact_match_struct_ranks_first`,
    /// `test_entity_exact_match_bare_word_ranks_first_under_keyword`.
    async fn inject_entity_exact_match(
        &self,
        intent: &QueryIntent,
        query_text: &str,
        beta: f32,
        bm25_results: &mut Vec<(String, f32)>,
    ) {
        // #9027: a bare word that was Unknown is now Keyword; keep its boost.
        if !(matches!(intent, QueryIntent::Definition) || intent.is_balanced()) {
            return;
        }
        let Some(hit) = self.entity_exact_match(query_text).await else {
            return;
        };
        let injected_score = beta * 1.5;
        bm25_results.retain(|(id, _)| id != &hit);
        bm25_results.insert(0, (hit, injected_score));
    }

    /// MMR diversity pass over the RRF-fused candidate list.
    ///
    /// Why: re-ranks so adjacent near-duplicates don't crowd the top-k.
    /// λ = `DEFAULT_LAMBDA` (0.5) balances relevance vs diversity.
    /// What: snapshots the embedding cache; falls back to input order when
    /// the cache is empty (BM25-only mode).
    /// Test: covered indirectly by every search integration test.
    async fn apply_mmr_rerank(
        &self,
        fused_raw: Vec<(String, f32)>,
        top_k: usize,
    ) -> Vec<(String, f32)> {
        let emb_map = self.chunk_embeddings.read().await;
        if emb_map.is_empty() {
            return fused_raw;
        }
        // Snapshot only the candidate embeddings out of the LRU. `peek` avoids
        // promoting entries on read.
        let snapshot: HashMap<String, Vec<f32>> = fused_raw
            .iter()
            .filter_map(|(id, _)| emb_map.peek(id).map(|v| (id.clone(), v.clone())))
            .collect();
        drop(emb_map);
        crate::core::mmr::mmr_rerank(
            fused_raw,
            &snapshot,
            crate::core::mmr::DEFAULT_LAMBDA,
            top_k,
        )
    }
}
