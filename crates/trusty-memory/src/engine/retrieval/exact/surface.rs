//! Exact lookup for the recall surfaces that rank for themselves (#14232).
//!
//! Why: the tools, the chat and the cross-palace recall fuse, demote and cut
//! after the engine. A guarantee given before those steps is lost in them.
//! What: [`recall_window`] and its siblings return the ranked hits not cut,
//! with an [`ExactContext`]. The surface runs its own steps, then asks the
//! context to place the exact matches and to count what is shown.
//! Test: `surface_tests`; end to end in `tests/recall_exact_surfaces_14232.rs`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use uuid::Uuid;

use super::lookup::{Budgets, ExactWindow, Lookup, Replaced, look_up, look_up_cold};
use super::palaces::PALACES_AT_ONCE;
use super::place::ExactMatches;
use super::question::Question;
use super::recall::ExactMatch;
use super::report::{Searched, TextSearchReason, TextSearchReport};
use crate::engine::embed::Embedder;
use crate::engine::palace::Drawer;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::layers::{recall_deep_scoped, recall_scoped};
use crate::engine::retrieval::scope::RecallScope;
use crate::engine::retrieval::types::{CrossPalaceRecall, CrossPalaceResult, RecallResult};

/// One recall a surface makes.
#[derive(Clone, Copy)]
pub(crate) struct SurfaceQuery<'a> {
    pub(crate) query: &'a str,
    /// Literals the caller read from a longer text.
    pub(crate) literals: Option<&'a [String]>,
    pub(crate) scope: &'a RecallScope,
    /// Hits the vector lane keeps, before the surface's own cut.
    pub(crate) window: usize,
    pub(crate) deep: bool,
    pub(crate) include_superseded: bool,
}

impl<'a> SurfaceQuery<'a> {
    fn lookup(&self, handle: &'a PalaceHandle, budgets: Budgets) -> Lookup<'a> {
        Lookup {
            handle,
            query: self.query,
            literals: self.literals,
            scope: self.scope,
            top_k: self.window,
            deep: self.deep,
            replaced: if self.include_superseded {
                Replaced::Include
            } else {
                Replaced::LeaveOut
            },
            budgets,
            pooled: None,
        }
    }
}

/// What exact lookup knows about a recall that is still being ranked. The
/// default value is a recall with exact lookup off.
#[derive(Debug, Default)]
pub(crate) struct ExactContext {
    matches: ExactMatches,
    /// `None` with exact lookup off; then nothing was looked up.
    pub(crate) report: Option<TextSearchReport>,
    /// Cross-palace only: the palace of each holder.
    owners: HashMap<Uuid, String>,
}

impl ExactContext {
    fn split(found: ExactWindow) -> (Vec<RecallResult>, Self) {
        let context = Self {
            matches: found.matches,
            report: Some(found.report),
            owners: HashMap::new(),
        };
        (found.ranked, context)
    }

    /// A context without a match, for a test of how a surface shows `report`.
    #[cfg(test)]
    pub(crate) fn of_report(report: TextSearchReport) -> Self {
        Self {
            report: Some(report),
            ..Self::default()
        }
    }

    /// Whether exact lookup ran for this recall.
    pub(crate) fn is_on(&self) -> bool {
        self.report.is_some()
    }

    /// Bring this context and the surface's own supersession lookup in line.
    ///
    /// Why: the two read the same edges at different times, and one of them
    /// can fail. A drawer that either knows as replaced is never guaranteed.
    /// What: `replaced` (old id to new id) gains the replaced holders, and a
    /// holder it names is counted as superseded.
    /// Test: `a_holder_the_surface_knows_as_replaced_is_not_placed`.
    pub(crate) fn share_replacements(&mut self, replaced: &mut HashMap<Uuid, Uuid>) {
        for holder in &mut self.matches.holders {
            let id = holder.result.drawer.id;
            if holder.replaced {
                if let Some(new) = self.matches.replacements.get(&id) {
                    replaced.entry(id).or_insert(*new);
                }
            } else if replaced.contains_key(&id) {
                holder.replaced = true;
                if let Some(report) = &mut self.report {
                    report.mark_superseded(id);
                }
            }
        }
    }

    /// Weigh the holders as the surface weighed its hits.
    ///
    /// What: a holder that is among the surface's hits keeps the score it has
    /// there, so this decides only for one that fell out of them.
    /// Test: `a_holder_that_fell_out_is_weighed_like_the_hits`.
    pub(crate) fn reweigh(&mut self, weight: impl Fn(&Drawer) -> f32) {
        for holder in &mut self.matches.holders {
            holder.result.score *= weight(&holder.result.drawer);
        }
    }

    /// The final cut; see [`ExactMatches::place_beside`].
    pub(crate) fn place(
        &self,
        ranked: Vec<RecallResult>,
        min_score: Option<f32>,
        top_k: usize,
        kept: &[Uuid],
    ) -> Vec<RecallResult> {
        self.matches.place_beside(ranked, min_score, top_k, kept)
    }

    /// The literals the drawer `id` holds, and where; empty for any other.
    pub(crate) fn exact_match(&self, id: Uuid) -> Vec<ExactMatch> {
        self.matches
            .matched(id)
            .into_iter()
            .map(|(literal, matched_in)| ExactMatch {
                literal,
                matched_in,
            })
            .collect()
    }

    /// Whether the drawer `id` holds a literal of the question.
    pub(crate) fn holds(&self, id: Uuid) -> bool {
        let mut holders = self.matches.holders.iter();
        holders.any(|h| h.result.drawer.id == id)
    }

    /// The palace of a holder of a cross-palace recall.
    pub(crate) fn owner(&self, id: Uuid) -> Option<&str> {
        self.owners.get(&id).map(String::as_str)
    }

    /// The report, with `shown` counted over the hits the answer carries.
    pub(crate) fn into_report(
        self,
        shown: impl IntoIterator<Item = Uuid>,
    ) -> Option<TextSearchReport> {
        self.report.map(|mut report| {
            report.count_shown(shown);
            report
        })
    }
}

/// The ranked hits of one palace for a surface that cuts them itself.
///
/// What: with exact lookup off, the recall as it was, cut to the window.
/// Test: `tests/recall_exact_surfaces_14232.rs`.
pub(crate) async fn recall_window(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    q: &SurfaceQuery<'_>,
) -> Result<(Vec<RecallResult>, ExactContext)> {
    if !handle.exact_lookup_enabled() {
        let hits = if q.deep {
            recall_deep_scoped(handle, embedder, q.query, q.scope, q.window).await?
        } else {
            recall_scoped(handle, embedder, q.query, q.scope, q.window).await?
        };
        return Ok((hits, ExactContext::default()));
    }
    handle.touch();
    let found = look_up(&q.lookup(handle, Budgets::default()), embedder).await?;
    // #14699: the first `window` matches, as the non-exact path logs them.
    let logged = crate::engine::retrieval::l1::matches_prefix(&found.ranked, q.window);
    handle.log_recall(q.query, logged);
    Ok(ExactContext::split(found))
}

/// Add the exact matches to hits `ranked` without the embedder.
/// Test: `a_warming_recall_finds_the_holder_and_is_partial`.
pub(crate) async fn recall_window_cold(
    handle: &PalaceHandle,
    q: &SurfaceQuery<'_>,
    ranked: Vec<RecallResult>,
) -> (Vec<RecallResult>, ExactContext) {
    if !handle.exact_lookup_enabled() {
        return (ranked, ExactContext::default());
    }
    ExactContext::split(look_up_cold(&q.lookup(handle, Budgets::default()), ranked).await)
}

/// The query hits of a rulings palace, scored on the blocking pool (#12757).
///
/// What: the caller checked the switch. Identity and essential rows are left
/// out, as the rulings search never had them. The scan gets `scan`, less than
/// its usual limit, so that a slow one costs the count and not the rulings.
/// Test: `a_ruling_in_another_store_that_holds_the_number_is_returned`.
pub(crate) async fn recall_window_pooled(
    handle: &Arc<PalaceHandle>,
    embedder: &dyn Embedder,
    q: &SurfaceQuery<'_>,
    scan: Duration,
) -> Result<(Vec<RecallResult>, ExactContext)> {
    let usual = Budgets::default();
    let budgets = Budgets {
        scan: usual.scan.min(scan),
        ..usual
    };
    let mut lookup = q.lookup(handle, budgets);
    lookup.pooled = Some(Arc::clone(handle));
    let mut found = look_up(&lookup, embedder).await?;
    found.ranked.retain(|r| r.layer >= 2);
    Ok(ExactContext::split(found))
}

/// What exact lookup found in the palaces of a cross-palace recall so far.
#[derive(Debug, Default)]
pub(crate) struct ExactPalaces {
    sets: Vec<ExactMatches>,
    reports: Vec<(String, TextSearchReport)>,
    not_searched: Vec<String>,
    owners: HashMap<Uuid, String>,
    /// The question, once exact lookup is known to be on.
    asked: Option<Question>,
}

impl ExactPalaces {
    /// Exact lookup is on for `query`, so the answer owes a report.
    ///
    /// Why (#14232): when every palace fails or the time is up, no palace is
    /// left to say that its switch was on.
    pub(crate) fn owe_report(&mut self, query: &str) {
        self.asked.get_or_insert_with(|| Question::parse(query));
    }

    /// Add one palace's context.
    pub(crate) fn add(&mut self, palace: &str, context: ExactContext) {
        for holder in &context.matches.holders {
            let id = holder.result.drawer.id;
            if !holder.replaced || !self.owners.contains_key(&id) {
                self.owners.insert(id, palace.to_string());
            }
        }
        self.sets.push(context.matches);
        match context.report {
            Some(report) => self.reports.push((palace.to_string(), report)),
            None => self.not_searched.push(palace.to_string()),
        }
    }

    /// Add the palaces of `other`.
    pub(crate) fn absorb(&mut self, other: Self) {
        self.sets.extend(other.sets);
        self.reports.extend(other.reports);
        self.not_searched.extend(other.not_searched);
        self.owners.extend(other.owners);
        self.asked = self.asked.take().or(other.asked);
    }

    /// One context over every palace.
    ///
    /// What: `failed` names palaces that gave no answer, and `others` says
    /// that more palaces were left out; each makes the state `Partial`. When
    /// no palace was searched, the state is `Failed` if a report is owed; with
    /// only empty palaces the note says that there was nothing to search.
    /// Otherwise exact lookup is off everywhere, and so is the context.
    /// Test: `a_palace_not_searched_makes_the_sum_partial`,
    /// `a_recall_all_whose_every_palace_fails_reports_a_failed_search`,
    /// `a_recall_all_over_empty_stores_says_that_there_was_nothing_to_search`.
    pub(crate) fn finish(mut self, failed: &[String], others: bool) -> ExactContext {
        for palace in failed {
            if !self.not_searched.contains(palace) {
                self.not_searched.push(palace.clone());
            }
        }
        if self.reports.is_empty() {
            let nothing = self.not_searched.is_empty() && !others;
            let owed = self.asked.take();
            let mut report = owed.map(|q| TextSearchReport::of_no_palace(&q, self.not_searched));
            // #14232: no store failed and none was left out, so all are empty.
            if nothing && let Some(report) = &mut report {
                report.searched = Searched::Nothing;
                report.write_note();
            }
            return ExactContext {
                report,
                ..ExactContext::default()
            };
        }
        let mut report = TextSearchReport::merged(self.reports, self.not_searched);
        if others {
            report.add_reason(TextSearchReason::PalaceNotSearched);
        }
        ExactContext {
            matches: ExactMatches::merged(self.sets),
            report: Some(report),
            owners: self.owners,
        }
    }
}

/// The ranked hits of several palaces, best copy of each drawer first.
///
/// What: used when a palace of the batch has exact lookup on; at most
/// [`PALACES_AT_ONCE`] run together. A palace that fails is logged and named.
/// Test: `tests/recall_exact_surfaces_14232.rs`.
pub(crate) async fn recall_windows_across(
    handles: &[Arc<PalaceHandle>],
    embedder: &Arc<dyn Embedder + Send + Sync>,
    q: &SurfaceQuery<'_>,
) -> (CrossPalaceRecall, ExactPalaces) {
    let mut recall = CrossPalaceRecall::default();
    let mut palaces = ExactPalaces::default();
    if q.window == 0 {
        return (recall, palaces);
    }
    let mut runs = Vec::with_capacity(handles.len());
    for handle in handles {
        runs.push(async move {
            let found = recall_window(handle, embedder.as_ref(), q).await;
            (handle.id.as_str(), found)
        });
    }
    let outcomes: Vec<_> = futures::stream::iter(runs)
        .buffered(PALACES_AT_ONCE)
        .collect()
        .await;
    let mut best: HashMap<Uuid, CrossPalaceResult> = HashMap::new();
    for (palace, found) in outcomes {
        match found {
            Ok((hits, context)) => {
                palaces.add(palace, context);
                for result in hits {
                    let id = result.drawer.id;
                    let known = best.get(&id).map(|r| r.result.score);
                    if known.is_none_or(|score| score < result.score) {
                        let palace_id = palace.to_string();
                        best.insert(id, CrossPalaceResult { palace_id, result });
                    }
                }
            }
            Err(e) => {
                tracing::warn!(palace, "#14232: recall across palaces skips one: {e:#}");
                recall.failed.push(palace.to_string());
            }
        }
    }
    recall.results = best.into_values().collect();
    recall
        .results
        .sort_by(|a, b| crate::engine::retrieval::layers::rank_order(&a.result, &b.result));
    (recall, palaces)
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod surface_tests;
