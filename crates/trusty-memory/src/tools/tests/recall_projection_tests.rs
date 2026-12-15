//! Recall-projection tests — creator-tag hiding and the `min_score` floor
//! (owner ruling 2026-09-14, token savings).
//!
//! Why: both changes are projections over a recall result set, so they are
//! provable against synthetic `RecallResult`s without a palace, an embedder, or
//! a daemon. Driving them through a live recall would test the retrieval lanes
//! instead, and could not place a hit at exactly 0.38 or 0.46 — the band this
//! ruling is about.
//! What: builds drawers carrying the four `creator:*` tags a real MCP write
//! attaches plus topical ones, then asserts on the SERIALIZED JSON rather than
//! on the intermediate `Vec`, because the wire shape is what a caller pays for.
//! Test: this IS the test module.

use crate::engine::palace::Drawer;
use crate::engine::retrieval::RecallResult;
use crate::tools::recall_projection::{
    AttributedHit, MAX_CANDIDATE_WINDOW, RecallProjection, apply_score_floor, candidate_window,
    include_creator_tags_arg, min_score_arg, serialize_recall,
};
use serde_json::json;
use uuid::Uuid;

/// The attribution a real MCP write attaches to every drawer (DOC-53).
const CREATOR_TAGS: [&str; 4] = [
    "creator:client=claude-code",
    "creator:version=0.26.1",
    "creator:source=mcp",
    "creator:cwd=/Users/masa/projects/trusty-tools",
];

/// Build one hit at `layer`/`score` carrying both topical and creator tags.
fn hit(layer: u8, score: f32, topical: &[&str]) -> RecallResult {
    let mut drawer = Drawer::new(Uuid::nil(), "recall projection fixture body");
    drawer.importance = 0.5;
    drawer.tags = topical
        .iter()
        .map(|t| (*t).to_string())
        .chain(CREATOR_TAGS.iter().map(|t| (*t).to_string()))
        .collect();
    RecallResult {
        drawer,
        score,
        layer,
    }
}

/// The `tags` array of every hit in a serialized recall response.
fn tag_arrays(response: &serde_json::Value) -> Vec<Vec<String>> {
    response["results"]
        .as_array()
        .expect("results array")
        .iter()
        .map(|r| {
            r["tags"]
                .as_array()
                .expect("tags array")
                .iter()
                .map(|t| t.as_str().expect("tag string").to_string())
                .collect()
        })
        .collect()
}

fn no_floor(include_creator_tags: bool) -> RecallProjection {
    RecallProjection {
        include_creator_tags,
        dropped_below_floor: 0,
        rulings_degraded: Vec::new(),
    }
}

/// The hits as own hits of palace `alpha`, as `serialize_recall` takes them
/// (#13536).
fn own(results: Vec<RecallResult>) -> Vec<AttributedHit> {
    results
        .into_iter()
        .map(|result| AttributedHit {
            palace_id: "alpha".to_string(),
            result,
        })
        .collect()
}

/// Why: the default projection is the whole point of the ruling — a caller that
/// changes nothing must stop paying for provenance.
/// What: serializes one hit with four creator tags and two topical ones under
/// the default projection and asserts on the emitted `tags` values.
/// Test: this test.
#[test]
fn creator_tags_are_hidden_by_default() {
    let response = serialize_recall(
        "alpha",
        "q",
        own(vec![hit(2, 0.9, &["rust", "retrieval"])]),
        &no_floor(false),
    );
    assert_eq!(tag_arrays(&response), vec![vec!["rust", "retrieval"]]);
}

/// Why: hiding must be a projection, not a deletion — an audit ("who wrote
/// this?") has to be able to get the same attribution back out.
/// What: same fixture with `include_creator_tags: true`; the stored order is
/// preserved, so the topical tags still lead.
/// Test: this test.
#[test]
fn creator_tags_come_back_when_the_flag_is_set() {
    let response = serialize_recall(
        "alpha",
        "q",
        own(vec![hit(2, 0.9, &["rust", "retrieval"])]),
        &no_floor(true),
    );
    let mut expected = vec!["rust".to_string(), "retrieval".to_string()];
    expected.extend(CREATOR_TAGS.iter().map(|t| (*t).to_string()));
    assert_eq!(tag_arrays(&response), vec![expected]);
}

/// Why (#10609): the `superseded-by:<id>` retirement marker is internal; a
/// historical search reports it as `superseded_by`, so showing the raw tag too
/// is noise that an agent could copy back onto a live write.
/// What: a hit carrying the marker; the serialized tags omit it under both
/// the default and the `include_creator_tags` projection.
/// Test: this test.
#[test]
fn the_retirement_marker_is_never_shown_as_a_tag() {
    let mut marked = hit(2, 0.9, &["rust"]);
    marked.drawer.mark_retired_by(Uuid::new_v4());
    for include in [false, true] {
        let response =
            serialize_recall("alpha", "q", own(vec![marked.clone()]), &no_floor(include));
        let tags = &tag_arrays(&response)[0];
        assert!(tags.contains(&"rust".to_string()), "{tags:?}");
        assert!(
            tags.iter().all(|t| !t.starts_with("superseded-by:")),
            "include_creator_tags={include}: {tags:?}"
        );
    }
}

/// Why: 0.38 and 0.46 are the observed band this ruling names, so the floor is
/// asserted at exactly the two values it was chosen to separate.
/// What: a floor of 0.4 over one 0.38 hit and one 0.46 hit.
/// Test: this test.
#[test]
fn score_floor_drops_below_and_keeps_above() {
    let mut results = vec![hit(2, 0.46, &["kept"]), hit(2, 0.38, &["dropped"])];
    let dropped = apply_score_floor(&mut results, Some(0.4), 10);
    assert_eq!(dropped, 1);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].drawer.tags[0], "kept");
}

/// Why: L0 scores a flat 1.0 and L1 scores by importance, so neither is a
/// similarity — a floor that filtered them would strip the palace's baseline
/// grounding on a number that never meant relevance.
/// What: L0 and L1 hits scored at 0.10 and 0.25 against a 0.4 floor, alongside
/// an L2 hit at 0.30 that must go.
/// Test: this test.
#[test]
fn score_floor_keeps_identity_and_essential_layers() {
    let mut results = vec![
        hit(0, 0.10, &["identity"]),
        hit(1, 0.25, &["essential"]),
        hit(2, 0.30, &["semantic"]),
    ];
    let dropped = apply_score_floor(&mut results, Some(0.4), 10);
    assert_eq!(dropped, 1);
    let survivors: Vec<&str> = results.iter().map(|r| r.drawer.tags[0].as_str()).collect();
    assert_eq!(survivors, vec!["identity", "essential"]);
}

/// Why: the ordering is the contract. Truncating first would let a below-floor
/// hit occupy one of the caller's `top_k` slots and then disappear, so the
/// caller would pay a slot for a hit it never sees.
/// What: six hits alternating above and below a 0.4 floor, `top_k` 3. Filtering
/// first leaves the three above-floor hits; truncating first would leave two.
/// Test: this test.
#[test]
fn score_floor_applies_before_top_k() {
    let mut results = vec![
        hit(2, 0.90, &["a"]),
        hit(2, 0.35, &["b"]),
        hit(2, 0.80, &["c"]),
        hit(2, 0.30, &["d"]),
        hit(2, 0.70, &["e"]),
        hit(2, 0.20, &["f"]),
    ];
    let dropped = apply_score_floor(&mut results, Some(0.4), 3);
    assert_eq!(dropped, 3);
    let kept: Vec<&str> = results.iter().map(|r| r.drawer.tags[0].as_str()).collect();
    assert_eq!(kept, vec!["a", "c", "e"]);
}

/// Why: a short result list is ambiguous between "the corpus had no more" and
/// "the floor removed them", and a caller tuning the floor needs to tell those
/// apart.
/// What: asserts the envelope carries the count, and that it is present as `0`
/// when no floor ran.
/// Test: this test.
#[test]
fn recall_response_reports_the_dropped_count() {
    let mut results = vec![hit(2, 0.46, &["kept"]), hit(2, 0.38, &["gone"])];
    let dropped_below_floor = apply_score_floor(&mut results, Some(0.4), 10);
    let filtered = serialize_recall(
        "alpha",
        "q",
        own(results),
        &RecallProjection {
            include_creator_tags: false,
            dropped_below_floor,
            rulings_degraded: Vec::new(),
        },
    );
    assert_eq!(filtered["dropped_below_floor"], json!(1));

    let unfiltered = serialize_recall(
        "alpha",
        "q",
        own(vec![hit(2, 0.9, &["x"])]),
        &no_floor(false),
    );
    assert_eq!(unfiltered["dropped_below_floor"], json!(0));
}

/// Why: existing callers pass neither argument and must see no change.
/// What: an args object with only `query` yields no floor and no attribution.
/// Test: this test.
#[test]
fn min_score_arg_is_absent_by_default() {
    let args = json!({ "query": "anything" });
    assert_eq!(
        min_score_arg(&args, "memory_recall").expect("no floor"),
        None
    );
    assert!(!include_creator_tags_arg(&args));
    // An explicit null is "no floor" too, not a malformed floor.
    let nulled = json!({ "min_score": null });
    assert_eq!(
        min_score_arg(&nulled, "memory_recall").expect("null is absent"),
        None
    );
    assert_eq!(
        min_score_arg(&json!({ "min_score": 0.4 }), "memory_recall").expect("numeric"),
        Some(0.4)
    );
    // JSON does not distinguish an integer's type from `0.4`'s.
    assert_eq!(
        min_score_arg(&json!({ "min_score": 1 }), "memory_recall").expect("integer"),
        Some(1.0)
    );
}

/// Why: a present-but-unusable floor must not resolve to the same answer as no
/// floor. Doing so returns an unfiltered set beside `dropped_below_floor: 0`,
/// which a caller reads as "nothing was below the floor" — it cannot tell a
/// floor that matched everything from a floor that never ran. An argument whose
/// whole job is to exclude must fail closed.
/// What: a bool and an array both error, and the message names the tool so the
/// caller knows which call was rejected.
/// Test: this test.
#[test]
fn min_score_arg_rejects_a_non_numeric_value() {
    let err = min_score_arg(&json!({ "min_score": true }), "memory_recall")
        .expect_err("a bool floor must be rejected");
    assert!(
        err.to_string()
            .contains("memory_recall: 'min_score' must be a number"),
        "unexpected message: {err}"
    );
    assert!(min_score_arg(&json!({ "min_score": [0.4] }), "memory_recall_deep").is_err());
}

/// Why: `"0.4"` is the most likely spelling of this bug — a client that
/// stringifies its arguments. Coercing it would hide the client defect; leaving
/// it as "no floor" would hide the filter never running. Neither is acceptable,
/// so it is rejected outright.
/// What: a numeric string errors rather than parsing to `0.4`.
/// Test: this test.
#[test]
fn min_score_arg_rejects_a_numeric_string() {
    let err = min_score_arg(&json!({ "min_score": "0.4" }), "memory_recall")
        .expect_err("a quoted floor must be rejected, not coerced");
    assert!(
        err.to_string().contains("must be a number"),
        "unexpected message: {err}"
    );
}

/// Why: the lanes truncate to the count they are handed, so applying the floor
/// to exactly `top_k` candidates leaves the caller short by however many the
/// floor removed. The widened window is what gives the floor something to
/// backfill from.
/// What: no floor means no widening — an unfiltered recall must not pay for
/// candidates it will never drop.
/// Test: this test.
#[test]
fn candidate_window_is_top_k_without_a_floor() {
    assert_eq!(candidate_window(10, None), 10);
    assert_eq!(candidate_window(500, None), 500);
}

/// Why: the widening is bounded work, not proportional work — an uncapped
/// factor would ask both the HNSW lane and BM25 for 2000 candidates at
/// `top_k: 500`.
/// What: 4x below the cap, clamped at the cap above it, and never below what
/// the caller actually asked for.
/// Test: this test.
#[test]
fn candidate_window_widens_and_caps_with_a_floor() {
    assert_eq!(candidate_window(3, Some(0.4)), 12);
    assert_eq!(candidate_window(10, Some(0.4)), 40);
    assert_eq!(candidate_window(500, Some(0.4)), 500);
    assert!(candidate_window(100, Some(0.4)) <= MAX_CANDIDATE_WINDOW);
}

/// Why: this is the finding's whole point — before the widening, a `top_k` of 3
/// fetched 3 candidates, and a floor that removed 2 of them returned 1. The two
/// halves have to compose: a window wide enough to hold the candidates, then a
/// floor that leaves `top_k` of them.
/// What: `top_k: 3` widens to 12, so all six candidates reach the floor; three
/// are below it and the caller still gets three qualifying hits, not one.
/// Test: this test.
#[test]
fn a_widened_window_fills_top_k_after_the_floor() {
    let top_k = 3;
    let fetch_k = candidate_window(top_k, Some(0.4));
    let mut candidates = vec![
        hit(2, 0.90, &["a"]),
        hit(2, 0.35, &["b"]),
        hit(2, 0.80, &["c"]),
        hit(2, 0.30, &["d"]),
        hit(2, 0.70, &["e"]),
        hit(2, 0.20, &["f"]),
    ];
    assert!(
        candidates.len() <= fetch_k,
        "the widened window must hold every candidate: {} > {fetch_k}",
        candidates.len()
    );
    let dropped = apply_score_floor(&mut candidates, Some(0.4), top_k);
    assert_eq!(dropped, 3);
    assert_eq!(candidates.len(), top_k);
    let kept: Vec<&str> = candidates
        .iter()
        .map(|r| r.drawer.tags[0].as_str())
        .collect();
    assert_eq!(kept, vec!["a", "c", "e"]);
}

/// `response` with every hit's `tags` removed, so two projections of the same
/// hits compare on everything the tag projection does not control.
fn without_tags(mut response: serde_json::Value) -> serde_json::Value {
    for row in response["results"].as_array_mut().expect("results array") {
        row.as_object_mut().expect("result object").remove("tags");
    }
    response
}

/// Why: the ruling's stated motive is token savings, so the saving is measured
/// rather than asserted in prose. A share-of-response floor moved with every
/// unrelated per-hit field (37%, then 29.5% once #13536 added `palace_id`)
/// while the saving itself stayed at 984 bytes, so the saving is accounted for
/// byte for byte instead.
/// What: serializes the same eight-hit response both ways. With `tags` removed
/// the two must be identical, so the projection changes nothing else; and the
/// size difference must equal every hit's creator tags as they sit in its
/// `tags` array (123 bytes a hit on this fixture). Run with `-- --nocapture`
/// for the numbers.
/// Test: this test.
#[test]
fn eight_hit_recall_response_shrinks_without_creator_tags() {
    const HITS: usize = 8;
    let results: Vec<RecallResult> = (0..HITS)
        .map(|i| hit(2, 0.9 - (i as f32) * 0.05, &["rust", "retrieval"]))
        .collect();
    let with_creator = serialize_recall("alpha", "q", own(results.clone()), &no_floor(true));
    let without_creator = serialize_recall("alpha", "q", own(results), &no_floor(false));
    let with_len = with_creator.to_string().len();
    let without_len = without_creator.to_string().len();
    // One hit's creator tags inside its `tags` array: the array form of
    // CREATOR_TAGS with its `[` and `]` traded for the comma that joins it to
    // the last topical tag.
    let creator_array = serde_json::to_string(&CREATOR_TAGS).expect("serialize");
    let per_hit = creator_array.len() - 1;
    println!(
        "8-hit recall response: {with_len} bytes with creator tags, {without_len} without \
         ({per_hit} creator-tag bytes a hit)"
    );
    assert_eq!(
        with_len.checked_sub(without_len),
        Some(HITS * per_hit),
        "the default projection must save every creator-tag byte on every hit: \
         {without_len} bytes vs {with_len} bytes"
    );
    assert_eq!(
        without_tags(with_creator),
        without_tags(without_creator),
        "the creator-tag projection must change nothing but `tags`"
    );
}
