//! mm-T0q: the recall handlers record each tagged recall's outcome for the
//! scope gate's widen rule.
//!
//! Why: the gate decides `memory_recall_all` on what the selected palace's
//! recall found; that outcome is recorded here, by the real handler, so a
//! gate test with a hand-written record cannot hide a handler that never
//! records.
//! What: drives `dispatch_tool` against a tempdir-rooted `AppState`, with the
//! session tag the gate would set.
//! Test: this IS the test module.

use super::*;
use crate::scope::SCOPE_SESSION_ARG;

/// Read a palace's last-used stamp from disk.
fn stamp_on_disk(state: &AppState, palace: &str) -> Option<u64> {
    let id = crate::engine::palace::PalaceId::new(palace);
    let data_dir = state.registry.peek(&id)?.data_dir.clone()?;
    crate::palace_last_used::read(&data_dir)
}

/// Why: a hit on the selected palace is the answer; it touches that palace
/// and opens no wider search.
/// Catches: a hit recorded as a miss (every recall would widen), or a recall
/// that stopped stamping the palace it searched.
/// Test: itself.
#[tokio::test]
async fn a_hit_touches_the_palace_and_opens_no_widen() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({"name": "seq-hit"}))
        .await
        .expect("palace_create");
    dispatch_tool(
        &state,
        "memory_remember",
        json!({
            "palace": "seq-hit",
            "text": "Quokkas are the happiest marsupials in Australia by general consensus",
            "room": "General",
        }),
    )
    .await
    .expect("memory_remember");
    state.palace_last_used.clear();
    let out = dispatch_tool(
        &state,
        "memory_recall",
        json!({
            "palace": "seq-hit",
            "query": "Quokkas marsupials Australia",
            "top_k": 5,
            SCOPE_SESSION_ARG: "sess-a",
        }),
    )
    .await
    .expect("memory_recall");
    let results = out["results"].as_array().expect("results");
    assert!(!results.is_empty(), "the remembered drawer is a hit: {out}");
    assert!(
        stamp_on_disk(&state, "seq-hit").is_some(),
        "the palace is touched"
    );
    assert!(
        !state.scope.sequence.may_widen("sess-a"),
        "a hit opens no widen"
    );
}

/// Why: a completed search of the selected palace that finds nothing is the
/// miss that lets the caller widen; an error after it closes the widen again.
/// Catches: a handler that records nothing for a tagged recall, or an error
/// that leaves an earlier miss standing.
/// Test: itself.
#[tokio::test]
async fn a_miss_on_an_empty_palace_opens_the_widen() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({"name": "seq-empty"}))
        .await
        .expect("palace_create");
    let recall = |palace: &str| {
        let mut args = json!({ "palace": palace, "query": "nothing here" });
        args[SCOPE_SESSION_ARG] = json!("sess-a");
        args
    };
    let out = dispatch_tool(&state, "memory_recall", recall("seq-empty"))
        .await
        .expect("memory_recall");
    assert_eq!(out["results"], json!([]), "{out}");
    assert!(state.scope.sequence.may_widen("sess-a"), "a real miss");

    // An untagged recall records nothing for the session.
    dispatch_tool(
        &state,
        "memory_recall",
        json!({"palace": "seq-empty", "query": "x"}),
    )
    .await
    .expect("memory_recall");
    assert!(state.scope.sequence.may_widen("sess-a"));

    // A recall that fails (no such palace) is not a miss.
    let failed = dispatch_tool(&state, "memory_recall_deep", recall("seq-absent")).await;
    assert!(failed.is_err(), "{failed:?}");
    assert!(
        !state.scope.sequence.may_widen("sess-a"),
        "an error closes it"
    );
}

/// Why: mm-T0r — the real recall path must leave the below-floor rows out of
/// `results`, or the sequence would read them as a hit. With `min_score` above
/// any similarity, the remembered drawer is cut and counted, and the recall is
/// a miss; without a floor the same recall is a hit.
/// Catches: a recall path that keeps below-floor rows in `results`, or an
/// L0/L1 row read as a hit.
/// Test: itself.
#[tokio::test]
async fn a_recall_whose_rows_all_fall_below_the_floor_opens_the_widen() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({"name": "seq-floor"}))
        .await
        .expect("palace_create");
    dispatch_tool(
        &state,
        "memory_remember",
        json!({
            "palace": "seq-floor",
            "text": "Quokkas are the happiest marsupials in Australia by general consensus",
            "room": "General",
        }),
    )
    .await
    .expect("memory_remember");
    let recall = |min_score: Option<f64>| {
        let mut args = json!({ "palace": "seq-floor", "query": "Quokkas marsupials Australia" });
        args[SCOPE_SESSION_ARG] = json!("sess-a");
        if let Some(floor) = min_score {
            args["min_score"] = json!(floor);
        }
        args
    };
    let floored = dispatch_tool(&state, "memory_recall", recall(Some(2.0)))
        .await
        .expect("memory_recall");
    let rows = floored["results"].as_array().expect("results");
    assert!(
        rows.iter()
            .all(|r| r["layer"].as_u64().is_some_and(|l| l < 2)),
        "only L0/L1 rows pass a floor above any similarity: {floored}"
    );
    assert!(
        floored["dropped_below_floor"].as_u64().unwrap_or(0) >= 1,
        "{floored}"
    );
    assert!(state.scope.sequence.may_widen("sess-a"), "a floored miss");

    let hit = dispatch_tool(&state, "memory_recall", recall(None))
        .await
        .expect("memory_recall");
    assert!(
        hit["results"]
            .as_array()
            .expect("results")
            .iter()
            .any(|r| r["layer"].as_u64().is_some_and(|l| l >= 2)),
        "{hit}"
    );
    assert!(!state.scope.sequence.may_widen("sess-a"), "a hit closes it");
}
