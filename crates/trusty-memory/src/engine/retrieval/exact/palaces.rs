//! Recall several palaces with exact lookup, as one answer (#14232).
//!
//! Why: the guarantee and the counts belong to the answer the user reads. One
//! for each palace would let five palaces fill the list with one literal.
//! What: [`recall_with_report_across_palaces`] merges the ranked hits, the
//! exact matches and the reports, counts a drawer id once, then places.
//! Test: `palaces_tests`.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use uuid::Uuid;

use super::lookup::{Budgets, Replaced};
use super::place::ExactMatches;
use super::question::Question;
use super::recall::{RecallHit, RecallRequest, beside, log_state, window};
use super::report::TextSearchReport;
use super::switch::exact_lookup_configured;
use crate::engine::EngineError;
use crate::engine::embed::Embedder;
use crate::engine::retrieval::embedder::shared_embedder;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::l1::split_context;
use crate::engine::retrieval::layers::rank_order;
use crate::engine::retrieval::types::{CrossPalaceRecall, CrossPalaceResult, RecallResult};

/// Palaces recalled at the same time, so at most this many scans run.
pub(super) const PALACES_AT_ONCE: usize = 4;

/// The hits of several palaces and what the text search behind them checked.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CheckedPalaces {
    /// Best first, each with the id of the palace it came from: at most
    /// `top_k` query matches, then (mm-T0r) the L0/L1 rows not among them.
    pub hits: Vec<(String, RecallHit)>,
    /// `None` when exact lookup is off for every palace. When it is on and no
    /// palace could be searched, the state is `Failed`.
    pub text_search: Option<TextSearchReport>,
    /// Palaces whose recall failed; their hits are absent.
    pub failed: Vec<String>,
}

/// [`super::recall_with_report`] over several palaces.
///
/// Why: see the module doc.
/// What: a palace whose recall fails is logged, named in `failed`, and makes
/// the report `Partial`. So does one with exact lookup off beside others that
/// have it on; its ordinary hits are returned. A room or wing scope is
/// resolved in each palace.
/// Test: `palaces_tests`.
pub async fn recall_with_report_across_palaces(
    handles: &[Arc<PalaceHandle>],
    request: &RecallRequest,
) -> Result<CheckedPalaces, EngineError> {
    let embedder = shared_embedder().await?;
    Ok(recall_all(
        handles,
        &embedder,
        request,
        request.replaced(),
        Budgets::default(),
    )
    .await)
}

/// The exact path of `recall_across_palaces_reporting`; replaced holders stay
/// where the vector search ranked them, for its callers to settle.
/// Test: `the_older_cross_palace_function_finds_the_holder`.
pub(in crate::engine::retrieval) async fn across_palaces(
    handles: &[Arc<PalaceHandle>],
    embedder: &Arc<dyn Embedder + Send + Sync>,
    query: &str,
    top_k: usize,
    deep: bool,
) -> Result<CrossPalaceRecall> {
    let mut request = RecallRequest::new(query, top_k);
    request.deep = deep;
    let budgets = Budgets::default();
    let all = recall_all(handles, embedder, &request, Replaced::AsRanked, budgets).await;
    if let Some(report) = &all.text_search {
        log_state("(several)", report);
    }
    let results = all
        .hits
        .into_iter()
        .map(|(palace_id, hit)| CrossPalaceResult {
            palace_id,
            result: hit.result,
        });
    Ok(CrossPalaceRecall {
        results: results.collect(),
        failed: all.failed,
    })
}

pub(super) async fn recall_all(
    handles: &[Arc<PalaceHandle>],
    embedder: &Arc<dyn Embedder + Send + Sync>,
    request: &RecallRequest,
    replaced: Replaced,
    budgets: Budgets,
) -> CheckedPalaces {
    // #14232: without a palace to ask, the setting of the process counts.
    let on = request.exact.unwrap_or_else(|| {
        exact_lookup_configured() || handles.iter().any(|h| h.exact_lookup_enabled())
    });
    let unsearched = |palaces: Vec<String>| {
        let supplied = request.literals.as_deref();
        let question = match supplied {
            Some(supplied) => Question::with_supplied(&request.query, supplied),
            None => Question::parse(&request.query),
        };
        on.then(|| TextSearchReport::of_no_palace(&question, palaces))
    };
    if handles.is_empty() || request.top_k == 0 {
        return CheckedPalaces {
            text_search: unsearched(Vec::new()),
            ..CheckedPalaces::default()
        };
    }
    let mut runs = Vec::with_capacity(handles.len());
    for handle in handles {
        let (handle, embedder, request) =
            (Arc::clone(handle), Arc::clone(embedder), request.clone());
        runs.push(async move {
            handle.touch();
            let found = window(&handle, embedder.as_ref(), &request, replaced, budgets).await;
            (handle.id.as_str().to_string(), found)
        });
    }
    let outcomes: Vec<_> = futures::stream::iter(runs)
        .buffered(PALACES_AT_ONCE)
        .collect()
        .await;

    // The best copy of each drawer, and the palace it came from.
    let mut best: HashMap<Uuid, (String, RecallResult)> = HashMap::new();
    let mut keep = |palace: &str, hit: &RecallResult| {
        let id = hit.drawer.id;
        if best
            .get(&id)
            .is_none_or(|(_, known)| known.score < hit.score)
        {
            best.insert(id, (palace.to_string(), hit.clone()));
        }
    };
    let (mut sets, mut reports) = (Vec::new(), Vec::new());
    let (mut not_searched, mut failed) = (Vec::new(), Vec::new());
    let mut holders_from: HashMap<Uuid, String> = HashMap::new();
    for (palace, found) in outcomes {
        match found {
            Ok(found) => {
                found.ranked.iter().for_each(|hit| keep(&palace, hit));
                for holder in &found.matches.holders {
                    let id = holder.result.drawer.id;
                    holders_from.entry(id).or_insert_with(|| palace.clone());
                }
                sets.push(found.matches);
                match found.report {
                    Some(report) => reports.push((palace, report)),
                    None => not_searched.push(palace),
                }
            }
            Err(e) => {
                tracing::warn!(
                    palace,
                    "#14232: recall across palaces skips a palace: {e:#}"
                );
                not_searched.push(palace.clone());
                failed.push(palace);
            }
        }
    }
    let matches = ExactMatches::merged(sets);
    let mut ranked: Vec<RecallResult> = best.values().map(|(_, hit)| hit.clone()).collect();
    ranked.sort_by(rank_order);
    // mm-T0r: `top_k` query matches; each palace's L0/L1 rows follow them.
    let (ranked, context) = split_context(ranked);
    let mut placed = matches.place(ranked, request.min_score, request.top_k);
    let shown: Vec<Uuid> = placed.iter().map(|r| r.drawer.id).collect();
    let context = beside(&placed, context);
    placed.extend(context);
    let text_search = if reports.is_empty() {
        unsearched(not_searched)
    } else {
        let mut report = TextSearchReport::merged(reports, not_searched);
        report.count_shown(shown);
        Some(report)
    };
    // A placed holder that no list ranked is named by the palace that holds it.
    let palace_of = |id: &Uuid| {
        let ranked = best.get(id).map(|(palace, _)| palace);
        ranked.or_else(|| holders_from.get(id)).cloned()
    };
    let hits = placed.into_iter().filter_map(|result| {
        let palace = palace_of(&result.drawer.id)?;
        Some((palace, RecallHit::new(result, &matches)))
    });
    CheckedPalaces {
        hits: hits.collect(),
        text_search,
        failed,
    }
}
