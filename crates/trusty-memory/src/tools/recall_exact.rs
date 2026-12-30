//! Exact lookup in the recall tools: the final cut and what the caller reads
//! about it (#14232).
//!
//! Why: the tools demote, lift rulings and apply `min_score` after the engine
//! ranked its window, so the place of an exact match is given here, last.
//! What: [`literals_arg`] reads the optional `literals`, [`weigh_holders`]
//! demotes the exact matches as the hits are, [`cut`] applies the floor and
//! `top_k` around them, and [`annotate_exact`] marks the rows.
//! [`follow_the_cap`] keeps the counts true when the size cap drops rows.
//! Test: `tests/recall_exact_surfaces_14232.rs`,
//! `tests/recall_exact_reports_14232.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::bm25_lane::BM25Hit;
use crate::engine::embed::Embedder;
use crate::engine::retrieval::{
    CrossPalaceRecall, CrossPalaceResult, ExactContext, ExactMatch, ExactPalaces,
    FIRST_MATCH_LAYER, PalaceHandle, RecallResult, SurfaceQuery, TextSearchReason,
    TextSearchReport, recall_across_palaces_reporting, recall_windows_across, recount_shown,
};
use crate::service::recall_stream::RecallCoverage;

use super::bm25::fuse_bm25_into_recall;
use super::recall_projection::FIRST_FILTERABLE_LAYER;
use super::recall_rank::{demote_stale_snapshots_across, temporal_weight};
use super::recall_rulings::RulingsFold;
use super::recall_supersede::{
    SUPERSEDED_WEIGHT, SupersessionLookup, Supersessions, supersessions_across,
};
use super::recall_supersede_view::{annotate_response, settle_superseded};

/// Read the optional `literals` argument: a list of strings.
///
/// Why: a value of another type must not be read as "no literals", which would
/// answer without the search the caller asked for.
/// Test: `literals_must_be_a_list_of_strings`.
pub(crate) fn literals_arg(args: &Value, tool: &str) -> Result<Option<Vec<String>>> {
    let list = match args.get("literals") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value.as_array(),
    };
    list.and_then(|items| {
        let strings = items.iter().map(|i| i.as_str().map(str::to_string));
        strings.collect::<Option<Vec<_>>>()
    })
    .map(Some)
    .ok_or_else(|| anyhow!("{tool}: 'literals' must be an array of strings"))
}

/// Fuse the lexical lane into `results`, cutting no exact match.
///
/// Why: the fusion cuts to `window`, before the exact matches have a place.
pub(crate) fn fuse_uncut(
    results: &mut Vec<RecallResult>,
    hits: &[BM25Hit],
    window: usize,
    exact: &ExactContext,
) {
    let keep = if exact.is_on() {
        window.max(results.len())
    } else {
        window
    };
    fuse_bm25_into_recall(results, hits, keep);
}

/// Demote the exact matches by the rules that demote the hits.
pub(crate) fn weigh_holders(exact: &mut ExactContext, now: DateTime<Utc>, sup: &Supersessions) {
    exact.reweigh(|drawer| {
        let replaced = if sup.contains_key(&drawer.id) {
            SUPERSEDED_WEIGHT
        } else {
            1.0
        };
        temporal_weight(drawer, now) * replaced
    });
}

/// Apply `min_score` and `top_k`, with a place for each exact match.
///
/// What: `kept` names the lifted rulings. Returns how many hits the floor
/// removed; an exact match that keeps its place is not one of them.
/// Test: `n7_an_aged_status_note_is_returned_on_every_surface`.
pub(crate) fn cut(
    results: &mut Vec<RecallResult>,
    exact: &ExactContext,
    min_score: Option<f32>,
    top_k: usize,
    kept: &[Uuid],
) -> usize {
    let below: Vec<Uuid> = results
        .iter()
        .filter(|r| {
            r.layer >= FIRST_FILTERABLE_LAYER && min_score.is_some_and(|floor| r.score < floor)
        })
        .map(|r| r.drawer.id)
        .collect();
    *results = exact.place(std::mem::take(results), min_score, top_k, kept);
    let left: HashSet<Uuid> = results.iter().map(|r| r.drawer.id).collect();
    below.iter().filter(|id| !left.contains(id)).count()
}

/// Put the exact matches and `text_search` on a single-palace response.
///
/// Why: a rulings palace is part of the answer, but not of the store the
/// counts are about.
/// What: marks the rows, the folded rulings among them, and counts what is
/// shown. The state is `partial` when the supersession lookup failed, or when
/// a rulings palace was not fully checked for the literals. With exact lookup
/// off it does nothing, so the response claims no search.
/// Test: `a_ruling_in_another_store_that_holds_the_number_is_returned`,
/// `a_missing_rulings_palace_makes_the_report_partial`.
pub(crate) fn report_exact(
    out: &mut Value,
    exact: ExactContext,
    shown: &[Uuid],
    unverified: bool,
    rulings: &RulingsFold,
) {
    if !exact.is_on() {
        return;
    }
    let of_ruling = |id: Uuid| rulings.exact.get(&id).cloned().unwrap_or_default();
    annotate_exact(out, |id| match rulings.owners.contains_key(&id) {
        true => of_ruling(id),
        false => exact.exact_match(id),
    });
    let Some(mut report) = exact.into_report(shown.iter().copied()) else {
        return;
    };
    if unverified {
        report.add_reason(TextSearchReason::SupersessionLookupFailed);
    }
    if rulings.exact_unsure && !(report.exact.is_empty() && report.skipped.is_empty()) {
        report.add_reason(TextSearchReason::PalaceNotSearched);
    }
    let named = shown.iter().filter(|id| rulings.owners.contains_key(*id));
    for held in named.flat_map(|id| of_ruling(*id)) {
        report.name_ruling(&held.literal);
    }
    write_report(out, &report);
}

/// Add `text_search` to `out`, and flag replaced holders it could not check.
///
/// What: a failed supersession lookup of the exact matches sets the existing
/// `supersession_unverified` (section 3.2).
/// Test: `every_failure_reaches_the_cross_palace_answer`.
fn write_report(out: &mut Value, report: &TextSearchReport) {
    out["text_search"] = json!(report);
    if replaced_unread(report) {
        out["supersession_unverified"] = json!(true);
    }
}

/// Whether it is unknown which exact matches were replaced.
pub(crate) fn replaced_unread(report: &TextSearchReport) -> bool {
    report.reasons.iter().any(|r| {
        matches!(
            r,
            TextSearchReason::SupersessionLookupFailed
                | TextSearchReason::SupersessionLookupTimedOut
        )
    })
}

/// Mark each row of `out["results"]` that holds a literal with `exact_match`.
///
/// What: `[{"literal", "matched_in"}]`; absent on every other row.
pub(crate) fn annotate_exact(out: &mut Value, matches: impl Fn(Uuid) -> Vec<ExactMatch>) {
    let rows = out.get_mut("results").and_then(Value::as_array_mut);
    for row in rows.into_iter().flatten() {
        let id = row["drawer_id"].as_str().and_then(|s| s.parse().ok());
        let held = id.map(&matches).unwrap_or_default();
        if !held.is_empty() {
            row["exact_match"] = json!(held);
        }
    }
}

/// In which order the size cap keeps the `rows` that are not `protected`.
///
/// Why (#14232): section 3.4 of the design holds in the answer the caller
/// gets, so the cap cuts by the same order: one row for each literal, then the
/// other exact matches, then the rest.
/// What: per row its place in that order, `None` for a protected one, and how
/// many rows are the first of a literal. A protected row serves no literal: it
/// may be a ruling of another store.
/// Test: `the_size_cap_keeps_the_first_row_of_each_literal`,
/// `the_size_cap_drops_rows_without_an_exact_match_first`.
pub(crate) fn rank_for_the_cap(
    rows: &[Value],
    protected: impl Fn(&Value) -> bool,
) -> (Vec<Option<usize>>, usize) {
    let mut served: HashSet<&str> = HashSet::new();
    let mut classes: [Vec<usize>; 3] = Default::default();
    for (at, row) in rows.iter().enumerate() {
        if protected(row) {
            continue;
        }
        let held = row.get("exact_match").and_then(Value::as_array);
        let mut class = 2;
        for literal in held.into_iter().flatten() {
            let first = literal["literal"]
                .as_str()
                .is_some_and(|l| served.insert(l));
            class = class.min(if first { 0 } else { 1 });
        }
        classes[class].push(at);
    }
    let mut ranks = vec![None; rows.len()];
    for (rank, at) in classes.iter().flatten().enumerate() {
        ranks[*at] = Some(rank);
    }
    (ranks, classes[0].len())
}

/// Count `shown` again after the size cap dropped rows of `out`.
///
/// Why: `shown` must say what the caller really gets.
/// What: a row counts for each literal it holds, unless it is a replaced
/// drawer or a ruling of another store, which were never counted as found.
/// Test: `the_size_cap_drops_rows_without_an_exact_match_first`.
pub(crate) fn follow_the_cap(out: &mut Value) {
    let Some(mut report) = out.get_mut("text_search").map(Value::take) else {
        return;
    };
    let own = out.get("resolved_palace").and_then(Value::as_str);
    let rows = out.get("results").and_then(Value::as_array);
    let counted: Vec<&Value> = rows
        .into_iter()
        .flatten()
        .filter(|row| row.get("superseded").is_none())
        .filter(|row| own.is_none() || row["palace_id"].as_str() == own)
        .collect();
    recount_shown(&mut report, |literal| {
        let holds = |row: &&&Value| {
            let held = row.get("exact_match").and_then(Value::as_array);
            held.into_iter().flatten().any(|m| m["literal"] == literal)
        };
        counted.iter().filter(holds).count()
    });
    out["text_search"] = report;
}

/// What the batches of one cross-palace recall found beside their hits.
///
/// Why: `memory_recall_all` and the service's `recall_all` read the edges and
/// the exact matches while a batch's handles are open, and rank once at the
/// end. One type keeps the two from drifting apart.
/// Test: `n1_the_holder_of_a_number_is_first_on_every_surface`,
/// `both_scopes_demote_a_superseded_drawer`.
#[derive(Clone, Default)]
pub(crate) struct AcrossSearch {
    found: Arc<parking_lot::Mutex<(SupersessionLookup, ExactPalaces)>>,
}

/// The final hits of a cross-palace recall.
pub(crate) struct RankedAcross {
    /// The query matches, at most `top_k`.
    pub(crate) results: Vec<CrossPalaceResult>,
    /// mm-T0r: each palace's L0/L1 rows, best first, none also in `results`.
    pub(crate) context: Vec<CrossPalaceResult>,
    sup: Supersessions,
    unverified: bool,
    exact: ExactContext,
}

impl AcrossSearch {
    /// The search for `query`, before any palace is known.
    ///
    /// What: `configured` is [`exact_lookup_configured`]: with the switch on,
    /// an answer without a searched palace still owes a report (#14232).
    /// Test: `a_recall_that_searched_no_palace_says_so_with_the_switch_on`.
    ///
    /// [`exact_lookup_configured`]: crate::engine::retrieval::exact_lookup_configured
    pub(crate) fn for_query(query: &str, configured: bool) -> Self {
        let search = Self::default();
        if configured {
            search.found.lock().1.owe_report(query);
        }
        search
    }

    /// Note, before the search of `handles` starts, that one of them has exact
    /// lookup on: the search can fail or run out of time.
    pub(crate) fn expect(&self, handles: &[Arc<PalaceHandle>], query: &str) -> bool {
        let on = handles.iter().any(|h| h.exact_lookup_enabled());
        if on {
            self.found.lock().1.owe_report(query);
        }
        on
    }

    /// Search one batch of palaces.
    pub(crate) async fn batch(
        &self,
        handles: &[Arc<PalaceHandle>],
        embedder: &Arc<dyn Embedder + Send + Sync>,
        q: &SurfaceQuery<'_>,
    ) -> Result<CrossPalaceRecall> {
        let mut palaces = ExactPalaces::default();
        // #9299: both variants name the palaces whose recall failed.
        let recall = if self.expect(handles, q.query) {
            let (recall, found) = recall_windows_across(handles, embedder, q).await;
            palaces = found;
            recall
        } else {
            for handle in handles {
                palaces.add(handle.id.as_str(), ExactContext::default());
            }
            recall_across_palaces_reporting(handles, embedder, q.query, q.window, q.deep).await?
        };
        self.note(handles, &recall.results, palaces).await;
        Ok(recall)
    }

    /// Keep what a batch found, and read the edges of its hits (#9421).
    pub(crate) async fn note(
        &self,
        handles: &[Arc<PalaceHandle>],
        results: &[CrossPalaceResult],
        palaces: ExactPalaces,
    ) {
        let edges = supersessions_across(handles, results).await;
        let mut found = self.found.lock();
        found.0.absorb(edges);
        found.1.absorb(palaces);
    }

    /// Demote, place the exact matches and cut the merged hits to `top_k`.
    ///
    /// What: superseded drawers leave the list first (#10609), unless this is
    /// a historical search. Any palace the coverage counts as not searched
    /// makes the report `partial`. mm-T0r: the L0/L1 rows are set aside
    /// before the cut, so `top_k` counts query matches, and come back in
    /// `context` without any drawer the matches already show.
    /// Test: `a_palace_not_searched_makes_recall_all_partial`,
    /// `recall_all_counts_matches_only_and_returns_the_context_apart`.
    pub(crate) fn rank(
        &self,
        mut results: Vec<CrossPalaceResult>,
        coverage: &RecallCoverage,
        include_superseded: bool,
        top_k: usize,
    ) -> RankedAcross {
        let (lookup, palaces) = std::mem::take(&mut *self.found.lock());
        let failed = [&coverage.open_failed[..], &coverage.search_failed[..]].concat();
        let others = coverage.palaces_not_searched() > failed.len();
        let mut exact = palaces.finish(&failed, others);
        let mut sup = lookup.edges;
        let now = Utc::now();
        exact.share_replacements(&mut sup);
        settle_superseded(&mut results, &mut sup, include_superseded);
        // #8246: the merged list gets the same snapshot demotion, then the cut.
        demote_stale_snapshots_across(&mut results, now, &sup);
        let (mut results, mut context): (Vec<_>, Vec<_>) = results
            .into_iter()
            .partition(|r| r.result.layer >= FIRST_MATCH_LAYER);
        if exact.is_on() {
            weigh_holders(&mut exact, now, &sup);
            results = place_across(results, &exact, top_k);
        } else {
            results.truncate(top_k);
        }
        let shown: HashSet<Uuid> = results.iter().map(|r| r.result.drawer.id).collect();
        context.retain(|c| !shown.contains(&c.result.drawer.id));
        RankedAcross {
            results,
            context,
            sup,
            unverified: lookup.unverified,
            exact,
        }
    }
}

impl RankedAcross {
    /// Tag the replaced rows of `out` (#10609), mark the exact matches and add
    /// `text_search`. Nothing about exact matches when it is switched off.
    pub(crate) fn annotate(self, out: &mut Value) {
        annotate_response(out, &self.sup, self.unverified);
        if !self.exact.is_on() {
            return;
        }
        annotate_exact(out, |id| self.exact.exact_match(id));
        let shown = self.results.iter().map(|r| r.result.drawer.id);
        if let Some(mut report) = self.exact.into_report(shown) {
            if self.unverified {
                report.add_reason(TextSearchReason::SupersessionLookupFailed);
            }
            write_report(out, &report);
        }
    }
}

/// The final cut of a cross-palace recall; each hit keeps its palace.
fn place_across(
    results: Vec<CrossPalaceResult>,
    exact: &ExactContext,
    top_k: usize,
) -> Vec<CrossPalaceResult> {
    let mut owners = HashMap::new();
    let mut hits = Vec::with_capacity(results.len());
    for r in results {
        owners.insert(r.result.drawer.id, r.palace_id);
        hits.push(r.result);
    }
    let placed = exact.place(hits, None, top_k, &[]);
    let owned = placed.into_iter().filter_map(|result| {
        let id = result.drawer.id;
        let palace_id = owners
            .remove(&id)
            .or_else(|| exact.owner(id).map(str::to_string));
        if palace_id.is_none() {
            // As in `attribute_hits`: never guess a palace.
            tracing::error!(drawer = %id, "#14232: a hit has no source palace; dropped");
        }
        palace_id.map(|palace_id| CrossPalaceResult { palace_id, result })
    });
    owned.collect()
}

#[cfg(test)]
mod recall_exact_tests {
    use super::*;

    /// Section 7 "Failures" on `memory_recall_all` and the chat's recall_all.
    #[test]
    fn every_failure_reaches_the_cross_palace_answer() {
        use TextSearchReason as R;
        for (reason, state) in [
            (R::DrawersUnreadable, "partial"),
            (R::SimilarityLookupFailed, "partial"),
            (R::SupersessionLookupTimedOut, "partial"),
            (R::LiteralSkipped, "partial"),
            (R::IndexIncomplete, "partial"),
            // The only palace searched gave no answer.
            (R::ScanTimedOut, "failed"),
        ] {
            let mut report = TextSearchReport::default();
            report.add_reason(reason);
            let mut palaces = ExactPalaces::default();
            palaces.add("project-a", ExactContext::of_report(report));
            let search = AcrossSearch::default();
            search.found.lock().1.absorb(palaces);
            let ranked = search.rank(Vec::new(), &RecallCoverage::default(), false, 5);
            let mut out = json!({ "results": [] });
            ranked.annotate(&mut out);
            assert_eq!(out["text_search"]["state"], state, "{reason:?}: {out:#}");
            assert_eq!(out["text_search"]["reasons"], json!([reason]));
            let unread = reason == R::SupersessionLookupTimedOut;
            assert_eq!(out.get("supersession_unverified").is_some(), unread);
        }
    }

    #[test]
    fn literals_must_be_a_list_of_strings() {
        let read = |v: Value| literals_arg(&json!({ "literals": v }), "memory_recall");
        assert_eq!(read(Value::Null).expect("absent"), None);
        assert_eq!(read(json!([])).expect("empty"), Some(vec![]));
        assert_eq!(
            read(json!(["#5290"])).expect("one"),
            Some(vec!["#5290".to_string()])
        );
        assert!(read(json!("#5290")).is_err());
        assert!(read(json!([5290])).is_err());
    }
}
