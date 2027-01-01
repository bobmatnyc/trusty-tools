//! With exact lookup off, recall is what it was before #14232.
//!
//! Why: the switch is off by default, so hits, order and scores must not move
//! for anybody who did not ask for the lookup.
//! What: fixed expected values, over API that exists before the change, so this
//! one file passes on the commit before #14232 and on every later one. It never
//! names the switch: `TRUSTY_MEMORY_EXACT_LOOKUP` must be unset, as in CI.
//!
//! The expected values, by hand. The score of a vector hit is
//!
//! ```text
//! similarity * (0.95 + 0.05 * importance_now) + boosts      (when <= 0.9)
//! ```
//!
//! - `similarity` is the cosine this file pins for each drawer.
//! - `importance_now` halves every 90 days, and never goes below 0.05. Every
//!   drawer is dated 2000-01-01, so it is 0.05 on every day the test can run:
//!   the factor is `0.95 + 0.05 * 0.05 = 0.9525`.
//! - `boosts` are 0: no returned drawer shares a word with the question.
//!
//! | cosine | score                    |
//! |--------|--------------------------|
//! | 0.8    | `0.8 * 0.9525 = 0.762`   |
//! | 0.7    | `0.7 * 0.9525 = 0.66675` |
//! | 0.6    | `0.6 * 0.9525 = 0.5715`  |
//!
//! The one drawer that holds `#5290` has cosine 0.1. With the boost of 0.15 for
//! a shared word it scores at most `0.1 * 0.9525 + 0.15 = 0.24525`, so the plain
//! recall of three leaves it out. Exact lookup would return it.
//! Test: this is the test module.

mod recall_support;

use chrono::{TimeZone, Utc};
use recall_support::{remember, state_with};
use serde_json::{Value, json};
use tempfile::TempDir;
use trusty_memory::AppState;
use trusty_memory::engine::palace::{DrawerType, PalaceId};
use trusty_memory::engine::retrieval::{
    recall_deep_with_default_embedder, recall_with_default_embedder, shared_embedder,
};
use trusty_memory::engine::store::vector::VectorStore;
use trusty_memory::tools::dispatch_tool;

const PALACE: &str = "plain-recall";
const QUERY: &str = "garden #5290";
const TOP_K: usize = 3;

/// Text and cosine of each drawer, in the order of writing.
const DRAWERS: [(&str, f32); 6] = [
    ("The third shelf of the workshop stores winter tyres", 0.6),
    ("Our garden team closes issue #5290 before the frost", 0.1),
    ("The first ferry leaves the harbour at seven sharp", 0.8),
    ("Blue paint for the kitchen door dries within hours", 0.3),
    ("The second violin plays from memory every Tuesday", 0.7),
    ("Fresh bread needs a very hot oven and some steam", 0.4),
];

/// The hits in order: index in [`DRAWERS`] and score, from the table above.
const EXPECTED: [(usize, f64); TOP_K] = [(2, 0.762), (4, 0.66675), (0, 0.5715)];

/// Far above the rounding of an `f32` cosine, far below any gap of the table.
const TOLERANCE: f64 = 1e-4;

/// A unit-length copy of `v`.
fn unit(v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.into_iter().map(|x| x / norm).collect()
}

/// A unit vector whose cosine with `query` is `cos`; `seed` sets the rest.
fn at_cosine(query: &[f32], seed: usize, cos: f32) -> Vec<f32> {
    let q = unit(query.to_vec());
    let raw: Vec<f32> = (0..q.len())
        .map(|j| ((seed * 31 + j * 7) % 13) as f32 - 6.0)
        .collect();
    let dot: f32 = raw.iter().zip(&q).map(|(a, b)| a * b).sum();
    let ortho = unit(raw.iter().zip(&q).map(|(r, qi)| r - dot * qi).collect());
    let sin = (1.0 - cos * cos).sqrt();
    let mixed = q.iter().zip(&ortho).map(|(a, b)| cos * a + sin * b);
    mixed.collect()
}

/// A palace with [`DRAWERS`], each with its vector, date, type and importance
/// fixed; also the drawer ids in the same order.
async fn seeded(tmp: &TempDir) -> (AppState, Vec<String>) {
    let state = state_with(tmp, &[PALACE], &[]).await;
    let mut ids = Vec::new();
    for (text, _) in DRAWERS {
        ids.push(remember(&state, PALACE, text, &[], None).await);
    }
    let handle = state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(PALACE))
        .expect("open palace");
    let embedder = shared_embedder().await.expect("mock embedder");
    let query = embedder
        .embed_batch(&[QUERY.to_string()])
        .await
        .expect("embed the question")
        .remove(0);
    for (seed, (id, (_, cos))) in ids.iter().zip(DRAWERS).enumerate() {
        let vector = at_cosine(&query, seed, cos);
        let pinned = handle.vector_store.upsert(*id, vector).await;
        pinned.expect("pin the vector");
    }
    let date = Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0).single();
    for drawer in handle.drawers.write().iter_mut() {
        drawer.created_at = date.expect("a date");
        drawer.drawer_type = DrawerType::UserFact;
        drawer.importance = 0.5;
    }
    (state, ids.iter().map(ToString::to_string).collect())
}

/// `got`, as id, score and layer, is exactly [`EXPECTED`] from `layer`.
fn assert_expected(what: &str, got: &[(String, f64, u64)], ids: &[String], layer: u64) {
    let order: Vec<&str> = got.iter().map(|(id, ..)| id.as_str()).collect();
    let want: Vec<&str> = EXPECTED.iter().map(|(i, _)| ids[*i].as_str()).collect();
    assert_eq!(order, want, "{what}: {got:?}");
    for ((_, score, from), (_, want)) in got.iter().zip(EXPECTED) {
        assert!((score - want).abs() < TOLERANCE, "{what}: {got:?}");
        assert_eq!(*from, layer, "{what}: {got:?}");
    }
}

/// The engine's plain and deep recall: same hits, order, scores and layer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_recall_is_unchanged_with_the_switch_off() {
    for deep in [false, true] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (state, ids) = seeded(&tmp).await;
        let handle = state
            .registry
            .open_palace(&state.data_root, &PalaceId::new(PALACE))
            .expect("open palace");
        let hits = if deep {
            recall_deep_with_default_embedder(&handle, QUERY, TOP_K).await
        } else {
            recall_with_default_embedder(&handle, QUERY, TOP_K).await
        }
        .expect("recall");
        // #14699: the engine list also carries the L0/L1 rows, which take no
        // `top_k` slot; the hits compared are the query matches.
        let got: Vec<_> = hits
            .iter()
            .filter(|h| h.layer >= 2)
            .map(|h| (h.drawer.id.to_string(), f64::from(h.score), h.layer.into()))
            .collect();
        assert_expected("engine", &got, &ids, if deep { 3 } else { 2 });
    }
}

/// The answers of the three recall tools: same hits, order, scores and layer,
/// and no field of the exact lookup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tool_answers_are_unchanged_with_the_switch_off() {
    for (tool, layer) in [
        ("memory_recall", 2),
        ("memory_recall_deep", 3),
        ("memory_recall_all", 2),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (state, ids) = seeded(&tmp).await;
        let args = match tool {
            "memory_recall_all" => json!({ "q": QUERY, "top_k": TOP_K }),
            _ => json!({ "palace": PALACE, "query": QUERY, "top_k": TOP_K }),
        };
        let out = dispatch_tool(&state, tool, args).await.expect(tool);
        let rows = out["results"].as_array().expect("results");
        let got: Vec<_> = rows.iter().map(row).collect();
        assert_expected(tool, &got, &ids, layer);
        assert!(out.get("text_search").is_none(), "{tool}: {out:#}");
        let marked = |r: &Value| r.get("exact_match").is_some();
        assert!(!rows.iter().any(marked), "{tool}: {out:#}");
    }
}

/// Id, score and layer of one row of a tool answer.
fn row(row: &Value) -> (String, f64, u64) {
    let id = row["drawer_id"].as_str().expect("drawer_id").to_string();
    let score = row["score"].as_f64().expect("score");
    (id, score, row["layer"].as_u64().expect("layer"))
}
