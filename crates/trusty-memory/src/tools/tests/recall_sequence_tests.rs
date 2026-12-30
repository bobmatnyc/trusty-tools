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

/// The remembered drawer of [`crowded_palace`]. A recall for this exact text
/// ranks it first in the vector lane, whatever the mock embedder's hash
/// scores the other drawers at.
pub(super) const QUOKKA: &str =
    "Quokkas are the happiest marsupials in Australia by general consensus";

/// A palace whose recalls carry an L0 identity row and an L1 essential row
/// beside the lane: one remembered drawer about quokkas, one unrelated note
/// (importance 1.0), and an identity written before the palace reopens.
/// Returns the quokka drawer's id.
pub(super) async fn crowded_palace(state: &AppState, name: &str) -> String {
    dispatch_tool(state, "palace_create", json!({"name": name}))
        .await
        .expect("palace_create");
    let quokka = remember(state, name, QUOKKA).await;
    dispatch_tool(
        state,
        "memory_note",
        json!({"palace": name, "content": "The deploy target for the billing service is prod-east"}),
    )
    .await
    .expect("memory_note");
    let id = crate::engine::palace::PalaceId::new(name);
    let data_dir = state
        .registry
        .peek(&id)
        .and_then(|h| h.data_dir.clone())
        .expect("palace data dir");
    crate::engine::store::palace_store::PalaceStore::save_identity(
        &id,
        "This palace holds the sequence test's facts",
        &data_dir,
    )
    .expect("identity");
    // The identity loads at open: reopen the palace, writable.
    reopen_writable(state, name).await;
    quokka
}

/// Drop the cached handle of palace `name` and reopen it writable.
///
/// Why: the identity loads only at open, so a fixture that saves one must
/// reopen the palace. `registry.remove` drops the cached handle, but the
/// old handle's KG writer task (`KgWriter::spawn`) still holds the redb file
/// lock until the runtime polls the aborted task. A reopen in that window
/// meets the held lock, and the test registry (`OpenIntent::ReadOnlyClient`)
/// opens a read-only snapshot, which refuses every later write.
/// What: removes and reopens until the reopened handle is not read-only,
/// yielding 10 ms between tries; panics after 100 tries.
/// Test: the fixtures of `top_k_counts_matches_only_behind_crowded_context`,
/// `bm25_decides_the_one_slot` and
/// `recall_all_counts_matches_only_and_returns_the_context_apart`.
pub(super) async fn reopen_writable(state: &AppState, name: &str) {
    let id = crate::engine::palace::PalaceId::new(name);
    for _ in 0..100 {
        state.registry.remove(&id);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let handle = open_palace_handle(state, name).expect("reopen palace");
        if !handle.is_read_only() {
            return;
        }
    }
    panic!("palace {name} stayed read-only: the old handle still holds the file lock");
}

/// Remember `text` in `palace` and return the new drawer's id.
pub(super) async fn remember(state: &AppState, palace: &str, text: &str) -> String {
    let out = dispatch_tool(
        state,
        "memory_remember",
        json!({"palace": palace, "text": text, "room": "General"}),
    )
    .await
    .expect("memory_remember");
    out["drawer_id"].as_str().expect("drawer_id").to_string()
}

/// A tagged `top_k = 1` recall of `palace` for `query`, with `min_score`.
fn top_one(palace: &str, query: &str, min_score: Option<f64>) -> Value {
    let mut args = json!({ "palace": palace, "query": query, "top_k": 1 });
    args[SCOPE_SESSION_ARG] = json!("sess-a");
    if let Some(floor) = min_score {
        args["min_score"] = json!(floor);
    }
    args
}

/// Why: mm-T0r (delta critic MEDIUM, owner "fix the false miss ASAP") — a
/// `top_k = 1` recall of a palace with an identity row (score 1.0) and an
/// essential row is a hit, and must not open the widen. Bob's ruling (mm-T0r,
/// 16:09:54Z): the one slot holds the matched drawer, not the identity row.
/// Catches: the hit/miss decision taken on rows the identity row crowded out.
/// Test: itself.
#[tokio::test]
async fn a_top_k_one_hit_behind_the_identity_row_does_not_widen() {
    let (state, _tmp) = test_state();
    let quokka = crowded_palace(&state, "seq-crowd").await;
    let out = dispatch_tool(&state, "memory_recall", top_one("seq-crowd", QUOKKA, None))
        .await
        .expect("memory_recall");
    let rows = out["results"].as_array().expect("results");
    assert_eq!(rows.len(), 1, "top_k is unchanged: {out}");
    assert_eq!(
        rows[0]["drawer_id"],
        json!(quokka),
        "the one slot holds the matched drawer: {out}"
    );
    assert!(
        !state.scope.sequence.may_widen("sess-a"),
        "the lane found the drawer: a hit, no widen: {out}"
    );
}

/// Why: mm-T0r — the paired true miss. With a floor above any similarity no
/// query-scored row survives, so the same crowded recall is a miss and may
/// widen; the identity and essential rows are no hit.
/// Catches: a fix that reads every crowded recall as a hit.
/// Test: itself.
#[tokio::test]
async fn a_floored_miss_behind_the_identity_row_widens() {
    let (state, _tmp) = test_state();
    let _quokka = crowded_palace(&state, "seq-crowd-miss").await;
    let out = dispatch_tool(
        &state,
        "memory_recall",
        top_one("seq-crowd-miss", "Quokkas marsupials Australia", Some(2.0)),
    )
    .await
    .expect("memory_recall");
    let rows = out["results"].as_array().expect("results");
    assert!(
        rows.iter()
            .all(|r| r["layer"].as_u64().is_some_and(|l| l < 2)),
        "{out}"
    );
    assert!(
        out["dropped_below_floor"].as_u64().unwrap_or(0) >= 1,
        "{out}"
    );
    assert!(
        state.scope.sequence.may_widen("sess-a"),
        "a true miss: {out}"
    );
}

/// Why: mm-T0r (delta critic HIGH) — with the opt-in BM25 lane on, the fused
/// rows are cut again before the handler judges them, so the verdict must not
/// depend on what that cut keeps. A `top_k = 1` recall of a crowded palace,
/// with a matching drawer in both lanes, is a hit, and (Bob's ruling) its one
/// slot holds that drawer.
/// Catches: a verdict read off the cut rows on the BM25 fusion path.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bm25_fused_hit_behind_the_identity_row_does_not_widen() {
    let (state, _tmp) = test_state();
    let lane = crate::bm25_lane::Bm25Lane::with_limits(state.data_root.clone(), 3, None);
    let state = state.with_bm25_lane(lane);
    let quokka = crowded_palace(&state, "seq-crowd-bm25").await;
    let out = dispatch_tool(
        &state,
        "memory_recall",
        top_one("seq-crowd-bm25", QUOKKA, None),
    )
    .await
    .expect("memory_recall");
    let rows = out["results"].as_array().expect("results");
    assert_eq!(rows.len(), 1, "top_k is unchanged: {out}");
    assert_eq!(
        rows[0]["drawer_id"],
        json!(quokka),
        "the one slot holds the matched drawer: {out}"
    );
    assert!(out.get(crate::scope::SCOPE_QUERY_HIT).is_none(), "{out}");
    assert!(
        !state.scope.sequence.may_widen("sess-a"),
        "both lanes found the drawer: a hit, no widen: {out}"
    );
}
