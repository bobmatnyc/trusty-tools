//! `MemoryService` recall: per-palace and cross-palace, ranked (#8246).
//!
//! Why: the chat tools and chat context injection ran their own recall and
//! skipped the stale-snapshot demotion every MCP recall applies (#8246 review).
//! Routing them through these methods gives one ranked recall per shape. Split
//! out of `core.rs`, which sat at the 500-SLOC cap.
//! What: [`MemoryService::recall_ranked`] (vector + BM25 over a widened
//! window, demoted, cut to `top_k`), [`MemoryService::recall`] (its JSON rows),
//! and [`MemoryService::recall_all`] (the cross-palace fan-out, demoted, with
//! the ADR-0071 coverage report). No user-scope rulings leg here: the
//! per-palace surfaces return a bare JSON array, which has nowhere to report
//! a failed rulings palace.
//! #10609 (ADR-0074, D83): every method here leaves superseded drawers out; the
//! historical opt-in is an MCP argument, not a service one.
//! Test: `demotion_applies_on_every_recall_surface`
//! (`tests/recall_temporal_rank.rs`); `recall_entry_json_hoists_drawer_fields`;
//! `recall_all_never_opens_an_empty_palace` (#9141).

use crate::engine::retrieval::{
    CrossPalaceResult, ExactMatch, RecallResult, RecallScope, SurfaceQuery, TextSearchReason,
    TextSearchReport, TextSearchState, exact_lookup_configured, recall_window, shared_embedder,
    split_context,
};
use serde_json::{Value, json};

use super::core::MemoryService;
use super::helpers::recall_entry_json;
use super::recall_stream::{RecallAllScope, recall_all_scoped};
use super::types::{ServiceError, ServiceResult};
// #14232: exact matches keep their place through the demotion and the cut.
use crate::tools::recall_exact::{AcrossSearch, cut, fuse_uncut, replaced_unread, weigh_holders};
use crate::tools::recall_rank::{demote_stale_snapshots, ranking_window};
// #9421: superseded drawers rank below their replacements here too.
use crate::tools::recall_supersede::supersessions_for;
// #10609 (ADR-0074): these surfaces exclude superseded drawers, with no opt-in.
use crate::tools::recall_supersede_view::settle_superseded;

/// A ranked per-palace recall and what it could not check (#14232).
///
/// Why: a bare list cannot say that a number was not found, or that some
/// memories could not be checked.
#[derive(Debug, Default)]
pub(crate) struct RankedRecall {
    /// The query matches, at most `top_k` (mm-T0r).
    pub(crate) hits: Vec<RankedHit>,
    /// mm-T0r: the L0 identity and L1 essential rows, which take no `top_k`
    /// slot; none of them is also in `hits`.
    pub(crate) context: Vec<RecallResult>,
    /// `None` with exact lookup off.
    pub(crate) text_search: Option<TextSearchReport>,
    /// #10609: replaced drawers may be among the hits.
    pub(crate) supersession_unverified: bool,
}

/// One hit, and the literals of the question it holds.
#[derive(Debug)]
pub(crate) struct RankedHit {
    pub(crate) result: RecallResult,
    pub(crate) exact_match: Vec<ExactMatch>,
}

impl MemoryService {
    /// Per-palace recall, ranked: the hits every non-MCP recall surface shows.
    ///
    /// Why: the chat `recall_memories` tool and the chat context injection
    /// called the retrieval layer directly and so skipped demotion (#8246).
    /// What: opens the palace with the bounded recall open (#11255: past the
    /// open wait it fails with `ServiceError::PalaceOpening`), runs the
    /// shallow or deep vector recall and the
    /// optional BM25 lane over a [`ranking_window`] of candidates, RRF-fuses
    /// them, demotes stale snapshots, and cuts to `top_k` query matches
    /// (mm-T0r: the L0/L1 context rows are not in this list).
    /// #14232: [`Self::recall_ranked_checked`] without its report. The list
    /// cannot carry the report, so an incomplete text search is logged.
    /// Test: `demotion_applies_on_every_recall_surface`,
    /// `chat_recall_memories_answers_palace_opening_for_a_stalled_open`.
    pub async fn recall_ranked(
        &self,
        id: &str,
        query: &str,
        top_k: usize,
        deep: bool,
    ) -> ServiceResult<Vec<RecallResult>> {
        let ranked = self.recall_ranked_checked(id, query, top_k, deep).await?;
        if let Some(report) = &ranked.text_search
            && report.state != TextSearchState::Ok
        {
            tracing::warn!(
                palace = id,
                reasons = ?report.reasons,
                "#14232: the text search did not check every memory"
            );
        }
        Ok(ranked.hits.into_iter().map(|h| h.result).collect())
    }

    /// The ranked recall, with the text search report.
    ///
    /// Why/What: the chat surfaces show `text_search.note`, the same sentence
    /// the MCP tools return.
    /// Test: `the_chat_tool_returns_the_report_beside_the_rows`.
    pub(crate) async fn recall_ranked_checked(
        &self,
        id: &str,
        query: &str,
        top_k: usize,
        deep: bool,
    ) -> ServiceResult<RankedRecall> {
        // #11255: a cold open runs off the worker, bounded by the open wait.
        let handle = crate::tools::recall_open::open_for_recall(&self.state, id)
            .await
            .map_err(|e| super::core_kg::open_failure(id, &e))?;
        // #8246: fetch past `top_k` so demotion can lift a hit over the cut.
        let window = ranking_window(top_k, None);
        let everywhere = RecallScope::All;
        let search = SurfaceQuery {
            query,
            literals: None,
            scope: &everywhere,
            window,
            deep,
            include_superseded: false,
        };
        let recalled = async {
            let embedder = shared_embedder().await?;
            recall_window(&handle, embedder.as_ref(), &search).await
        };
        let (results, mut exact) = recalled
            .await
            .map_err(|e: anyhow::Error| ServiceError::internal(format!("recall: {e:#}")))?;
        // mm-T0r (Bob's ruling): `top_k` counts query matches; the L0/L1 rows
        // are set aside before the fusion and the cut.
        let (mut results, mut context) = split_context(results);
        // #5036: the lexical lane, keyed on the RESOLVED palace id, never the
        // caller's slug — `open_handle` follows aliases. `fuse_bm25_into_recall`
        // only BOOSTS drawers the vector lane already returned, so it has no
        // scaling constant that can degenerate on an empty surviving set.
        if let Some(hits) =
            crate::tools::bm25::bm25_search_optional(&self.state, handle.id.as_str(), query, window)
                .await
        {
            fuse_uncut(&mut results, &hits, window, &exact);
        }
        // #8246: same stale-snapshot demotion as the MCP recall handlers.
        let both: Vec<RecallResult> = results.iter().chain(&context).cloned().collect();
        let lookup = supersessions_for(&handle, &both).await;
        let mut sup = lookup.edges;
        exact.share_replacements(&mut sup);
        // #10609: a replaced fact never reaches the chat or in-process caller.
        settle_superseded(&mut results, &mut sup, false);
        settle_superseded(&mut context, &mut sup, false);
        let now = chrono::Utc::now();
        demote_stale_snapshots(&mut results, now, &sup);
        demote_stale_snapshots(&mut context, now, &sup);
        if exact.is_on() {
            weigh_holders(&mut exact, now, &sup);
            cut(&mut results, &exact, None, top_k, &[]);
        } else {
            results.truncate(top_k);
        }
        let hits: Vec<RankedHit> = results
            .into_iter()
            .map(|result| RankedHit {
                exact_match: exact.exact_match(result.drawer.id),
                result,
            })
            .collect();
        let shown: Vec<_> = hits.iter().map(|h| h.result.drawer.id).collect();
        context.retain(|r| !shown.contains(&r.drawer.id));
        let mut text_search = exact.into_report(shown);
        if lookup.unverified
            && let Some(report) = &mut text_search
        {
            report.add_reason(TextSearchReason::SupersessionLookupFailed);
        }
        Ok(RankedRecall {
            hits,
            context,
            supersession_unverified: lookup.unverified
                || text_search.as_ref().is_some_and(replaced_unread),
            text_search,
        })
    }

    /// Per-palace recall (semantic search), optionally with deep retrieval.
    ///
    /// Why: one JSON row shape for callers that want flattened drawers.
    /// What: [`Self::recall_ranked`], each hit as a `recall_entry_json` row
    /// (the issue #69 shape).
    /// Test: `recall_entry_json_hoists_drawer_fields`.
    pub async fn recall(
        &self,
        id: &str,
        query: &str,
        top_k: usize,
        deep: bool,
    ) -> ServiceResult<Value> {
        let results = self.recall_ranked(id, query, top_k, deep).await?;
        let payload: Vec<Value> = results.into_iter().map(recall_entry_json).collect();
        Ok(json!(payload))
    }

    /// Cross-palace recall over the default (resident) scope.
    ///
    /// Why (#9299, ADR-0071 D1): the default no longer opens palaces; this
    /// keeps the old signature for in-process callers.
    /// What: [`Self::recall_all_scoped`] with [`RecallAllScope::Resident`].
    /// Test: `default_scope_opens_no_palace_and_keeps_the_resident_set`.
    pub async fn recall_all(&self, query: &str, top_k: usize, deep: bool) -> Value {
        self.recall_all_scoped(query, top_k, deep, RecallAllScope::Resident)
            .await
    }

    /// Cross-palace recall over `scope`, with the coverage report.
    ///
    /// Why: shared by the chat `memory_recall_all` tool and in-process callers;
    /// one fan-out-merge path avoids drift. #9299 (ADR-0071 D4): the response
    /// says how much of the estate it searched, so it moved from a bare array
    /// to an object.
    /// What: runs `recall_all_scoped` over a [`ranking_window`] of candidates,
    /// demotes stale snapshots (#8246) and superseded drawers (#9421) in either
    /// scope, cuts to `top_k` query matches, and returns
    /// `{"results": [...], "context": [...]}` plus the D4 coverage fields;
    /// `context` holds the L0/L1 rows (mm-T0r). Each hit carries its
    /// palace id. A listing or search error returns `{"error": ...}`.
    /// Test: `demotion_applies_on_every_recall_surface`;
    /// `open_failure_is_reported_on_every_surface`;
    /// `recall_all_returns_open_palaces_to_baseline`;
    /// `both_scopes_demote_a_superseded_drawer` (#9421 on both scopes).
    pub async fn recall_all_scoped(
        &self,
        query: &str,
        top_k: usize,
        deep: bool,
        scope: RecallAllScope,
    ) -> Value {
        let window = ranking_window(top_k, None);
        // #9421: per-batch edge reads, as in `memory_recall_all`. #9299: the
        // batches come from either scope; both demote the merged list below.
        let found = AcrossSearch::for_query(query, exact_lookup_configured());
        let everywhere = RecallScope::All;
        let search = SurfaceQuery {
            query,
            literals: None,
            scope: &everywhere,
            window,
            deep,
            include_superseded: false,
        };
        let outcome = recall_all_scoped(&self.state, scope, "recall_all", window, |handles| {
            let found = found.clone();
            async move {
                let embedder = shared_embedder().await?;
                found.batch(&handles, &embedder, &search).await
            }
        })
        .await;
        match outcome {
            Ok(outcome) => {
                // #8246: same demotion as `memory_recall_all`, then the cut.
                let ranked = found.rank(outcome.results, &outcome.coverage, false, top_k);
                let row = |r: &CrossPalaceResult| {
                    json!({
                        "palace_id": r.palace_id,
                        "drawer_id": r.result.drawer.id.to_string(),
                        "content": r.result.drawer.content(),
                        "importance": r.result.drawer.importance,
                        "tags": r.result.drawer.tags,
                        "score": r.result.score,
                        "layer": r.result.layer,
                    })
                };
                let rows: Vec<Value> = ranked.results.iter().map(row).collect();
                // mm-T0r: the L0/L1 rows, apart from the `top_k` matches.
                let context: Vec<Value> = ranked.context.iter().map(row).collect();
                let mut out = serde_json::Map::new();
                out.insert("results".into(), json!(rows));
                out.insert("context".into(), json!(context));
                outcome.coverage.insert_into(scope, &mut out);
                let mut out = Value::Object(out);
                ranked.annotate(&mut out);
                out
            }
            Err(e) => json!({ "error": format!("recall_across_palaces: {e:#}") }),
        }
    }
}
