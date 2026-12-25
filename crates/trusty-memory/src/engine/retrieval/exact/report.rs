//! What the exact lookup of one recall checked and found (#14232).
//!
//! Why: an empty answer must say whether nothing holds the number asked for,
//! or whether part of the search failed.
//! What: the `text_search` field of section 5.1 of the hybrid recall design,
//! as types that serialize to it. The one sentence every surface prints is in
//! `note`; see [`super::note`].
//! Test: `report_tests`.

use std::collections::HashSet;

use serde::Serialize;
use uuid::Uuid;

use super::question::Question;

/// Whether the text search checked everything it should have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextSearchState {
    /// Every live drawer in scope was checked.
    #[default]
    Ok,
    /// Something could not be checked; `reasons` says what.
    Partial,
    /// The scan did not finish, so nothing is known about the literals.
    Failed,
}

/// Why a [`TextSearchState`] is not `Ok`. Fixed codes; detail goes to the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextSearchReason {
    /// Some drawer rows could not be read when the palace was opened.
    DrawersUnreadable,
    /// The scan ran past its time limit.
    ScanTimedOut,
    /// The scan could not run or stopped with an error.
    ScanFailed,
    /// The rooms this recall may read could not be resolved.
    ScopeUnresolved,
    /// A room row could not be read, so a wing may be missing a room.
    RoomsUnreadable,
    /// The similarity of the exact matches could not be read.
    SimilarityLookupFailed,
    /// Whether an exact match was replaced could not be read.
    SupersessionLookupFailed,
    /// Reading whether an exact match was replaced ran past its time limit.
    SupersessionLookupTimedOut,
    /// More literals than one question may look up, or one that names nothing.
    LiteralSkipped,
    /// A palace was not searched.
    PalaceNotSearched,
    /// The vector search is still warming up.
    VectorWarmingUp,
    /// The text index is behind, building or failed.
    IndexIncomplete,
}

/// State of the text index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextIndexState {
    #[default]
    Off,
    Ready,
    Behind,
    Building,
    Failed,
}

/// The text index as this recall saw it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TextIndexReport {
    pub state: TextIndexState,
    /// Drawers known to be missing from the index.
    pub missing: usize,
}

/// The counts of one literal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LiteralCount {
    /// As the answer names it: `#5290` for `PR 5290`.
    pub literal: String,
    /// Live drawers in scope that hold it; `None` when the scan did not finish.
    pub found: Option<usize>,
    /// How many of them the answer shows.
    pub shown: usize,
    /// Replaced drawers that hold it; `None` when the scan did not finish.
    pub superseded: Option<usize>,
    /// Drawers with the plain number only; `None` when the scan did not finish.
    pub plain: Option<usize>,
    /// Too many drawers hold it for a match to say much.
    pub common: bool,
    /// The ids behind the counts, so palaces can be summed without counting a
    /// drawer twice, and `shown` can follow a later cut.
    #[serde(skip)]
    pub(super) ids: LiteralIds,
}

/// The drawers behind one [`LiteralCount`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct LiteralIds {
    pub(super) found: HashSet<Uuid>,
    pub(super) superseded: HashSet<Uuid>,
    pub(super) plain: HashSet<Uuid>,
}

/// A palace of a cross-palace recall whose state is not `Ok`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PalaceTextSearch {
    pub palace: String,
    pub state: TextSearchState,
    pub reasons: Vec<TextSearchReason>,
}

/// Where the literals were looked for, as the note names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Searched {
    #[default]
    Store,
    Room,
    Wing,
    Stores(usize),
    /// Every store asked for is empty, and none failed or was left out.
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    Nothing,
}

/// The report of the text search behind one recall.
///
/// Why: see the module doc.
/// What: serializes to the `text_search` field of section 5.1. A default value
/// is a recall that looked up nothing.
/// Test: `the_report_serializes_to_the_documented_field`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TextSearchReport {
    pub state: TextSearchState,
    pub reasons: Vec<TextSearchReason>,
    pub exact: Vec<LiteralCount>,
    /// Literals that were not looked up.
    pub skipped: Vec<String>,
    pub index: TextIndexReport,
    /// Palaces whose state is not `Ok`; empty for a single-palace recall.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub palaces: Vec<PalaceTextSearch>,
    /// The result in one or more sentences; empty when there is nothing to say.
    pub note: String,
    #[serde(skip)]
    pub(super) searched: Searched,
    /// Literals that a ruling of another store holds; the note names them.
    #[serde(skip)]
    pub(super) in_rulings: Vec<String>,
}

impl TextSearchReport {
    /// Record `reason`: it is listed once, and the state becomes at least the
    /// one the reason implies. The note follows.
    /// Test: `a_reason_only_ever_worsens_the_state`.
    pub fn add_reason(&mut self, reason: TextSearchReason) {
        let implied = match reason {
            TextSearchReason::ScanTimedOut
            | TextSearchReason::ScanFailed
            | TextSearchReason::ScopeUnresolved => TextSearchState::Failed,
            _ => TextSearchState::Partial,
        };
        self.state = self.state.max(implied);
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
        self.write_note();
    }

    /// Set the text index's state; anything but off or ready is `Partial`.
    /// Test: `a_reason_only_ever_worsens_the_state`.
    pub fn set_index(&mut self, state: TextIndexState, missing: usize) {
        self.index = TextIndexReport { state, missing };
        if !matches!(state, TextIndexState::Off | TextIndexState::Ready) {
            self.add_reason(TextSearchReason::IndexIncomplete);
        }
    }

    /// Count `shown` over the drawers the answer really carries.
    ///
    /// Why: a caller can cut the list again, for a size limit for example.
    /// Test: `shown_follows_the_final_list`.
    pub fn count_shown(&mut self, shown: impl IntoIterator<Item = Uuid>) {
        let shown: HashSet<Uuid> = shown.into_iter().collect();
        for count in &mut self.exact {
            count.shown = count.ids.found.intersection(&shown).count();
        }
        self.write_note();
    }

    /// Whether a surface prints `note`: the question has a literal, or the
    /// state is not `Ok`.
    /// Test: `the_note_is_shown_for_a_literal_or_a_bad_state`.
    pub fn has_something_to_say(&self) -> bool {
        !self.exact.is_empty() || self.state != TextSearchState::Ok
    }

    /// Say that a ruling of another store holds `literal`. The counts are of
    /// the searched store and stay.
    /// Test: `a_ruling_of_another_store_is_named_apart`.
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(crate) fn name_ruling(&mut self, literal: &str) {
        if !self.in_rulings.iter().any(|l| l == literal) {
            self.in_rulings.push(literal.to_string());
        }
        self.write_note();
    }

    /// Count the holder `id` as replaced.
    /// Test: `a_holder_the_surface_knows_as_replaced_is_not_placed`.
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(super) fn mark_superseded(&mut self, id: Uuid) {
        for count in &mut self.exact {
            if count.ids.found.remove(&id) {
                count.ids.superseded.insert(id);
                count.settle();
            }
        }
        self.write_note();
    }

    /// Sum the reports of several palaces into one.
    ///
    /// Why: a cross-palace recall gives one answer about "the N stores
    /// searched", and one drawer id in two palaces is one memory.
    /// What: `not_searched` names palaces that gave no report. A palace that
    /// is not `Ok` is listed. The sum is `Failed` when no palace finished its
    /// scan, else `Partial` when any palace is not `Ok`. A count is `None`
    /// only when no palace could give it. Call [`Self::count_shown`] with the
    /// merged list afterwards. The index state is the worst one.
    /// Test: `palaces_are_summed_with_each_drawer_counted_once`,
    /// `a_failed_palace_leaves_the_sum_partial`.
    pub fn merged(reports: Vec<(String, TextSearchReport)>, not_searched: Vec<String>) -> Self {
        let finished = |r: &TextSearchReport| r.state != TextSearchState::Failed;
        let searched = reports.iter().filter(|(_, r)| finished(r)).count();
        let mut sum = Self {
            searched: Searched::Stores(searched),
            ..Self::default()
        };
        let lost_any = !not_searched.is_empty() || searched < reports.len();
        for (palace, report) in reports {
            let complete = finished(&report);
            for count in report.exact {
                sum.absorb(count, complete);
            }
            for literal in report.skipped {
                if !sum.skipped.contains(&literal) {
                    sum.skipped.push(literal);
                }
            }
            if report.index.state > sum.index.state {
                sum.index.state = report.index.state;
            }
            sum.index.missing += report.index.missing;
            if report.state != TextSearchState::Ok {
                sum.state = TextSearchState::Partial;
                for reason in &report.reasons {
                    if !sum.reasons.contains(reason) {
                        sum.reasons.push(*reason);
                    }
                }
                sum.palaces.push(PalaceTextSearch {
                    palace,
                    state: report.state,
                    reasons: report.reasons,
                });
            }
        }
        for palace in not_searched {
            sum.palaces.push(PalaceTextSearch {
                palace,
                state: TextSearchState::Failed,
                reasons: vec![TextSearchReason::PalaceNotSearched],
            });
            sum.add_reason(TextSearchReason::PalaceNotSearched);
        }
        if searched == 0 && lost_any {
            sum.state = TextSearchState::Failed;
        }
        sum.write_note();
        sum
    }

    /// The report of a cross-palace recall of `question` that searched no
    /// palace; `not_searched` names those that are known.
    ///
    /// Why (#14232): an empty answer without a report reads as "no memory
    /// holds it".
    /// What: `Failed`, for the one reason, and no count is known.
    /// Test: `no_palace_searched_is_a_failed_report`.
    pub(super) fn of_no_palace(question: &Question, not_searched: Vec<String>) -> Self {
        let mut report = Self::merged(Vec::new(), not_searched);
        report.exact = (question.literals.iter())
            .map(|l| LiteralCount {
                literal: l.shown.clone(),
                ..LiteralCount::default()
            })
            .collect();
        report.skipped = question.skipped.clone();
        report.state = TextSearchState::Failed;
        report.add_reason(TextSearchReason::PalaceNotSearched);
        report
    }

    /// Add one palace's count of a literal; `complete` is false when that
    /// palace's scan did not finish.
    fn absorb(&mut self, count: LiteralCount, complete: bool) {
        let at = self
            .exact
            .iter()
            .position(|c| c.literal == count.literal)
            .unwrap_or_else(|| {
                self.exact.push(LiteralCount {
                    literal: count.literal.clone(),
                    ..LiteralCount::default()
                });
                self.exact.len() - 1
            });
        let sum = &mut self.exact[at];
        sum.common |= count.common;
        if !complete {
            return;
        }
        sum.ids.found.extend(count.ids.found);
        sum.ids.superseded.extend(count.ids.superseded);
        sum.ids.plain.extend(count.ids.plain);
        sum.settle();
    }
}

impl LiteralCount {
    /// Set the counts from the ids: a drawer counts once, as its best form.
    pub(super) fn settle(&mut self) {
        let ids = &mut self.ids;
        ids.superseded.retain(|id| !ids.found.contains(id));
        ids.plain
            .retain(|id| !ids.found.contains(id) && !ids.superseded.contains(id));
        self.found = Some(ids.found.len());
        self.superseded = Some(ids.superseded.len());
        self.plain = Some(ids.plain.len());
    }
}
