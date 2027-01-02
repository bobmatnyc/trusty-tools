//! Recall one palace with exact lookup, and say what was checked (#14232).
//!
//! Why: the frozen recall functions return a plain list, which cannot say
//! whether "nothing found" is true.
//! What: [`recall_with_report`] is the public function. [`recall_checked`] is
//! what the older functions run when the switch is on; they log a state that
//! is not `Ok`.
//! Test: `recall_tests`, `failure_tests`.

use anyhow::Result;
use serde::Serialize;
use uuid::Uuid;

use super::lookup::{Budgets, Lookup, Replaced, look_up};
use super::place::ExactMatches;
use super::question::literal_texts;
use super::report::{TextSearchReport, TextSearchState};
use super::scan::MatchedIn;
use crate::engine::EngineError;
use crate::engine::embed::Embedder;
use crate::engine::palace::RoomType;
use crate::engine::retrieval::embedder::shared_embedder;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::l1::merge_lane;
use crate::engine::retrieval::l1::split_context;
use crate::engine::retrieval::layers::{expand_query, retrieve_l2_scoped, retrieve_l3_scoped};
use crate::engine::retrieval::scope::RecallScope;
use crate::engine::retrieval::types::RecallResult;

/// One recall to make. Build it with [`RecallRequest::new`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RecallRequest {
    pub query: String,
    pub top_k: usize,
    /// Search the deep vector layer.
    pub deep: bool,
    /// Drop ordinary hits that score below this. Exact matches with a place of
    /// their own stay, and so do identity and essential drawers.
    pub min_score: Option<f32>,
    /// Look up these instead of the literals of `query`; see
    /// [`exact_literals`].
    pub literals: Option<Vec<String>>,
    /// Return exact matches that another memory replaced, after the live ones.
    pub include_superseded: bool,
    /// Turn exact lookup on or off for this call; `None` follows the palace.
    pub exact: Option<bool>,
    scope: RecallScope,
}

impl RecallRequest {
    /// Ask `query` of the whole palace and keep `top_k` hits.
    pub fn new(query: impl Into<String>, top_k: usize) -> Self {
        Self {
            query: query.into(),
            top_k,
            deep: false,
            min_score: None,
            literals: None,
            include_superseded: false,
            exact: None,
            scope: RecallScope::All,
        }
    }

    /// Search one room only. The last scope set counts.
    pub fn in_room(mut self, room: RoomType) -> Self {
        self.scope = RecallScope::Room(room);
        self
    }

    /// Search the rooms of one wing only. The last scope set counts.
    pub fn in_wing(mut self, wing: Uuid) -> Self {
        self.scope = RecallScope::Wing(wing);
        self
    }

    /// What the answer does with a holder that was replaced.
    pub(super) fn replaced(&self) -> Replaced {
        if self.include_superseded {
            Replaced::Include
        } else {
            Replaced::LeaveOut
        }
    }

    /// Whether this request looks up exact terms in `handle`.
    pub(super) fn is_exact(&self, handle: &PalaceHandle) -> bool {
        self.exact.unwrap_or_else(|| handle.exact_lookup_enabled())
    }
}

/// A literal a hit holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ExactMatch {
    pub literal: String,
    /// Where in the drawer it stands.
    pub matched_in: MatchedIn,
}

/// One hit of a [`CheckedRecall`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RecallHit {
    pub result: RecallResult,
    /// The literals it holds; empty for a hit found by meaning only.
    pub exact_match: Vec<ExactMatch>,
}

impl RecallHit {
    pub(super) fn new(result: RecallResult, matches: &ExactMatches) -> Self {
        let exact_match = matches
            .matched(result.drawer.id)
            .into_iter()
            .map(|(literal, matched_in)| ExactMatch {
                literal,
                matched_in,
            })
            .collect();
        Self {
            result,
            exact_match,
        }
    }
}

/// The hits of a recall and what the text search behind them checked.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CheckedRecall {
    /// The query matches, at most `top_k` (#14699: no L0/L1 row takes a slot).
    pub hits: Vec<RecallHit>,
    /// #14699: the L0 identity and L1 essential rows, best first, none of
    /// them also in `hits`.
    pub context: Vec<RecallHit>,
    /// `None` when exact lookup is off, so nothing was looked up.
    pub text_search: Option<TextSearchReport>,
}

/// The literals of `prompt`, all of them, in order.
///
/// Why: a caller that shortens a long prompt reads them from the full prompt
/// first and passes them as [`RecallRequest::literals`].
/// Test: `a_question_yields_its_literals_in_order`.
pub fn exact_literals(prompt: &str) -> Vec<String> {
    literal_texts(prompt)
}

/// Recall from one palace and report what the text search checked.
///
/// Why: see the module doc.
/// What: with exact lookup on, the drawers that hold a number or name of the
/// question get a place in the answer, and the report counts them. With it off
/// the hits are those of the recall before it existed and the report is `None`.
/// Test: `recall_tests`, `failure_tests`.
pub async fn recall_with_report(
    handle: &PalaceHandle,
    request: &RecallRequest,
) -> Result<CheckedRecall, EngineError> {
    let embedder = shared_embedder().await?;
    recall_request(handle, embedder.as_ref(), request, Budgets::default())
        .await
        .map_err(EngineError::from_internal)
}

/// [`recall_with_report`] with the embedder and the time limits given.
pub(super) async fn recall_request(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    request: &RecallRequest,
    budgets: Budgets,
) -> Result<CheckedRecall> {
    handle.touch();
    let replaced = request.replaced();
    let found = window(handle, embedder, request, replaced, budgets).await?;
    let (ranked, matches, mut report) = (found.ranked, found.matches, found.report);
    let (ranked, context) = split_context(ranked);
    let placed = matches.place(ranked, request.min_score, request.top_k);
    if let Some(report) = &mut report {
        report.count_shown(placed.iter().map(|r| r.drawer.id));
    }
    handle.log_recall(&request.query, &placed);
    let context = beside(&placed, context);
    let hits = placed.into_iter().map(|r| RecallHit::new(r, &matches));
    Ok(CheckedRecall {
        hits: hits.collect(),
        context: context
            .into_iter()
            .map(|r| RecallHit::new(r, &matches))
            .collect(),
        text_search: report,
    })
}

/// The context rows of `context` that are not among the matches `placed`.
///
/// Why (#14699): a drawer that is a match and an essential row is shown
/// once, as a match.
pub(super) fn beside(placed: &[RecallResult], mut context: Vec<RecallResult>) -> Vec<RecallResult> {
    context.retain(|c| !placed.iter().any(|p| p.drawer.id == c.drawer.id));
    context
}

/// The ranked hits of one palace before the cut.
#[derive(Debug)]
pub(super) struct Window {
    pub(super) ranked: Vec<RecallResult>,
    pub(super) matches: ExactMatches,
    /// `None` with exact lookup off; then no scan ran.
    pub(super) report: Option<TextSearchReport>,
}

/// Run `request` up to the ranked hits.
pub(super) async fn window(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    request: &RecallRequest,
    replaced: Replaced,
    budgets: Budgets,
) -> Result<Window> {
    if !request.is_exact(handle) {
        let query = expand_query(&request.query);
        let (scope, top_k) = (&request.scope, request.top_k);
        let lane = if request.deep {
            retrieve_l3_scoped(handle, embedder, &query, scope, top_k).await?
        } else {
            retrieve_l2_scoped(handle, embedder, &query, scope, top_k).await?
        };
        return Ok(Window {
            ranked: merge_lane(handle, scope, lane),
            matches: ExactMatches::default(),
            report: None,
        });
    }
    let lookup = Lookup {
        handle,
        query: &request.query,
        literals: request.literals.as_deref(),
        scope: &request.scope,
        top_k: request.top_k,
        deep: request.deep,
        replaced,
        budgets,
        #[cfg(feature = "server")]
        pooled: None,
    };
    let found = look_up(&lookup, embedder).await?;
    Ok(Window {
        ranked: found.ranked,
        matches: found.matches,
        report: Some(found.report),
    })
}

/// The exact path of `recall_scoped` and `recall_deep_scoped`.
///
/// Why: their callers rank a window, demote and drop replaced drawers
/// themselves, and may be asked to show them.
/// What: a replaced holder stays where the vector search ranked it. A state
/// that is not `Ok` is logged, because the return type cannot carry it.
/// Test: `the_older_functions_find_the_holder_and_log_a_bad_state`.
pub(in crate::engine::retrieval) async fn recall_checked(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    query: &str,
    scope: &RecallScope,
    top_k: usize,
    deep: bool,
) -> Result<Vec<RecallResult>> {
    let mut request = RecallRequest::new(query, top_k);
    request.deep = deep;
    request.scope = scope.clone();
    let found = window(
        handle,
        embedder,
        &request,
        Replaced::AsRanked,
        Budgets::default(),
    )
    .await?;
    // #14699: `top_k` query matches; the L0/L1 rows follow them.
    let (ranked, context) = split_context(found.ranked);
    let mut placed = found.matches.place(ranked, None, top_k);
    if let Some(report) = &found.report {
        log_state(handle.id.as_str(), report);
    }
    handle.log_recall(query, &placed);
    let context = beside(&placed, context);
    placed.extend(context);
    Ok(placed)
}

/// The exact path of the public functions that return a plain list: a
/// replaced holder is left out, as in [`recall_with_report`].
/// Test: `the_older_functions_find_the_holder_and_log_a_bad_state`.
pub(in crate::engine::retrieval) async fn recall_listed(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    query: &str,
    top_k: usize,
    deep: bool,
) -> Result<Vec<RecallResult>> {
    let mut request = RecallRequest::new(query, top_k);
    request.deep = deep;
    let found = recall_request(handle, embedder, &request, Budgets::default()).await?;
    if let Some(report) = &found.text_search {
        log_state(handle.id.as_str(), report);
    }
    // #14699: one list, as the non-exact path returns it: matches, then
    // context.
    let rows = found.hits.into_iter().chain(found.context);
    Ok(rows.map(|h| h.result).collect())
}

/// Log a text search that did not check everything.
pub(super) fn log_state(palace: &str, report: &TextSearchReport) {
    if report.state != TextSearchState::Ok {
        tracing::warn!(
            palace,
            state = ?report.state,
            reasons = ?report.reasons,
            "#14232: the search for exact matches is incomplete"
        );
    }
}
