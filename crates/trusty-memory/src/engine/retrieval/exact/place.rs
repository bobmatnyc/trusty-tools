//! Give each literal's holders their place in the answer (#14232).
//!
//! Why: a score alone does not keep an exact match. Age and type demotion can
//! push the only drawer that holds a number below ten others.
//! What: [`ExactMatches`] holds the scored holders of one recall, and
//! [`ExactMatches::place`] cuts a ranked list to `top_k` with the guarantee of
//! section 3.4 of the hybrid recall design. It runs after every demotion.
//! Test: `place_tests`.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use super::scan::MatchedIn;
use crate::engine::retrieval::layers::rank_order;
use crate::engine::retrieval::types::RecallResult;

/// The first layer a score floor may drop a hit from: identity and essential
/// drawers (layers 0 and 1) carry no similarity and are exempt.
const FIRST_FLOORED_LAYER: u8 = 2;

/// One holder, scored.
#[derive(Debug, Clone)]
pub(super) struct ScoredHolder {
    pub(super) result: RecallResult,
    pub(super) matched: Vec<(usize, MatchedIn)>,
    /// Another drawer replaced it: never guaranteed.
    pub(super) replaced: bool,
}

/// A holder with the score the ranked list gives it.
type Weighed<'a> = (RecallResult, &'a ScoredHolder);

/// The exact matches of one recall.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExactMatches {
    pub(super) holders: Vec<ScoredHolder>,
    /// Per literal: how the answer names it, and whether it is common.
    pub(super) literals: Vec<(String, bool)>,
    /// Nothing but literals was asked.
    pub(super) literal_only: bool,
    /// Whether replaced holders may be returned, after the live ones.
    pub(super) include_replaced: bool,
    /// Per replaced holder, the drawer that replaced it.
    pub(super) replacements: HashMap<Uuid, Uuid>,
}

impl ExactMatches {
    /// Cut `ranked` to `top_k`, with a place for each literal's holders.
    ///
    /// Why: see the module doc.
    /// What: `ranked` is the answer so far, best first, after demotion; a
    /// holder's score there wins over the one it was given. `min_score` then
    /// drops ordinary hits below it, and never a guaranteed one.
    /// A literal-only question gets its exact matches first, by score, with
    /// one place for each literal before any gets a second; then replaced
    /// holders when they are asked for; then the other hits. Otherwise the
    /// order stays, and holders that fell out replace the lowest hits without
    /// an exact match, at the end; then replaced holders in the held places
    /// that are left, when they are asked for. Places held for them: half of
    /// `top_k`, rounded up, or one for each literal if that is more. A common
    /// literal holds one place, and only when no holder of it is in the list.
    /// With no holder this is `ranked` cut to `top_k`.
    /// Test: `place_tests`.
    pub(crate) fn place(
        &self,
        ranked: Vec<RecallResult>,
        min_score: Option<f32>,
        top_k: usize,
    ) -> Vec<RecallResult> {
        self.place_beside(ranked, min_score, top_k, &[])
    }

    /// [`Self::place`], where the hits `kept` have a place of their own.
    ///
    /// Why: section 3.2 of the design: a guaranteed match does not push out a
    /// lifted ruling, except that one match for each literal always stays.
    /// Test: `a_lifted_ruling_yields_only_to_the_first_match_of_a_literal`.
    pub(crate) fn place_beside(
        &self,
        mut ranked: Vec<RecallResult>,
        min_score: Option<f32>,
        top_k: usize,
        kept: &[Uuid],
    ) -> Vec<RecallResult> {
        // Before the floor: a guaranteed holder below it keeps its own score.
        let scores: HashMap<Uuid, f32> = ranked.iter().map(|r| (r.drawer.id, r.score)).collect();
        if let Some(floor) = min_score {
            ranked.retain(|r| r.layer < FIRST_FLOORED_LAYER || r.score >= floor);
        }
        let weighed = self
            .holders
            .iter()
            .map(|h| (rescored(&h.result, &scores), h));
        let (mut replaced, mut live): (Vec<Weighed<'_>>, Vec<Weighed<'_>>) =
            weighed.partition(|(_, h)| h.replaced);
        live.sort_by(|a, b| rank_order(&a.0, &b.0));
        replaced.sort_by(|a, b| rank_order(&a.0, &b.0));
        if !self.include_replaced {
            replaced.clear();
        }
        if self.literal_only {
            return self.exact_first(&live, &replaced, ranked, top_k, kept);
        }
        let placed = self.exact_kept(&live, ranked, top_k, kept);
        if replaced.is_empty() {
            return placed;
        }
        self.replaced_after(&live, &replaced, placed, top_k, kept)
    }

    /// The matches of several palaces as one set.
    ///
    /// What: one drawer id is one memory; its live copy with the best score
    /// stands for it. A literal is common when it is common in any palace.
    /// Every set comes from the same question, so the literals agree.
    /// Test: `palaces_share_one_set_of_places`.
    pub(super) fn merged(sets: impl IntoIterator<Item = Self>) -> Self {
        let mut all = Self::default();
        let mut at: HashMap<Uuid, usize> = HashMap::new();
        for set in sets {
            // A palace whose scan failed has no literals and no holders.
            if set.literals.is_empty() {
                continue;
            }
            if all.literals.is_empty() {
                all.literals = set.literals;
            } else {
                for (known, (_, common)) in all.literals.iter_mut().zip(&set.literals) {
                    known.1 |= *common;
                }
            }
            all.literal_only |= set.literal_only;
            all.include_replaced |= set.include_replaced;
            all.replacements.extend(set.replacements);
            for holder in set.holders {
                let id = holder.result.drawer.id;
                match at.get(&id).copied() {
                    None => {
                        at.insert(id, all.holders.len());
                        all.holders.push(holder);
                    }
                    Some(i) => {
                        let known = &all.holders[i];
                        let better = (!holder.replaced, holder.result.score)
                            > (!known.replaced, known.result.score);
                        if better {
                            all.holders[i] = holder;
                        }
                    }
                }
            }
        }
        all
    }

    /// The literals `id` holds, by name, and where; empty for any other drawer.
    pub(super) fn matched(&self, id: Uuid) -> Vec<(String, MatchedIn)> {
        self.holders
            .iter()
            .find(|h| h.result.drawer.id == id)
            .into_iter()
            .flat_map(|h| &h.matched)
            .filter_map(|(at, place)| Some((self.literals.get(*at)?.0.clone(), *place)))
            .collect()
    }

    /// One holder for each literal, best first, in literal order.
    ///
    /// What: `taken(literal)` skips a literal that has its place already, and
    /// one drawer can serve several literals. At most `most` holders.
    fn one_each<'a>(
        &self,
        live: &'a [Weighed<'_>],
        most: usize,
        taken: impl Fn(usize) -> bool,
    ) -> Vec<&'a (RecallResult, &'a ScoredHolder)> {
        let mut chosen: Vec<&(RecallResult, &ScoredHolder)> = Vec::new();
        for literal in 0..self.literals.len() {
            if chosen.len() >= most {
                break;
            }
            if taken(literal) || chosen.iter().any(|(_, h)| holds(h, literal)) {
                continue;
            }
            chosen.extend(live.iter().find(|(_, h)| holds(h, literal)));
        }
        chosen
    }

    fn exact_first(
        &self,
        live: &[Weighed<'_>],
        replaced: &[Weighed<'_>],
        ranked: Vec<RecallResult>,
        top_k: usize,
        kept: &[Uuid],
    ) -> Vec<RecallResult> {
        let (lifted, ranked): (Vec<_>, Vec<_>) = ranked
            .into_iter()
            .partition(|r| kept.contains(&r.drawer.id));
        let mut out: Vec<RecallResult> = self
            .one_each(live, top_k, |_| false)
            .into_iter()
            .map(|(r, _)| r.clone())
            .collect();
        // The lifted hits keep their places against a literal's second match.
        let most = top_k.saturating_sub(lifted.len()).max(out.len());
        for (r, _) in live {
            if out.len() >= most {
                break;
            }
            if !contains(&out, r.drawer.id) {
                out.push(r.clone());
            }
        }
        out.sort_by(rank_order);
        let after = replaced.iter().map(|(r, _)| r.clone());
        for r in lifted.into_iter().chain(after).chain(ranked) {
            if out.len() >= top_k {
                break;
            }
            if !contains(&out, r.drawer.id) {
                out.push(r);
            }
        }
        out
    }

    fn exact_kept(
        &self,
        live: &[Weighed<'_>],
        mut ranked: Vec<RecallResult>,
        top_k: usize,
        kept: &[Uuid],
    ) -> Vec<RecallResult> {
        ranked.truncate(top_k);
        let listed: HashSet<Uuid> = ranked.iter().map(|r| r.drawer.id).collect();
        let in_list = |h: &ScoredHolder| listed.contains(&h.result.drawer.id);
        let present = |l: usize| live.iter().any(|(_, h)| in_list(h) && holds(h, l));
        let places = top_k.div_ceil(2).max(self.literals.len()).min(top_k);
        let mut added = self.one_each(live, places, present);
        // The rest of the held places go to rare literals, best first, and
        // leave the places of the lifted hits alone.
        let lifted = ranked.iter().filter(|r| kept.contains(&r.drawer.id));
        let places = places.min(top_k.saturating_sub(lifted.count()));
        let rare = |h: &ScoredHolder| h.matched.iter().any(|(l, _)| !self.is_common(*l));
        let mut exact = live.iter().filter(|(_, h)| rare(h) && in_list(h)).count() + added.len();
        for entry in live.iter().filter(|(_, h)| rare(h) && !in_list(h)) {
            if exact >= places {
                break;
            }
            if !added.iter().any(|(r, _)| r.drawer.id == entry.0.drawer.id) {
                added.push(entry);
                exact += 1;
            }
        }
        let mut added: Vec<RecallResult> = added.into_iter().map(|(r, _)| r.clone()).collect();
        added.sort_by(rank_order);
        while ranked.len() + added.len() > top_k {
            let Some(at) = self.weakest(&ranked, live, kept) else {
                break;
            };
            ranked.remove(at);
        }
        ranked.extend(added);
        ranked.truncate(top_k);
        ranked
    }

    /// Put replaced holders behind the live ones of `placed` (#14232).
    ///
    /// What: one that stands above a live holder moves behind it. Others take
    /// the held places the live holders left, a literal without any row first,
    /// from the lowest hits without an exact match. They never push out a live
    /// holder or a hit of `kept`.
    /// Test: `a_longer_question_returns_replaced_holders_after_the_live_ones`.
    fn replaced_after(
        &self,
        live: &[Weighed<'_>],
        replaced: &[Weighed<'_>],
        mut placed: Vec<RecallResult>,
        top_k: usize,
        kept: &[Uuid],
    ) -> Vec<RecallResult> {
        let among = |list: &[Weighed<'_>], r: &RecallResult| {
            list.iter().any(|(h, _)| h.drawer.id == r.drawer.id)
        };
        let mut after = Vec::new();
        if let Some(last) = placed.iter().rposition(|r| among(live, r)) {
            let below = placed.split_off(last + 1);
            let (behind, above): (Vec<_>, Vec<_>) =
                placed.into_iter().partition(|r| among(replaced, r));
            after = behind;
            placed = above;
            placed.extend(below);
        }
        let held: Vec<&ScoredHolder> = live
            .iter()
            .chain(replaced)
            .filter(|(r, _)| contains(&placed, r.drawer.id) || contains(&after, r.drawer.id))
            .map(|(_, h)| *h)
            .collect();
        let rare = |h: &ScoredHolder| h.matched.iter().any(|(l, _)| !self.is_common(*l));
        let lifted = placed.iter().filter(|r| kept.contains(&r.drawer.id));
        let places = top_k.div_ceil(2).max(self.literals.len());
        let places = places.min(top_k.saturating_sub(lifted.count()));
        let mut exact = held.iter().filter(|h| rare(h)).count();
        let first = self.one_each(replaced, places, |l| held.iter().any(|h| holds(h, l)));
        let rest = replaced.iter().filter(|(_, h)| rare(h));
        for (r, _) in first.into_iter().chain(rest) {
            if exact >= places {
                break;
            }
            if contains(&placed, r.drawer.id) || contains(&after, r.drawer.id) {
                continue;
            }
            if placed.len() + after.len() >= top_k {
                let ordinary = |p: &RecallResult| {
                    !among(live, p) && !among(replaced, p) && !kept.contains(&p.drawer.id)
                };
                let Some(at) = placed.iter().rposition(ordinary) else {
                    break;
                };
                placed.remove(at);
            }
            after.push(r.clone());
            exact += 1;
        }
        after.sort_by(rank_order);
        placed.extend(after);
        placed
    }

    /// The row to give up: the last one that is neither a live holder nor in
    /// `kept`, else the last holder whose literals all have another row in the
    /// list, else the last one in `kept`.
    fn weakest(
        &self,
        ranked: &[RecallResult],
        live: &[Weighed<'_>],
        kept: &[Uuid],
    ) -> Option<usize> {
        let holder = |r: &RecallResult| {
            let id = r.drawer.id;
            live.iter()
                .find(|(l, _)| l.drawer.id == id)
                .map(|(_, h)| *h)
        };
        let is_kept = |r: &RecallResult| kept.contains(&r.drawer.id);
        let ordinary = |r: &RecallResult| holder(r).is_none() && !is_kept(r);
        if let Some(at) = ranked.iter().rposition(ordinary) {
            return Some(at);
        }
        let spare = ranked.iter().enumerate().rposition(|(at, r)| {
            holder(r).is_some_and(|h| {
                h.matched.iter().all(|(literal, _)| {
                    ranked.iter().enumerate().any(|(other, o)| {
                        other != at && holder(o).is_some_and(|o| holds(o, *literal))
                    })
                })
            })
        });
        spare.or_else(|| {
            ranked
                .iter()
                .rposition(|r| is_kept(r) && holder(r).is_none())
        })
    }

    fn is_common(&self, literal: usize) -> bool {
        self.literals
            .get(literal)
            .is_some_and(|(_, common)| *common)
    }
}

fn holds(holder: &ScoredHolder, literal: usize) -> bool {
    holder.matched.iter().any(|(l, _)| *l == literal)
}

fn contains(list: &[RecallResult], id: Uuid) -> bool {
    list.iter().any(|r| r.drawer.id == id)
}

/// `result` with the score the ranked list gave its drawer, when it has one.
fn rescored(result: &RecallResult, scores: &HashMap<Uuid, f32>) -> RecallResult {
    let mut result = result.clone();
    if let Some(score) = scores.get(&result.drawer.id) {
        result.score = *score;
    }
    result
}

#[cfg(test)]
#[path = "place_tests.rs"]
mod place_tests;
