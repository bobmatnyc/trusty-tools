//! Supersession lookup for recall: a drawer another drawer superseded ranks
//! below its replacement (#9421, ADR-0028 D6) and, by default, is left out of
//! the answer (#10609, ADR-0074, owner ruling D83).
//!
//! Why: [`super::recall_rank`] demotes stale drawers only by tag (snapshot) or
//! by Tier C slot. A drawer that a newer fact superseded, with neither, ranked
//! on similarity alone and could sit above the drawer that replaced it. The
//! supersession itself is recorded: the dream cycle, the share path and a
//! hand-written `kg_assert` all write `drawer:<old> superseded_by drawer:<new>`
//! (trusty-common `share::supersede`). Recall now reads that edge.
//! What: [`supersessions_for`] and [`supersessions_across`] fetch the edges for
//! one result window in one KG read per palace, bounded by
//! [`LOOKUP_BUDGET`]. The rulings leg reads each rulings palace's own edges
//! through [`supersessions_for_within`], inside the leg's time bound. A failed
//! or late read logs a warning naming the palace and finds no edge for that
//! palace, so recall still answers ([`fail_open`]), and reports the lookup as
//! unverified ([`SupersessionLookup::unverified`]). An edge counts only when
//! its replacement is a drawer of the palace (#9462,
//! [`crate::engine::retrieval::resolved_edges`]).
//! [`demote_superseded`] halves a
//! superseded drawer's score and, when its replacement is in the same list,
//! keeps it strictly below the replacement. Nothing is deleted (D6).
//! The exclusion rule itself lives in [`super::recall_supersede_view`].
//! Test: `tools::recall_supersede_tests`; end to end in
//! `tests/recall_supersession.rs` (rulings palaces included) and the
//! `superseded_by` groups of `tests/recall_eval.rs`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::retrieval::{
    CrossPalaceResult, PalaceHandle, RecallResult, resolved_edges as engine_edges,
};
use uuid::Uuid;

/// `superseded drawer id -> replacement drawer id` for one recall.
pub(crate) type Supersessions = HashMap<Uuid, Uuid>;

/// The edges one lookup found, and whether the lookup answered.
///
/// Why (#10609): a failed or late read finds no edges, which is
/// indistinguishable from "nothing is superseded". Default recall excludes
/// superseded drawers, so the caller must be told when it could not check.
/// What: `edges` as [`Supersessions`]; `unverified` is `true` when any palace's
/// read errored or ran past its budget.
/// Test: `a_failed_lookup_demotes_nothing`, `a_late_lookup_demotes_nothing`.
#[derive(Debug, Default)]
pub(crate) struct SupersessionLookup {
    pub edges: Supersessions,
    pub unverified: bool,
}

impl SupersessionLookup {
    /// Fold `other` into `self`: edges merge, unverified is sticky.
    pub(crate) fn absorb(&mut self, other: SupersessionLookup) {
        self.edges.extend(other.edges);
        self.unverified |= other.unverified;
    }
}

/// Score multiplier for a superseded drawer.
///
/// Why: applies only to a superseded drawer a historical search
/// (`include_superseded`) returned: default recall excludes it (ADR-0074). With
/// no replacement in the window the old drawer stays recallable as history.
/// Same value as the snapshot floor, so the two demotions weigh alike.
/// Test: `a_superseded_drawer_is_halved_when_its_replacement_is_absent`.
pub(crate) const SUPERSEDED_WEIGHT: f32 = 0.5;

/// Longest a recall waits for the `superseded_by` lookup.
///
/// Why: the lookup is one redb read transaction, measured in microseconds
/// (see `kg_supersession_latency_profile`). The budget only bounds a stalled
/// read: past it, the recall answers undemoted rather than waiting.
/// Test: `a_late_lookup_demotes_nothing`.
pub(crate) const LOOKUP_BUDGET: Duration = Duration::from_millis(200);

/// Why the `superseded_by` lookup produced no map.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SupersessionLookupError {
    /// The KG read failed.
    #[error("superseded_by lookup failed: {0:#}")]
    Read(anyhow::Error),
    /// The KG read did not finish within its budget.
    #[error("superseded_by lookup exceeded its {0:?} budget")]
    TimedOut(Duration),
}

/// Await `lookup` for at most `budget`.
///
/// Test: `a_failed_lookup_demotes_nothing`, `a_late_lookup_demotes_nothing`.
pub(crate) async fn lookup_within<F>(
    lookup: F,
    budget: Duration,
) -> Result<Supersessions, SupersessionLookupError>
where
    F: Future<Output = anyhow::Result<Supersessions>>,
{
    match tokio::time::timeout(budget, lookup).await {
        Ok(found) => found.map_err(SupersessionLookupError::Read),
        Err(_) => Err(SupersessionLookupError::TimedOut(budget)),
    }
}

/// Run `lookup` within `budget`; on any failure, log and report it unverified.
///
/// Why (#9421): a KG read error or a stalled read must never drop the recall
/// or turn it into an error. #10609: and it must never pass silently, because
/// the edges it could not read are drawers the recall can no longer exclude.
/// What: [`lookup_within`]; an `Err` is logged at WARN with the palace and
/// mapped to an empty map with `unverified: true`.
/// Test: `a_failed_lookup_demotes_nothing`, `a_late_lookup_demotes_nothing`.
pub(crate) async fn fail_open<F>(palace: &str, lookup: F, budget: Duration) -> SupersessionLookup
where
    F: Future<Output = anyhow::Result<Supersessions>>,
{
    match lookup_within(lookup, budget).await {
        Ok(edges) => SupersessionLookup {
            edges,
            unverified: false,
        },
        Err(e) => {
            // #9421: fail open — the recall answers. #10609: flagged unverified.
            tracing::warn!(
                palace,
                "#9421: {e}; recall answers without edge-based supersession"
            );
            SupersessionLookup {
                edges: Supersessions::new(),
                unverified: true,
            }
        }
    }
}

/// The supersessions among one palace's recalled drawers.
///
/// Why/What: one batch KG read for the whole window, through [`fail_open`].
/// Test: `a_superseded_drawer_ranks_below_its_replacement_on_every_recall_surface`.
pub(crate) async fn supersessions_for(
    handle: &PalaceHandle,
    results: &[RecallResult],
) -> SupersessionLookup {
    supersessions_for_within(handle, results, LOOKUP_BUDGET).await
}

/// [`supersessions_for`] under a caller-chosen `budget`.
///
/// Why (#9421): the rulings leg reads its palace's edges inside the leg's own
/// time bound, so it passes whatever is left of [`LOOKUP_BUDGET`] and that
/// bound; a late read then costs the demotion, never the palace's rulings.
/// Test: `a_superseded_ruling_from_a_rulings_palace_ranks_below_its_replacement`.
pub(crate) async fn supersessions_for_within(
    handle: &PalaceHandle,
    results: &[RecallResult],
    budget: Duration,
) -> SupersessionLookup {
    if results.is_empty() {
        return SupersessionLookup::default();
    }
    let ids = results.iter().map(|r| r.drawer.id).collect();
    fail_open(handle.id.as_str(), resolved_edges(handle, ids), budget).await
}

/// The supersessions among a cross-palace batch's drawers.
///
/// Why: an edge lives in the KG of the palace that holds both drawers, so
/// each palace answers for its own hits.
/// What: groups `results` by palace id and runs [`supersessions_for`]'s read
/// against each matching handle. Drawer ids are UUIDs, so the per-palace
/// maps merge without collision; one palace's failed read marks the whole
/// lookup unverified.
/// Test: `a_superseded_drawer_ranks_below_its_replacement_on_every_recall_surface`.
pub(crate) async fn supersessions_across(
    handles: &[Arc<PalaceHandle>],
    results: &[CrossPalaceResult],
) -> SupersessionLookup {
    let mut found = SupersessionLookup::default();
    for handle in handles {
        let ids: Vec<Uuid> = results
            .iter()
            .filter(|r| r.palace_id == handle.id.as_str())
            .map(|r| r.result.drawer.id)
            .collect();
        if ids.is_empty() {
            continue;
        }
        let lookup = resolved_edges(handle, ids);
        found.absorb(fail_open(handle.id.as_str(), lookup, LOOKUP_BUDGET).await);
    }
    found
}

/// The resolved `superseded_by` edges of `ids`; see
/// [`crate::engine::retrieval::resolved_edges`], which exact lookup shares.
async fn resolved_edges(handle: &PalaceHandle, ids: Vec<Uuid>) -> anyhow::Result<Supersessions> {
    // #14232: an unreadable replacement demotes nothing, as before.
    Ok(engine_edges(handle, ids).await?.edges)
}

/// A ranked hit whose inner [`RecallResult`] demotion rewrites.
pub(crate) trait RankedHit {
    fn hit(&self) -> &RecallResult;
    fn hit_mut(&mut self) -> &mut RecallResult;
}

impl RankedHit for RecallResult {
    fn hit(&self) -> &RecallResult {
        self
    }
    fn hit_mut(&mut self) -> &mut RecallResult {
        self
    }
}

impl RankedHit for CrossPalaceResult {
    fn hit(&self) -> &RecallResult {
        &self.result
    }
    fn hit_mut(&mut self) -> &mut RecallResult {
        &mut self.result
    }
}

/// Demote every superseded drawer in `results`; the caller re-sorts.
///
/// Reached only for drawers a historical search kept (ADR-0074).
///
/// Why (#9421 AC1): a weight alone cannot promise "below its replacement" —
/// an old drawer can out-score its replacement by more than any fixed factor.
/// What: multiplies each superseded drawer's score by [`SUPERSEDED_WEIGHT`].
/// Then, where the replacement is in `results` with a finite score, lowers the
/// superseded score to just below the replacement's. Chains (A by B, B by C)
/// settle within `results.len()` passes; a cycle stops there. A drawer with no
/// edge keeps its score exactly. Run after every other score weight, so no
/// later multiplier can undo the order.
/// Test: `a_superseded_drawer_ranks_below_a_replacement_it_outscored`,
/// `a_supersession_chain_ranks_in_order`,
/// `drawers_with_no_edge_keep_their_scores_and_order`.
pub(crate) fn demote_superseded<T: RankedHit>(results: &mut [T], sup: &Supersessions) {
    if sup.is_empty() {
        return;
    }
    for r in results.iter_mut() {
        if sup.contains_key(&r.hit().drawer.id) {
            r.hit_mut().score *= SUPERSEDED_WEIGHT;
        }
    }
    for _ in 0..results.len() {
        let scores: HashMap<Uuid, f32> = results
            .iter()
            .map(|r| (r.hit().drawer.id, r.hit().score))
            .collect();
        let mut changed = false;
        for r in results.iter_mut() {
            let Some(replacement) = sup.get(&r.hit().drawer.id) else {
                continue;
            };
            let Some(&ceiling) = scores.get(replacement).filter(|s| s.is_finite()) else {
                continue;
            };
            // Anything but "already below" is clamped, a NaN score included
            // (NaN sorts first under `by_score_desc`).
            if r.hit().score.partial_cmp(&ceiling) != Some(std::cmp::Ordering::Less) {
                r.hit_mut().score = ceiling.next_down();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
#[path = "recall_supersede_tests.rs"]
mod recall_supersede_tests;
