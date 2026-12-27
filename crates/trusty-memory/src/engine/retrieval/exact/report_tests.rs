//! The report, its sums across palaces, and its note (#14232).

use serde_json::json;
use uuid::Uuid;

use super::super::report::{
    LiteralCount, LiteralIds, Searched, TextIndexState, TextSearchReason, TextSearchReport,
    TextSearchState,
};

fn ids(n: usize) -> Vec<Uuid> {
    (0..n).map(|_| Uuid::new_v4()).collect()
}

/// A finished count of `#5290` over the given drawers.
fn count(found: &[Uuid], superseded: &[Uuid], plain: &[Uuid]) -> LiteralCount {
    let mut c = LiteralCount {
        literal: "#5290".into(),
        ids: LiteralIds {
            found: found.iter().copied().collect(),
            superseded: superseded.iter().copied().collect(),
            plain: plain.iter().copied().collect(),
        },
        ..LiteralCount::default()
    };
    c.settle();
    c
}

fn report(count: LiteralCount) -> TextSearchReport {
    let mut r = TextSearchReport {
        exact: vec![count],
        ..TextSearchReport::default()
    };
    r.write_note();
    r
}

fn failed() -> TextSearchReport {
    let mut r = TextSearchReport {
        exact: vec![LiteralCount {
            literal: "#5290".into(),
            ..LiteralCount::default()
        }],
        ..TextSearchReport::default()
    };
    r.add_reason(TextSearchReason::ScanTimedOut);
    r
}

#[test]
fn the_report_serializes_to_the_documented_field() {
    let found = ids(3);
    let mut r = report(count(&found, &[], &ids(1)));
    r.count_shown(found);
    assert_eq!(
        serde_json::to_value(&r).expect("serialize"),
        json!({
            "state": "ok",
            "reasons": [],
            "exact": [{
                "literal": "#5290", "found": 3, "shown": 3, "superseded": 0,
                "plain": 1, "common": false
            }],
            "skipped": [],
            "index": { "state": "off", "missing": 0 },
            "note": "3 shown of 3 that hold #5290."
        })
    );
    let r = serde_json::to_value(failed()).expect("serialize");
    assert_eq!(r["state"], "failed");
    assert_eq!(r["reasons"], json!(["scan_timed_out"]));
    assert!(r["exact"][0]["found"].is_null());
}

#[test]
fn the_note_says_what_was_found() {
    let found = ids(30);
    let mut r = report(count(&found, &[], &[]));
    r.count_shown(found[..10].iter().copied());
    assert_eq!(r.note, "10 shown of 30 that hold #5290.");
    for (n, want) in [
        (1, "The only memory that holds #5290 was replaced."),
        (2, "All 2 memories that hold #5290 were replaced."),
    ] {
        assert_eq!(report(count(&[], &ids(n), &[])).note, want);
    }
    assert_eq!(
        report(count(&[], &[], &ids(4))).note,
        "The search found no memory in this store that holds #5290. 4 hold the plain number 5290."
    );
}

#[test]
fn nothing_found_is_said_only_when_everything_was_checked() {
    for (searched, want) in [
        (
            Searched::Store,
            "The search found no memory in this store that holds #5290.",
        ),
        (
            Searched::Room,
            "The search found no memory in this room that holds #5290.",
        ),
        (
            Searched::Wing,
            "The search found no memory in this wing that holds #5290.",
        ),
        (
            Searched::Stores(3),
            "The search found no memory in the 3 stores searched that holds #5290.",
        ),
    ] {
        let mut r = report(count(&[], &[], &[]));
        r.searched = searched;
        r.write_note();
        assert_eq!(r.note, want);
        r.add_reason(TextSearchReason::DrawersUnreadable);
        assert_eq!(
            r.note,
            "No match found, but some memories could not be checked."
        );
    }
    assert_eq!(
        failed().note,
        "The search for exact matches did not finish."
    );
}

#[test]
fn a_reason_only_ever_worsens_the_state() {
    let mut r = failed();
    r.add_reason(TextSearchReason::LiteralSkipped);
    r.add_reason(TextSearchReason::LiteralSkipped);
    assert_eq!(r.state, TextSearchState::Failed);
    assert_eq!(r.reasons.len(), 2);
    let mut r = TextSearchReport::default();
    r.set_index(TextIndexState::Ready, 0);
    assert_eq!(r.state, TextSearchState::Ok);
    r.set_index(TextIndexState::Behind, 4);
    assert_eq!(r.state, TextSearchState::Partial);
    assert_eq!(r.reasons, [TextSearchReason::IndexIncomplete]);
}

#[test]
fn shown_follows_the_final_list() {
    let found = ids(3);
    let mut r = report(count(&found, &[], &[]));
    r.count_shown(found.iter().copied().chain(ids(2)));
    assert_eq!(r.exact[0].shown, 3);
    r.count_shown([found[0]]);
    assert_eq!(r.exact[0].shown, 1);
}

#[test]
fn palaces_are_summed_with_each_drawer_counted_once() {
    let both = ids(2);
    let own = ids(1);
    let first = report(count(&both, &[], &own));
    let second = report(count(&[both[1], own[0]], &[], &[]));
    let mut sum =
        TextSearchReport::merged(vec![("a".into(), first), ("b".into(), second)], Vec::new());
    assert_eq!(sum.state, TextSearchState::Ok);
    // `own` is plain in one palace and exact in the other: it counts as exact.
    assert_eq!((sum.exact[0].found, sum.exact[0].plain), (Some(3), Some(0)));
    assert!(sum.palaces.is_empty());
    sum.count_shown([both[0]]);
    assert_eq!(sum.note, "1 shown of 3 that hold #5290.");
}

#[test]
fn a_failed_palace_leaves_the_sum_partial() {
    let ok = report(count(&[], &[], &[]));
    let sum = TextSearchReport::merged(
        vec![("a".into(), ok), ("b".into(), failed())],
        vec!["c".into()],
    );
    assert_eq!(sum.state, TextSearchState::Partial);
    assert_eq!(sum.exact[0].found, Some(0));
    let named: Vec<_> = sum.palaces.iter().map(|p| p.palace.as_str()).collect();
    assert_eq!(named, ["b", "c"]);
    assert_eq!(
        sum.note,
        "No match found, but some memories could not be checked."
    );

    let sum = TextSearchReport::merged(vec![("b".into(), failed())], Vec::new());
    assert_eq!(sum.state, TextSearchState::Failed);
    assert_eq!(sum.exact[0].found, None);
}

#[test]
fn the_note_is_shown_for_a_literal_or_a_bad_state() {
    assert!(!TextSearchReport::default().has_something_to_say());
    assert!(report(count(&[], &[], &[])).has_something_to_say());
    let mut bad = TextSearchReport::default();
    bad.add_reason(TextSearchReason::DrawersUnreadable);
    assert!(bad.has_something_to_say());
}

#[test]
fn a_ruling_of_another_store_is_named_apart() {
    let mut r = report(count(&[], &[], &[]));
    r.name_ruling("#5290");
    r.name_ruling("#5290");
    assert_eq!(r.exact[0].found, Some(0));
    assert_eq!(
        r.note,
        "The search found no memory in this store that holds #5290. A ruling in another store holds #5290."
    );
}

#[test]
fn a_long_list_of_skipped_literals_is_counted_in_the_note() {
    let mut r = TextSearchReport {
        skipped: (1..=12).map(|n| format!("#{n}00")).collect(),
        ..TextSearchReport::default()
    };
    r.write_note();
    assert_eq!(r.note, "Not looked up: #100, #200, #300 and 9 more.");
}

#[test]
fn a_later_cut_rewrites_the_count_and_the_note() {
    let found = ids(3);
    let mut r = report(count(&found, &[], &[]));
    r.count_shown(found.iter().copied());
    let mut field = serde_json::to_value(&r).expect("json");
    super::recount_shown(&mut field, |literal| {
        assert_eq!(literal, "#5290");
        1
    });
    assert_eq!(field["exact"][0]["shown"], json!(1));
    assert_eq!(field["note"], json!("1 shown of 3 that hold #5290."));
}
