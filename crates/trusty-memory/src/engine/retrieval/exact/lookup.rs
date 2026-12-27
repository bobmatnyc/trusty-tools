//! One recall with exact lookup: scan, vector lane, scores, report (#14232).
//!
//! Why: every recall path must find a drawer that holds the number or name
//! asked for, so the steps live in the engine, behind all of them.
//! What: [`look_up`] runs section 3.1 of the hybrid recall design up to the
//! ranked window and returns it with the [`ExactMatches`] and the report. The
//! caller then demotes, floors and calls [`ExactMatches::place`].
//! Test: `recall_tests`, `failure_tests`.

use std::collections::{HashMap, HashSet};
#[cfg(feature = "server")]
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use uuid::Uuid;

use super::literal::Literal;
use super::place::{ExactMatches, ScoredHolder};
use super::question::Question;
use super::report::{LiteralCount, Searched, TextSearchReason, TextSearchReport};
use super::scan::{Holder, SCAN_BUDGET, Scan, run_scan};
use crate::engine::embed::Embedder;
use crate::engine::retrieval::candidates::ScoreOn;
use crate::engine::retrieval::embedder::embed_query;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::l1::merge_lane;
use crate::engine::retrieval::layers::{
    expand_query, l2_by_vector, l3_by_vector, rank_order, rank_score,
};
use crate::engine::retrieval::scope::RecallScope;
use crate::engine::retrieval::superseded_edges::{ResolvedEdges, resolved_edges};
use crate::engine::retrieval::types::RecallResult;

/// Boost of a rare exact match: the closet boost (0.15) plus 0.30, which
/// stands in for the short-id boost and never adds to it.
const EXACT_BOOST: f32 = 0.15 + 0.30;

/// Longest a recall waits to learn which exact matches were replaced.
const SUPERSESSION_BUDGET: Duration = Duration::from_millis(200);

/// What happens to a holder that another drawer replaced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Replaced {
    /// Left out of the answer, and counted.
    #[default]
    LeaveOut,
    /// Returned after the live holders.
    Include,
    /// Left where the vector search ranked it, for a caller that settles
    /// replaced drawers itself.
    AsRanked,
}

/// Time limits of the lookups beside the vector search.
#[derive(Debug, Clone, Copy)]
pub(super) struct Budgets {
    pub(super) scan: Duration,
    pub(super) supersession: Duration,
}

impl Budgets {
    /// The limits outside the tests of this crate.
    /// Test: `the_production_limits_are_those_of_the_design`.
    pub(super) const fn production() -> Self {
        Self {
            scan: SCAN_BUDGET,
            supersession: SUPERSESSION_BUDGET,
        }
    }
}

impl Default for Budgets {
    fn default() -> Self {
        // #14232: a slow test host must not decide a report. The tests of the
        // limits set their own.
        if cfg!(test) {
            let ample = Duration::from_secs(60);
            return Self {
                scan: ample,
                supersession: ample,
            };
        }
        Self::production()
    }
}

/// One recall to run with exact lookup.
pub(super) struct Lookup<'a> {
    pub(super) handle: &'a PalaceHandle,
    pub(super) query: &'a str,
    /// Literals the caller read from a longer text.
    pub(super) literals: Option<&'a [String]>,
    pub(super) scope: &'a RecallScope,
    /// Hits the vector lane and the window keep.
    pub(super) top_k: usize,
    pub(super) deep: bool,
    pub(super) replaced: Replaced,
    pub(super) budgets: Budgets,
    /// Score on the blocking pool, holding this handle (#12757).
    #[cfg(feature = "server")]
    pub(super) pooled: Option<Arc<PalaceHandle>>,
}

impl Lookup<'_> {
    fn question(&self) -> Question {
        match self.literals {
            Some(supplied) => Question::with_supplied(self.query, supplied),
            None => Question::parse(self.query),
        }
    }

    async fn scan(&self, question: &Question) -> Result<Scan, TextSearchReason> {
        if question.literals.is_empty() {
            return Ok(Scan::default());
        }
        run_scan(
            self.handle,
            self.scope,
            &question.literals,
            self.budgets.scan,
        )
        .await
    }

    fn score_on(&self) -> ScoreOn {
        #[cfg(feature = "server")]
        if let Some(handle) = &self.pooled {
            return ScoreOn::BlockingPool(Arc::clone(handle));
        }
        ScoreOn::Caller
    }
}

/// The ranked window of a recall, with what exact lookup knows about it.
#[derive(Debug)]
pub(crate) struct ExactWindow {
    /// Best first, not cut: the merged vector answer with every rare exact
    /// match in it.
    pub(crate) ranked: Vec<RecallResult>,
    pub(crate) matches: ExactMatches,
    pub(crate) report: TextSearchReport,
}

/// The lookups made for the holders. An `Err` is a failure, never "nothing".
pub(super) struct HolderFacts {
    /// Similarity by drawer id; a drawer without a vector is absent.
    pub(super) similarity: Result<HashMap<Uuid, f32>>,
    pub(super) replaced: Result<ResolvedEdges, TextSearchReason>,
}

/// Run one recall with exact lookup.
///
/// Why: see the module doc.
/// What: the literals come from the raw question. The scan runs beside the
/// embedding. A failure of the scan or of a lookup lands in the report and
/// the other hits are still returned; a failure of the embedding or of the
/// vector search is an error, as in a recall without exact lookup.
/// Test: `recall_tests`, `failure_tests`.
pub(super) async fn look_up(l: &Lookup<'_>, embedder: &dyn Embedder) -> Result<ExactWindow> {
    let question = l.question();
    let expanded = expand_query(l.query);
    let (scan, vector) = tokio::join!(
        l.scan(&question),
        embed_query(l.handle, embedder, &expanded)
    );
    let vector = vector?;
    let layer = if l.deep { 3 } else { 2 };
    let lane = match &vector {
        None => Vec::new(),
        // As the lanes do: no hit is asked for, so nothing is searched.
        Some(_) if l.top_k == 0 => Vec::new(),
        Some(v) if l.deep => l3_by_vector(l.handle, v, &expanded, l.scope, l.top_k).await?,
        Some(v) => l2_by_vector(l.handle, l.score_on(), v, &expanded, l.scope, l.top_k).await?,
    };
    let ranked = merge_lane(l.handle, l.scope, lane);
    let known = Similarity::Of(vector.as_deref());
    Ok(finish(l, layer, &question, scan, known, ranked).await)
}

/// What the holders' similarity can be read from.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(super) enum Similarity<'a> {
    /// The question's vector; `None` when there is none, which is a failure.
    Of(Option<&'a [f32]>),
    /// The embedder is still warming up: every similarity is 0 (section 3.3).
    WarmingUp,
}

/// [`look_up`] while the embedder warms up, around hits ranked without it.
///
/// What: the state is `Partial`, because the vector search did not run.
/// Test: `a_warming_recall_finds_the_holder_and_is_partial`.
#[cfg(feature = "server")]
pub(super) async fn look_up_cold(l: &Lookup<'_>, ranked: Vec<RecallResult>) -> ExactWindow {
    let question = l.question();
    let scan = l.scan(&question).await;
    finish(l, 2, &question, scan, Similarity::WarmingUp, ranked).await
}

/// Join the scan and the ranked hits: counts, scores and the report.
/// Test: `a_supersession_lookup_past_its_limit_is_partial`.
pub(super) async fn finish(
    l: &Lookup<'_>,
    layer: u8,
    question: &Question,
    scan: Result<Scan, TextSearchReason>,
    known: Similarity<'_>,
    ranked: Vec<RecallResult>,
) -> ExactWindow {
    let mut report = TextSearchReport {
        skipped: question.skipped.clone(),
        searched: match l.scope {
            RecallScope::All => Searched::Store,
            RecallScope::Room(_) => Searched::Room,
            RecallScope::Wing(_) => Searched::Wing,
        },
        ..TextSearchReport::default()
    };
    if l.handle.drawer_load_degraded {
        report.add_reason(TextSearchReason::DrawersUnreadable);
    }
    if matches!(known, Similarity::WarmingUp) {
        report.add_reason(TextSearchReason::VectorWarmingUp);
    }
    if !question.skipped.is_empty() {
        report.add_reason(TextSearchReason::LiteralSkipped);
    }
    let scan = match scan {
        Ok(scan) => scan,
        Err(reason) => {
            // Unknown, so no count is a zero.
            report.exact = question.literals.iter().map(uncounted).collect();
            report.add_reason(reason);
            return ExactWindow {
                ranked,
                matches: ExactMatches::default(),
                report,
            };
        }
    };
    if scan.rooms_unread {
        report.add_reason(TextSearchReason::RoomsUnreadable);
    }
    let common = common_literals(question, &scan);
    let facts = holder_facts(l, known, &scan, &common, &ranked).await;
    settle(
        l.replaced, layer, question, scan, &common, facts, ranked, report,
    )
}

/// Section 4.4: which literals too many drawers in scope hold.
pub(super) fn common_literals(question: &Question, scan: &Scan) -> Vec<bool> {
    let limit = (scan.live / 500).clamp(3, 20);
    let holders = |at: usize| {
        let holds = |h: &&Holder| h.matched.iter().any(|(l, _)| *l == at);
        scan.holders.iter().filter(holds).count()
    };
    question
        .literals
        .iter()
        .enumerate()
        .map(|(at, l)| !question.literal_only && l.may_be_common() && holders(at) > limit)
        .collect()
}

/// Whether `holder` holds a literal that is not common.
fn is_rare(holder: &Holder, common: &[bool]) -> bool {
    holder.matched.iter().any(|(l, _)| !common[*l])
}

/// Read the similarity and the replacement of the scan's holders.
///
/// What: similarity is read for each rare holder, and for the holders of a
/// common literal only when `ranked` has none of them, because then one of
/// them takes a place.
async fn holder_facts(
    l: &Lookup<'_>,
    known: Similarity<'_>,
    scan: &Scan,
    common: &[bool],
    ranked: &[RecallResult],
) -> HolderFacts {
    let listed: HashSet<Uuid> = ranked.iter().map(|r| r.drawer.id).collect();
    let absent = |literal: usize| {
        !scan.holders.iter().any(|h| {
            listed.contains(&h.drawer.id) && h.matched.iter().any(|(at, _)| *at == literal)
        })
    };
    let absent: Vec<bool> = (0..common.len()).map(absent).collect();
    let scored: Vec<Uuid> = scan
        .holders
        .iter()
        .filter(|h| h.matched.iter().any(|(at, _)| !common[*at] || absent[*at]))
        .map(|h| h.drawer.id)
        .collect();
    let similarity = async {
        match known {
            Similarity::WarmingUp => Ok(HashMap::new()),
            Similarity::Of(Some(v)) => l.handle.vector_store.similarities(v, &scored).await,
            Similarity::Of(None) if scored.is_empty() => Ok(HashMap::new()),
            Similarity::Of(None) => Err(anyhow::anyhow!("the question has no vector")),
        }
    };
    let ids: Vec<Uuid> = scan.holders.iter().map(|h| h.drawer.id).collect();
    let replaced = async {
        if ids.is_empty() {
            return Ok(ResolvedEdges::default());
        }
        let edges = resolved_edges(l.handle, ids);
        match tokio::time::timeout(l.budgets.supersession, edges).await {
            Ok(Ok(edges)) => Ok(edges),
            Ok(Err(e)) => {
                let palace = l.handle.id.as_str();
                tracing::warn!(palace, "#14232: superseded_by lookup failed: {e:#}");
                Err(TextSearchReason::SupersessionLookupFailed)
            }
            Err(_) => Err(TextSearchReason::SupersessionLookupTimedOut),
        }
    };
    let (similarity, replaced) = tokio::join!(similarity, replaced);
    if let Err(e) = &similarity {
        let palace = l.handle.id.as_str();
        tracing::warn!(palace, "#14232: similarity by drawer id failed: {e:#}");
    }
    HolderFacts {
        similarity,
        replaced,
    }
}

/// Score the holders, put the rare ones into `ranked`, and count them all.
///
/// Why: pure, so each failed lookup can be shown to reach the report.
/// What: a drawer without a vector has similarity 0 (section 3.3). When the
/// similarity lookup FAILED, a holder the vector lane found keeps at least
/// that score, and the state is `Partial`. When it is unknown whether a holder
/// was replaced, it is returned, as the recall without exact lookup does, and
/// the state is `Partial`.
/// Test: `a_failed_similarity_lookup_is_partial_and_keeps_the_match`,
/// `a_failed_supersession_lookup_is_partial_and_keeps_the_match`.
#[allow(clippy::too_many_arguments)]
pub(super) fn settle(
    policy: Replaced,
    layer: u8,
    question: &Question,
    scan: Scan,
    common: &[bool],
    facts: HolderFacts,
    mut ranked: Vec<RecallResult>,
    mut report: TextSearchReport,
) -> ExactWindow {
    let similarity = facts.similarity.unwrap_or_else(|_| {
        report.add_reason(TextSearchReason::SimilarityLookupFailed);
        HashMap::new()
    });
    let similarity_known = !report
        .reasons
        .contains(&TextSearchReason::SimilarityLookupFailed);
    let edges = facts.replaced.unwrap_or_else(|reason| {
        report.add_reason(reason);
        ResolvedEdges::default()
    });
    if edges.unread {
        report.add_reason(TextSearchReason::SupersessionLookupFailed);
    }

    let mut counts: Vec<LiteralCount> = question.literals.iter().map(uncounted).collect();
    for ((count, common), plain) in counts.iter_mut().zip(common).zip(scan.plain) {
        count.common = *common;
        count.ids.plain = plain;
    }
    let lane: HashMap<Uuid, f32> = ranked.iter().map(|r| (r.drawer.id, r.score)).collect();
    let mut holders = Vec::with_capacity(scan.holders.len());
    let mut replacements = HashMap::new();
    for holder in scan.holders {
        let id = holder.drawer.id;
        let edge = || edges.edges.get(&id).copied();
        let replacement = holder.drawer.retired_by().or_else(edge);
        let replaced = replacement.is_some();
        replacements.extend(replacement.map(|new| (id, new)));
        for (literal, _) in &holder.matched {
            let ids = &mut counts[*literal].ids;
            if replaced {
                ids.superseded.insert(id);
            } else {
                ids.found.insert(id);
            }
        }
        let rare = is_rare(&holder, common);
        let boost = if rare { EXACT_BOOST } else { 0.0 };
        let own = similarity.get(&id).copied().unwrap_or(0.0);
        let exact = rank_score(own, holder.importance, boost);
        let score = match lane.get(&id) {
            // A common match keeps its ordinary score.
            Some(score) if !rare => *score,
            Some(score) if !similarity_known => exact.max(*score),
            _ => exact,
        };
        holders.push(ScoredHolder {
            result: RecallResult {
                drawer: holder.drawer,
                score,
                layer,
            },
            matched: holder.matched,
            replaced,
        });
        if replaced {
            if policy == Replaced::LeaveOut {
                ranked.retain(|r| r.drawer.id != id);
            }
        } else if rare && let Some(holder) = holders.last() {
            ranked.retain(|r| r.drawer.id != id);
            ranked.push(holder.result.clone());
        }
    }
    if !holders.is_empty() {
        ranked.sort_by(rank_order);
    }
    counts.iter_mut().for_each(LiteralCount::settle);
    report.exact = counts;
    report.write_note();
    ExactWindow {
        ranked,
        matches: ExactMatches {
            holders,
            literals: question
                .literals
                .iter()
                .zip(common)
                .map(|(l, common)| (l.shown.clone(), *common))
                .collect(),
            literal_only: question.literal_only,
            include_replaced: policy == Replaced::Include,
            replacements,
        },
        report,
    }
}

/// `literal` before anything is known about it.
fn uncounted(literal: &Literal) -> LiteralCount {
    LiteralCount {
        literal: literal.shown.clone(),
        ..LiteralCount::default()
    }
}
