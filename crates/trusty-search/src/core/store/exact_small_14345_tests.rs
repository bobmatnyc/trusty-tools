//! Issue #14345 — vector search on a small index finds every stored vector.
//!
//! Why: the HNSW walk can miss a vector its graph no longer reaches, and the
//! report showed indexed files absent even at `top_k` 300 on small indexes.
//! What: the regressions put a graph with a known unreachable key behind a real
//! `UsearchStore` and ask both vector searches for it. The graph is the #9450
//! churn model (`damaged_index`): a seeded single-threaded build, then removals
//! and replacements, which strand nodes deterministically. The stranded key is
//! found with the exact graph calls the pre-fix searches make: `search` at
//! `top_k` 10 (library beam, no floor below 50K keys) and a `filtered_search`
//! admitting that key alone, so on the pre-fix code both tests fail by assertion. The parity tests pin the score scale.
//! Test: this module. Run with `cargo test -p trusty-search --lib exact_small_14345`.

use std::sync::atomic::Ordering;

use super::exact_search::{is_exact, EXACT_SEARCH_MAX_KEYS};
use super::hnsw_tuning::LARGE_INDEX_KEYS;
use super::relink_9450_tests::{damaged_index, BLOBS};
use super::tests_9450::seeded_store;
use super::types::{VectorHit, VectorStore};
use super::usearch_store::UsearchStore;

/// Keys in the churned corpus; the #12235 test strands a key at this size and seed.
const CORPUS: usize = 8_000;
/// Seed of the churned corpus.
const SEED: u64 = 9450;
/// Path-scoped queries accept every chunk id shape.
const SHAPES: crate::core::chunk_id::ChunkIdShapes =
    crate::core::chunk_id::ChunkIdShapes::NewAndLegacy;

/// The chunk id of `key`: the stranded key lives under `target/`, every other
/// key under `corpus/`, so a repo filter can admit the stranded key alone.
fn chunk_id(key: u64, stranded: u64) -> String {
    let repo = if key == stranded { "target" } else { "corpus" };
    format!("{repo}/c{key}")
}

/// A store serving the churned #9450 graph, each key's vector, and one key the
/// graph's own top-10 search cannot reach with that key's vector.
async fn stranded_store() -> (UsearchStore, Vec<Vec<f32>>, u64) {
    let (index, vectors, live) = damaged_index(CORPUS, SEED);
    assert!(
        live.len() <= LARGE_INDEX_KEYS,
        "precondition: a small index"
    );
    let stranded = live
        .iter()
        .copied()
        .find(|&key| {
            let v = &vectors[key as usize];
            let hits = index.search(v, 10).expect("search");
            // #14345 critic round: no graph walk reaches it, so the filtered
            // walk that admits it alone (the pre-fix `search_filtered`) misses it too.
            let alone = index
                .filtered_search(v, 10, |k: u64| k == key)
                .expect("filtered search");
            !hits.keys.contains(&key) && !alone.keys.contains(&key)
        })
        .expect("precondition: the churn strands a key no graph walk can reach");
    let store = UsearchStore::new(BLOBS.dim).expect("store init");
    {
        let mut id_to_key = store.id_to_key.write().await;
        let mut key_to_id = store.key_to_id.write().await;
        for &key in &live {
            id_to_key.insert(chunk_id(key, stranded), key);
            key_to_id.insert(key, chunk_id(key, stranded));
        }
    }
    store.next_key.store(CORPUS as u64, Ordering::Relaxed);
    *store.index.write().await = index;
    (store, vectors, stranded)
}

fn ids(hits: &[VectorHit]) -> Vec<&str> {
    hits.iter().map(|h| h.chunk_id.as_str()).collect()
}

/// #14345: an unfiltered search returns a stored vector the graph cannot reach.
/// Red before the fix: `search` walked the graph, whose top-10 for the
/// stranded key's own vector lacks it (the precondition), so the assertion fails.
#[tokio::test]
async fn a_small_index_returns_a_key_its_graph_cannot_reach() {
    let (store, vectors, stranded) = stranded_store().await;
    let want = chunk_id(stranded, stranded);
    let hits = store
        .search(&vectors[stranded as usize], 10)
        .await
        .expect("search");
    assert!(
        hits.iter().any(|h| h.chunk_id == want),
        "#14345: {want} is stored but missing from its own top-10: {:?}",
        ids(&hits)
    );
    assert_eq!(hits.len(), 10, "a full top-10 from a store of thousands");
}

/// #14345: a path-scoped search returns a stored vector the graph cannot reach.
/// Red before the fix: the filtered graph walk never reaches the one admitted
/// key, so it returns no hit and the assertion fails.
#[tokio::test]
async fn a_filtered_small_index_returns_a_key_its_graph_cannot_reach() {
    let (store, vectors, stranded) = stranded_store().await;
    let want = chunk_id(stranded, stranded);
    let repos = vec!["target".to_string()];
    let hits = store
        .search_filtered(&vectors[stranded as usize], 10, None, &repos, SHAPES)
        .await
        .expect("filtered search");
    assert_eq!(
        ids(&hits),
        vec![want.as_str()],
        "#14345: the only key under target/ must be returned"
    );
}

/// #14345: exact scores are the graph's scores for the same pair, ranked best
/// first, so hybrid fusion sees one scale on both sides of the limit.
#[tokio::test]
async fn exact_scores_match_the_graph_scores() {
    let (store, items) = seeded_store(2_000, 14345).await;
    let mut shared = 0usize;
    for (_, query) in items.iter().step_by(100) {
        let graph = store
            .index
            .read()
            .await
            .search(query, 10)
            .expect("graph search");
        let key_to_id = store.key_to_id.read().await;
        let graph_scores: Vec<(String, f32)> = graph
            .keys
            .iter()
            .zip(&graph.distances)
            .map(|(k, d)| (key_to_id[k].clone(), 1.0 - d))
            .collect();
        drop(key_to_id);
        let hits = store.search(query, 10).await.expect("search");
        assert!(
            hits.windows(2).all(|w| w[0].score >= w[1].score),
            "best first: {hits:?}"
        );
        for hit in &hits {
            if let Some((_, s)) = graph_scores.iter().find(|(id, _)| *id == hit.chunk_id) {
                assert_eq!(hit.score.to_bits(), s.to_bits(), "{}", hit.chunk_id);
                shared += 1;
            }
        }
    }
    assert!(
        shared >= 100,
        "the two searches must overlap: {shared} of 200"
    );
}

/// #14345: the filtered exact scorer agrees with the unfiltered exact scan on
/// hits and scores when the filter admits every key.
#[tokio::test]
async fn filtered_exact_scores_track_the_unfiltered_scores() {
    let (store, items) = seeded_store(2_000, 14346).await;
    let mut shared = 0usize;
    for (_, query) in items.iter().step_by(100) {
        let plain = store.search(query, 10).await.expect("search");
        let scoped = store
            .search_filtered(query, 10, None, &[], SHAPES)
            .await
            .expect("filtered search");
        assert_eq!(scoped.len(), 10);
        assert!(
            scoped.windows(2).all(|w| w[0].score >= w[1].score),
            "best first: {scoped:?}"
        );
        for hit in &scoped {
            if let Some(p) = plain.iter().find(|p| p.chunk_id == hit.chunk_id) {
                assert!(
                    (hit.score - p.score).abs() <= 1e-3,
                    "{}: filtered {} vs plain {}",
                    hit.chunk_id,
                    hit.score,
                    p.score
                );
                shared += 1;
            }
        }
    }
    assert!(shared >= 190, "the same top-10s: {shared} of 200 shared");
}

/// #14345: the limit is the small-index boundary of the tuning table; one key
/// above it the graph search runs as before.
#[test]
fn exact_search_stops_above_the_limit() {
    assert_eq!(EXACT_SEARCH_MAX_KEYS, LARGE_INDEX_KEYS);
    assert!(is_exact(0));
    assert!(is_exact(EXACT_SEARCH_MAX_KEYS));
    assert!(!is_exact(EXACT_SEARCH_MAX_KEYS + 1));
}
