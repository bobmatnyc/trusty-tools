//! mm-T0r (refs #14699): what a single-palace recall shows the caller.
//!
//! Why: Bob's ruling, verified by the Architect at 16:09:54Z — "If I ask for
//! one result, I should get the actual matching memory." `top_k` counts query
//! matches only; the L0 identity row and the L1 essential rows ride beside
//! them in `context` and take no slot. These are the visible-result tests;
//! the widen verdict tests stay in `recall_sequence_tests`.
//! What: drives `dispatch_tool` (the native path) and `handle_message`
//! `tools/call` (the MCP path) against a tempdir-rooted `AppState` with the
//! mock embedder. Each query is the exact text of the drawer it must find, so
//! that drawer ranks first in the vector lane whatever the mock's hash scores
//! the others at.
//! Test: this IS the test module.

use super::recall_sequence_tests::{QUOKKA, crowded_palace, remember, reopen_writable};
use super::*;
use crate::scope::SCOPE_SESSION_ARG;

/// The `results` rows of a recall response.
fn results(out: &Value) -> &Vec<Value> {
    out["results"].as_array().expect("results")
}

/// The `context` rows of a recall response.
fn context(out: &Value) -> &Vec<Value> {
    out["context"].as_array().expect("context")
}

/// The drawer ids of `rows`.
fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .filter_map(|r| r["drawer_id"].as_str())
        .collect()
}

/// The identity row's drawer id.
fn identity_id() -> String {
    uuid::Uuid::nil().to_string()
}

/// Why: Bob's ruling — a `top_k = 1` recall of a palace with an identity row
/// and an essential row returns the matched drawer in its one slot, on both
/// recall tools, with and without the scope gate's session tag; the identity
/// row is in `context`.
/// Catches: the L0 identity row (score 1.0) taking the only slot.
/// Test: itself.
#[tokio::test]
async fn a_top_k_one_recall_returns_the_matched_drawer_on_both_tools() {
    let (state, _tmp) = test_state();
    let quokka = crowded_palace(&state, "topk-one").await;
    for tool in ["memory_recall", "memory_recall_deep"] {
        for tagged in [false, true] {
            let mut args = json!({"palace": "topk-one", "query": QUOKKA, "top_k": 1});
            if tagged {
                args[SCOPE_SESSION_ARG] = json!("sess-a");
            }
            let out = dispatch_tool(&state, tool, args).await.expect("recall");
            assert_eq!(
                ids(results(&out)),
                [quokka.as_str()],
                "{tool} tagged={tagged}: the one slot holds the match: {out}"
            );
            assert!(
                ids(context(&out)).contains(&identity_id().as_str()),
                "{tool} tagged={tagged}: the identity row is still delivered: {out}"
            );
        }
    }
}

/// Why: Bob's ruling for `top_k > 1` — with an identity row and six essential
/// notes, a `top_k = 3` recall returns three query matches, the best first;
/// every L0/L1 row is in `context` and none appears twice.
/// Catches: L0/L1 rows taking `top_k` slots at the engine's cut or the
/// final one.
/// Test: itself.
#[tokio::test]
async fn top_k_counts_matches_only_behind_crowded_context() {
    let (state, _tmp) = test_state();
    let quokka = crowded_palace(&state, "topk-many").await;
    for n in 0..6 {
        dispatch_tool(
            &state,
            "memory_note",
            json!({"palace": "topk-many", "content": format!("Essential note {n}: the billing cutoff is day {n}")}),
        )
        .await
        .expect("memory_note");
    }
    for text in [
        "Quokka fact two: they live on Rottnest Island off Perth",
        "Quokka fact three: they eat leaves and grasses at night",
    ] {
        remember(&state, "topk-many", text).await;
    }
    let out = dispatch_tool(
        &state,
        "memory_recall",
        json!({"palace": "topk-many", "query": QUOKKA, "top_k": 3}),
    )
    .await
    .expect("memory_recall");
    let rows = results(&out);
    assert_eq!(rows.len(), 3, "three matches: {out}");
    assert!(
        rows.iter()
            .all(|r| r["layer"].as_u64().is_some_and(|l| l >= 2)),
        "every result is a query match: {out}"
    );
    assert_eq!(rows[0]["drawer_id"], json!(quokka), "{out}");
    let context = context(&out);
    assert!(
        context
            .iter()
            .all(|r| r["layer"].as_u64().is_some_and(|l| l < 2)),
        "{out}"
    );
    assert!(ids(context).contains(&identity_id().as_str()), "{out}");
    let shown = ids(rows);
    assert!(
        ids(context).iter().all(|id| !shown.contains(id)),
        "no drawer is both a match and context: {out}"
    );
}

/// Why: Bob's ruling, point 3 — a drawer that is both essential (an L1 note)
/// and a query match appears once, as a match.
/// Catches: the L1 copy left in `context` beside its match row.
/// Test: itself.
#[tokio::test]
async fn a_match_that_is_also_essential_appears_once_as_a_match() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({"name": "topk-dup"}))
        .await
        .expect("palace_create");
    let note = dispatch_tool(
        &state,
        "memory_note",
        json!({"palace": "topk-dup", "content": QUOKKA}),
    )
    .await
    .expect("memory_note");
    let id = note["drawer_id"].as_str().expect("drawer_id").to_string();
    for tool in ["memory_recall", "memory_recall_deep"] {
        let out = dispatch_tool(
            &state,
            tool,
            json!({"palace": "topk-dup", "query": QUOKKA, "top_k": 5}),
        )
        .await
        .expect("recall");
        let as_match = ids(results(&out)).iter().filter(|d| **d == id).count();
        let as_context = ids(context(&out)).iter().filter(|d| **d == id).count();
        assert_eq!((as_match, as_context), (1, 0), "{tool}: {out}");
    }
}

/// Why: Bob's ruling — a recall whose every query-scored row falls below the
/// floor returns no matches, still delivers the identity row in `context`,
/// counts the floored rows, and is the miss that may widen.
/// Catches: an L0/L1 row shown as a result of a miss.
/// Test: itself.
#[tokio::test]
async fn a_true_miss_returns_no_matches_and_keeps_the_context() {
    let (state, _tmp) = test_state();
    crowded_palace(&state, "topk-miss").await;
    let mut args = json!({"palace": "topk-miss", "query": QUOKKA, "top_k": 1, "min_score": 2.0});
    args[SCOPE_SESSION_ARG] = json!("sess-a");
    let out = dispatch_tool(&state, "memory_recall", args)
        .await
        .expect("memory_recall");
    assert_eq!(out["results"], json!([]), "{out}");
    assert!(
        ids(context(&out)).contains(&identity_id().as_str()),
        "{out}"
    );
    assert!(
        out["dropped_below_floor"].as_u64().unwrap_or(0) >= 1,
        "{out}"
    );
    assert!(state.scope.sequence.may_widen("sess-a"), "a miss: {out}");
}

/// Why: Bob's ruling, point 5 — the floor is unchanged, and
/// `dropped_below_floor` counts the match rows it removes. Without a floor a
/// `top_k = 10` recall of a two-drawer palace returns its matches; a floor
/// above any similarity removes exactly those, and the context is the same.
/// Catches: the floor applied to, or counted over, the context rows.
/// Test: itself.
#[tokio::test]
async fn the_floor_counts_only_the_matches_it_removes() {
    let (state, _tmp) = test_state();
    crowded_palace(&state, "topk-floor").await;
    let recall = |min_score: Option<f64>| {
        let mut args = json!({"palace": "topk-floor", "query": QUOKKA, "top_k": 10});
        if let Some(floor) = min_score {
            args["min_score"] = json!(floor);
        }
        dispatch_tool(&state, "memory_recall", args)
    };
    let open = recall(None).await.expect("memory_recall");
    let matches = results(&open);
    assert!(!matches.is_empty(), "{open}");
    assert!(
        matches
            .iter()
            .all(|r| r["layer"].as_u64().is_some_and(|l| l >= 2)),
        "{open}"
    );
    assert_eq!(open["dropped_below_floor"], json!(0), "{open}");
    let floored = recall(Some(2.0)).await.expect("memory_recall");
    assert_eq!(floored["results"], json!([]), "{floored}");
    assert_eq!(
        floored["dropped_below_floor"],
        json!(matches.len()),
        "the floor removed the matches and nothing else: {floored}"
    );
    assert!(
        ids(context(&floored)).contains(&identity_id().as_str()),
        "{floored}"
    );
}

/// The parsed tool result of a `tools/call` reply.
fn tool_result(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool text: {reply}"));
    serde_json::from_str(text).expect("tool result is JSON")
}

/// Why: Bob's ruling on the MCP path — a `tools/call` of either recall tool at
/// `top_k = 1` returns the matched drawer in its one slot, with the BM25 lane
/// off and on, and the identity row in `context`.
/// Catches: a fix applied to `dispatch_tool` callers only, or lost in the
/// BM25 fusion's cut.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tools_call_recall_returns_the_matched_drawer_at_top_k_one() {
    for bm25 in [false, true] {
        let (state, _tmp) = test_state();
        let state = if bm25 {
            let lane = crate::bm25_lane::Bm25Lane::with_limits(state.data_root.clone(), 3, None);
            state.with_bm25_lane(lane)
        } else {
            state
        };
        let quokka = crowded_palace(&state, "topk-mcp").await;
        for tool in ["memory_recall", "memory_recall_deep"] {
            let call = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": tool, "arguments": {"palace": "topk-mcp", "query": QUOKKA, "top_k": 1}},
            });
            let out = tool_result(&crate::handle_message(&state, call).await);
            assert_eq!(
                ids(results(&out)),
                [quokka.as_str()],
                "{tool} bm25={bm25}: {out}"
            );
            assert!(
                ids(context(&out)).contains(&identity_id().as_str()),
                "{tool} bm25={bm25}: {out}"
            );
        }
    }
}

/// The query of [`bm25_decides_the_one_slot`]: a stop word, so it gives no
/// drawer a closet or id boost in the vector lane
/// (`engine::dream::helpers::STOP_WORDS`, `extract_keywords`), while the BM25
/// tokenizer (`trusty_common::bm25::tokenize`) keeps it.
const SPLIT_QUERY: &str = "shall";

/// The vector lane's winner: no BM25 token of [`SPLIT_QUERY`].
const VECTOR_WINNER: &str = "The ferry timetable lists harbour departures every morning";

/// The BM25 lane's only hit, a little below [`VECTOR_WINNER`] by vector.
const LEXICAL_WINNER: &str = "Visitors shall sign the register before entering the north wing";

/// A unit vector whose cosine with `query` is exactly `cos`; `seed` sets the
/// orthogonal part (the `recall_switch_off_14232` construction).
fn at_cosine(query: &[f32], seed: usize, cos: f32) -> Vec<f32> {
    let unit = |v: Vec<f32>| {
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.into_iter().map(|x| x / norm).collect::<Vec<f32>>()
    };
    let q = unit(query.to_vec());
    let raw: Vec<f32> = (0..q.len())
        .map(|j| ((seed * 31 + j * 7) % 13) as f32 - 6.0)
        .collect();
    let dot: f32 = raw.iter().zip(&q).map(|(a, b)| a * b).sum();
    let ortho = unit(raw.iter().zip(&q).map(|(r, qi)| r - dot * qi).collect());
    let sin = (1.0 - cos * cos).sqrt();
    q.iter()
        .zip(&ortho)
        .map(|(a, b)| cos * a + sin * b)
        .collect()
}

/// A palace with an identity row, [`VECTOR_WINNER`] (`V`) pinned at cosine
/// 0.80 to [`SPLIT_QUERY`] and [`LEXICAL_WINNER`] (`E`) pinned at 0.79.
/// Returns `(V, E)`.
///
/// Why the gap decides: both drawers have the same importance, age and no
/// access, and the query earns neither a closet nor an id boost, so the
/// vector lane scores them `cos * (0.95 + 0.05 * eff_importance)`
/// (`layers::rank_score`): `V` leads by at most 0.01. BM25 hits `E` alone, at
/// rank 0, and the fusion adds `1 / 61` (about 0.0164) to it
/// (`bm25::fuse_bm25_into_recall`), which is more than that lead.
async fn bm25_split_palace(state: &AppState, name: &str) -> (String, String) {
    use crate::engine::palace::PalaceId;
    use crate::engine::store::vector::VectorStore;
    dispatch_tool(state, "palace_create", json!({"name": name}))
        .await
        .expect("palace_create");
    let id = PalaceId::new(name);
    let data_dir = state
        .registry
        .peek(&id)
        .and_then(|h| h.data_dir.clone())
        .expect("palace data dir");
    crate::engine::store::palace_store::PalaceStore::save_identity(
        &id,
        "This palace holds the BM25 split test's facts",
        &data_dir,
    )
    .expect("identity");
    // The identity loads at open, so reopen, writable, before the writes.
    reopen_writable(state, name).await;
    let v = remember(state, name, VECTOR_WINNER).await;
    let e = remember(state, name, LEXICAL_WINNER).await;
    let handle = state
        .registry
        .open_palace(&state.data_root, &id)
        .expect("open palace");
    let embedder = crate::engine::retrieval::shared_embedder()
        .await
        .expect("mock embedder");
    let query = embedder
        .embed_batch(&[SPLIT_QUERY.to_string()])
        .await
        .expect("embed the query")
        .remove(0);
    for (seed, (drawer, cos)) in [(&v, 0.80), (&e, 0.79)].into_iter().enumerate() {
        let drawer: uuid::Uuid = drawer.parse().expect("uuid");
        let pinned = handle
            .vector_store
            .upsert(drawer, at_cosine(&query, seed, cos))
            .await;
        pinned.expect("pin the vector");
    }
    (v, e)
}

/// Why: Architect, 16:46Z (mm-T0r) — evidence that the BM25 lane decides a
/// `top_k = 1` answer. The vector lane alone ranks `V` first; with BM25 on,
/// the fused score puts `E` first. Asserted with each recall tool on the
/// native path (`dispatch_tool`) and the MCP path (`tools/call`), each case on
/// a fresh state, so no earlier recall's access boost moves a score.
/// Catches: the identity row (score 1.0) taking the one slot, and a fusion
/// that does not reach the match the caller is shown.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bm25_decides_the_one_slot() {
    for mcp in [false, true] {
        for tool in ["memory_recall", "memory_recall_deep"] {
            for bm25 in [false, true] {
                let (state, _tmp) = test_state();
                let state = if bm25 {
                    let lane =
                        crate::bm25_lane::Bm25Lane::with_limits(state.data_root.clone(), 3, None);
                    state.with_bm25_lane(lane)
                } else {
                    state
                };
                let (v, e) = bm25_split_palace(&state, "topk-split").await;
                let args = json!({"palace": "topk-split", "query": SPLIT_QUERY, "top_k": 1});
                let out = if mcp {
                    let call = json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": tool, "arguments": args},
                    });
                    tool_result(&crate::handle_message(&state, call).await)
                } else {
                    dispatch_tool(&state, tool, args).await.expect("recall")
                };
                let want = if bm25 { &e } else { &v };
                assert_eq!(
                    ids(results(&out)),
                    [want.as_str()],
                    "{tool} mcp={mcp} bm25={bm25}: V={v} E={e}: {out}"
                );
                assert!(
                    ids(context(&out)).contains(&identity_id().as_str()),
                    "{tool} mcp={mcp} bm25={bm25}: {out}"
                );
            }
        }
    }
}

/// Why: mm-T0r owner default (b) — `memory_recall_all` follows the same rule
/// as the single-palace tools: `top_k` counts query matches only, and each
/// palace's L0/L1 rows come back in a separate `context` array. Two crowded
/// palaces each carry an identity row (score 1.0) and an essential row, which
/// filled a `top_k = 1` cross-palace answer before.
/// Catches: an identity or essential row taking the one slot at any of the
/// cross-palace cuts (per palace, the batch merge, or the final rank), on the
/// MCP tool or on `MemoryService::recall_all_scoped`.
/// Test: itself.
#[tokio::test]
async fn recall_all_counts_matches_only_and_returns_the_context_apart() {
    let (state, _tmp) = test_state();
    let quokka = crowded_palace(&state, "topk-all-a").await;
    crowded_palace_without_quokka(&state, "topk-all-b").await;
    let check = |label: &str, out: &Value| {
        assert_eq!(ids(results(out)), [quokka.as_str()], "{label}: {out}");
        let context = context(out);
        assert!(
            context
                .iter()
                .all(|r| r["layer"].as_u64().is_some_and(|l| l < 2)),
            "{label}: only L0/L1 rows in context: {out}"
        );
        assert!(
            ids(context).contains(&identity_id().as_str()),
            "{label}: the identity row is still delivered: {out}"
        );
        assert!(
            context.iter().all(|r| r["palace_id"].is_string()),
            "{label}: every context row names its palace: {out}"
        );
    };
    for deep in [false, true] {
        let args = json!({"q": QUOKKA, "top_k": 1, "deep": deep, "scope": "all"});
        let out = dispatch_tool(&state, "memory_recall_all", args)
            .await
            .expect("memory_recall_all");
        check(&format!("memory_recall_all deep={deep}"), &out);
    }
    let out = crate::service::MemoryService::new(state.clone())
        .recall_all_scoped(
            QUOKKA,
            1,
            false,
            crate::service::recall_stream::RecallAllScope::All,
        )
        .await;
    check("MemoryService::recall_all_scoped", &out);
}

/// A second crowded palace: identity and an essential note, no quokka.
async fn crowded_palace_without_quokka(state: &AppState, name: &str) {
    let other = crowded_palace(state, name).await;
    dispatch_tool(
        state,
        "memory_forget",
        json!({"palace": name, "drawer_id": other}),
    )
    .await
    .expect("memory_forget");
}
