//! Which hits keep a place (#14232): section 3.4 of the hybrid recall design.

use uuid::Uuid;

use super::super::scan::MatchedIn;
use super::{ExactMatches, ScoredHolder};
use crate::engine::palace::Drawer;
use crate::engine::retrieval::types::RecallResult;

fn hit(id: u128, score: f32) -> RecallResult {
    let mut drawer = Drawer::new(Uuid::nil(), "a note");
    drawer.id = Uuid::from_u128(id);
    RecallResult {
        drawer,
        score,
        layer: 2,
    }
}

fn holder(id: u128, score: f32, literals: &[usize]) -> ScoredHolder {
    ScoredHolder {
        result: hit(id, score),
        matched: literals.iter().map(|l| (*l, MatchedIn::Content)).collect(),
        replaced: false,
    }
}

/// Matches over `common.len()` literals.
fn matches(holders: Vec<ScoredHolder>, common: &[bool], literal_only: bool) -> ExactMatches {
    ExactMatches {
        holders,
        literals: common.iter().map(|c| (String::new(), *c)).collect(),
        literal_only,
        include_replaced: false,
        ..ExactMatches::default()
    }
}

/// Ordinary hits 1 to `n`, best first, from 0.9 down.
fn ordinary(n: u128) -> Vec<RecallResult> {
    (1..=n).map(|i| hit(i, 0.9 - i as f32 * 0.01)).collect()
}

fn placed(m: &ExactMatches, ranked: Vec<RecallResult>, top_k: usize) -> Vec<u128> {
    let placed = m.place(ranked, None, top_k);
    placed.iter().map(|r| r.drawer.id.as_u128()).collect()
}

#[test]
fn with_no_match_the_list_is_only_cut() {
    for literal_only in [false, true] {
        let m = matches(vec![], &[false], literal_only);
        assert_eq!(placed(&m, ordinary(5), 3), [1, 2, 3]);
    }
}

#[test]
fn a_literal_only_question_gets_its_matches_first() {
    let holders = vec![holder(11, 0.3, &[0]), holder(12, 0.2, &[1])];
    let m = matches(holders, &[false, false], true);
    assert_eq!(placed(&m, ordinary(5), 4), [11, 12, 1, 2]);
}

#[test]
fn a_longer_question_holds_half_the_places_at_the_end() {
    let many = (11..19).map(|i| holder(i, 0.3 - i as f32 * 0.01, &[0]));
    let m = matches(many.collect(), &[false], false);
    assert_eq!(placed(&m, ordinary(9), 5), [1, 2, 11, 12, 13]);
    // One that is listed already uses one of the places.
    let mut ranked = vec![hit(18, 0.95)];
    ranked.extend(ordinary(9));
    assert_eq!(placed(&m, ranked, 5), [18, 1, 2, 11, 12]);
}

#[test]
fn a_common_literal_takes_one_place_only_when_it_has_none() {
    let m = matches(
        vec![holder(11, 0.3, &[0]), holder(12, 0.2, &[0])],
        &[true],
        false,
    );
    assert_eq!(placed(&m, ordinary(9), 4), [1, 2, 3, 11]);
    let mut ranked = vec![hit(12, 0.95)];
    ranked.extend(ordinary(9));
    assert_eq!(placed(&m, ranked, 4), [12, 1, 2, 3]);
}

#[test]
fn more_literals_than_places_keep_the_first_ones() {
    let holders = (0..4).map(|l| holder(11 + l as u128, 0.1 * (l + 1) as f32, &[l]));
    for literal_only in [false, true] {
        let m = matches(holders.clone().collect(), &[false; 4], literal_only);
        let mut got = placed(&m, ordinary(9), 2);
        got.sort_unstable();
        assert_eq!(got, [11, 12]);
    }
}

/// A listed holder gives way only when its literal keeps another row.
#[test]
fn a_literal_never_loses_its_only_row_to_another() {
    let holders = vec![
        holder(11, 0.95, &[0]),
        holder(12, 0.94, &[1]),
        holder(13, 0.93, &[0]),
        holder(14, 0.2, &[2]),
    ];
    let m = matches(holders, &[false; 3], false);
    let ranked = vec![hit(11, 0.95), hit(12, 0.94), hit(13, 0.93)];
    assert_eq!(placed(&m, ranked, 3), [11, 12, 14]);
}

#[test]
fn a_floor_drops_ordinary_hits_and_never_a_guaranteed_one() {
    let m = matches(vec![holder(11, 0.45, &[0])], &[false], false);
    // Demoted to 0.2 after it was scored.
    let ranked = vec![hit(1, 0.8), hit(2, 0.3), hit(11, 0.2)];
    let placed = m.place(ranked, Some(0.35), 10);
    let rows: Vec<_> = placed
        .iter()
        .map(|r| (r.drawer.id.as_u128(), r.score))
        .collect();
    assert_eq!(rows, [(1, 0.8), (11, 0.2)]);
}

#[test]
fn replaced_holders_come_after_the_live_ones_when_asked_for() {
    let mut old = holder(12, 0.9, &[0]);
    old.replaced = true;
    let mut m = matches(vec![old, holder(11, 0.3, &[0])], &[false], true);
    assert_eq!(placed(&m, ordinary(2), 4), [11, 1, 2]);
    m.include_replaced = true;
    assert_eq!(placed(&m, ordinary(2), 4), [11, 12, 1, 2]);
}

/// Section 3.2 in a longer question: replaced holders come after the live ones,
/// and take only held places the live ones left.
#[test]
fn a_longer_question_returns_replaced_holders_after_the_live_ones() {
    let old = |id: u128, score: f32, literals: &[usize]| {
        let mut holder = holder(id, score, literals);
        holder.replaced = true;
        holder
    };
    let place = |holders: Vec<ScoredHolder>, literals: usize, ranked, include, top_k| {
        let mut m = matches(holders, &vec![false; literals], false);
        m.include_replaced = include;
        placed(&m, ranked, top_k)
    };
    // The only holder was replaced and is out of the vector window.
    let only = || vec![old(12, 0.9, &[0])];
    assert_eq!(place(only(), 1, ordinary(9), true, 5), [1, 2, 3, 4, 12]);
    assert_eq!(place(only(), 1, ordinary(9), false, 5), [1, 2, 3, 4, 5]);

    let both = || vec![old(12, 0.9, &[0]), holder(11, 0.3, &[0])];
    assert_eq!(place(both(), 1, ordinary(9), true, 5), [1, 2, 3, 11, 12]);
    // The vector search ranked the replaced one first.
    let mut ranked = vec![hit(12, 0.95)];
    ranked.extend(ordinary(9));
    assert_eq!(place(both(), 1, ranked, true, 5), [1, 2, 3, 11, 12]);

    // Three places are held in five.
    let many = (12..20).map(|id| old(id, 0.9 - id as f32 * 0.01, &[0]));
    let got = place(many.collect(), 1, ordinary(9), true, 5);
    assert_eq!(got, [1, 2, 12, 13, 14]);
    let mut live: Vec<_> = (11..15).map(|id| holder(id, 0.3, &[0])).collect();
    live.push(old(30, 0.9, &[0]));
    assert_eq!(place(live, 1, ordinary(9), true, 5), [1, 2, 11, 12, 13]);

    // A literal without any row comes before a second row of another.
    let two = vec![
        holder(11, 0.3, &[0]),
        old(12, 0.9, &[0]),
        old(13, 0.1, &[1]),
    ];
    assert_eq!(place(two, 2, ordinary(9), true, 4), [1, 2, 11, 13]);
}

#[test]
fn palaces_share_one_set_of_places() {
    let first = matches(vec![holder(11, 0.3, &[0])], &[false], false);
    let mut old = holder(11, 0.9, &[0]);
    old.replaced = true;
    let second = matches(vec![old, holder(12, 0.4, &[0])], &[true], false);
    let all = ExactMatches::merged([ExactMatches::default(), first, second]);
    assert_eq!(all.holders.len(), 2);
    assert!(!all.holders[0].replaced, "the live copy stands");
    assert!(all.literals[0].1);
}

/// Section 3.2: a lifted ruling stays against a second match of a literal,
/// and gives way to the first one only when there is no other place.
#[test]
fn a_lifted_ruling_yields_only_to_the_first_match_of_a_literal() {
    let place = |m: &ExactMatches, ranked, top_k, kept: &[u128]| -> Vec<u128> {
        let kept: Vec<Uuid> = kept.iter().map(|id| Uuid::from_u128(*id)).collect();
        let placed = m.place_beside(ranked, None, top_k, &kept);
        placed.iter().map(|r| r.drawer.id.as_u128()).collect()
    };
    let many: Vec<_> = (11..20).map(|id| holder(id, 0.3, &[0])).collect();
    let m = matches(many, &[false], true);
    assert_eq!(place(&m, ordinary(5), 5, &[3]), [11, 12, 13, 14, 3]);

    let m = matches(vec![holder(11, 0.3, &[0])], &[false], false);
    assert_eq!(place(&m, ordinary(3), 3, &[3]), [1, 3, 11]);
    assert_eq!(place(&m, ordinary(2), 2, &[1, 2]), [1, 11]);
}
