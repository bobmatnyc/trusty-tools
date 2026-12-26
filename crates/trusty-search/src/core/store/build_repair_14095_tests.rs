//! #14095: after a full build every stored vector is found by its own query.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::clustered_vectors::{clustered_points, Blobs};
use super::hnsw_tuning::{connectivity_for, LARGE_INDEX_KEYS};
use super::types::{CompactMode, VectorStore};
use super::usearch_compact::GRAPH_HEAL_EPOCH;
use super::usearch_relink::VectorLost;
use super::usearch_requant::RebuildFault;
use super::usearch_store::UsearchStore;

/// Fill an empty store the way ingest does, in batches.
async fn build(points: &[Vec<f32>]) -> UsearchStore {
    let store = UsearchStore::new(points[0].len()).expect("store");
    add(&store, points, 0).await;
    store
}

async fn add(store: &UsearchStore, points: &[Vec<f32>], from: usize) {
    for (b, batch) in points[from..].chunks(1000).enumerate() {
        let items: Vec<_> = batch
            .iter()
            .enumerate()
            .map(|(j, v)| (format!("c{}", from + b * 1000 + j), v.clone()))
            .collect();
        store.upsert_batch(&items).await.expect("upsert");
    }
}

/// Every still-stored `c<i>` that its own vector does not return at k=10.
async fn misses(store: &UsearchStore, points: &[Vec<f32>]) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, v) in points.iter().enumerate() {
        let id = format!("c{i}");
        if !store.contains(&id).await {
            continue;
        }
        let hits = store.search(v, 10).await.expect("search");
        if !hits.iter().any(|h| h.chunk_id == id) {
            out.push(i);
        }
    }
    out
}

/// The blobs of the #14095 measurements.
fn blobs(dim: usize) -> Blobs {
    Blobs {
        dim,
        clusters: 30,
        sigma: 0.6,
    }
}

/// 12K keys at dim 384: 5 to 22 keys miss their own query as built.
fn corpus() -> Vec<Vec<f32>> {
    clustered_points(12_000, blobs(384), 5)
}

async fn end_build(store: &UsearchStore) -> Option<super::types::CompactReport> {
    store
        .compact_graph(CompactMode::BuildEnd)
        .await
        .expect("build end")
}

/// A fault that fails calls `from..until` of the add hook.
fn fail_calls(from: usize, until: usize) -> RebuildFault {
    let calls = AtomicUsize::new(0);
    Arc::new(move |_| {
        let n = calls.fetch_add(1, Ordering::SeqCst);
        anyhow::ensure!(!(from..until).contains(&n), "injected add failure {n}");
        Ok(())
    })
}

/// Reopen the snapshot at `path`.
async fn reload(path: &std::path::Path) -> UsearchStore {
    UsearchStore::load_from(path)
        .await
        .expect("load")
        .expect("snapshot")
}

/// #14095: the regression. Without the end-of-build repair keys are missing.
#[tokio::test]
async fn every_key_finds_itself_after_a_full_build() {
    let points = corpus();
    let store = build(&points).await;
    let as_built = misses(&store, &points).await;
    assert!(!as_built.is_empty(), "the corpus must strand keys");
    let report = end_build(&store).await;
    eprintln!("#14095: {} misses as built, {report:?}", as_built.len());
    assert_eq!(misses(&store, &points).await, Vec::<usize>::new());
    let report = report.expect("a repair was due");
    assert_eq!((report.stranded, report.vectors_after), (0, points.len()));
    assert_eq!(store.graph_heal_epoch(), GRAPH_HEAL_EPOCH);

    // Incremental adds after the build leave it finished: nothing is due.
    let more = clustered_points(12_100, blobs(384), 5);
    add(&store, &more, points.len()).await;
    assert_eq!(store.graph_heal_epoch(), GRAPH_HEAL_EPOCH);
    assert!(end_build(&store).await.is_none(), "the build is closed");
}

/// #14095: every kind of miss [`super::usearch_relink::repair_steps`] names.
#[tokio::test]
#[ignore = "40 builds of 12-50K keys; run in release by hand"]
async fn small_builds_converge_on_every_seed() {
    let mut left = 0;
    for (dim, n) in [(384, 12_000), (384, 20_000), (32, 40_000), (32, 50_000)] {
        for seed in 1..=10 {
            let store = build(&clustered_points(n, blobs(dim), seed)).await;
            let report = end_build(&store).await.expect("due");
            eprintln!("#14095 dim {dim} n {n} seed {seed}: {report:?}");
            left += report.stranded;
        }
    }
    assert!(left <= 4, "{left} keys left over 40 builds");
}

/// #14095 fail-open check: an error in the middle of the repair loses no
/// vector, is returned, and leaves the repair due.
#[tokio::test]
async fn a_failed_reinsert_keeps_the_vector_and_the_repair_due() {
    let points = corpus();
    let store = build(&points).await;
    let err = store
        .compact_graph_with_fault(CompactMode::BuildEnd, fail_calls(2, 3))
        .await
        .expect_err("the failure must be reported");
    assert!(format!("{err:#}").contains("vector put back"), "{err:#}");
    assert_eq!(store.len().await.expect("len"), points.len());
    assert_eq!(store.index.read().await.size(), points.len());
    assert_eq!(store.graph_heal_epoch(), 0, "never recorded as healed");

    assert!(end_build(&store).await.is_some(), "the repair is still due");
    assert_eq!(misses(&store, &points).await, Vec::<usize>::new());
}

/// #14095 fail-open check: a vector that can be neither re-inserted nor put
/// back is reported, and its id is no longer claimed, so it is embedded again.
#[tokio::test]
async fn a_vector_that_cannot_be_put_back_is_unmapped_and_reported() {
    let points = corpus();
    let store = build(&points).await;
    let err = store
        .compact_graph_with_fault(CompactMode::BuildEnd, fail_calls(2, usize::MAX))
        .await
        .expect_err("the failure must be reported");
    let key = err.downcast_ref::<VectorLost>().expect("VectorLost").key;
    assert!(!store.key_to_id.read().await.contains_key(&key));
    assert_eq!(store.id_to_key.read().await.len(), points.len() - 1);
    assert_eq!(store.index.read().await.size(), points.len() - 1);
    assert_eq!(store.graph_heal_epoch(), 0, "never recorded as healed");
}

/// #14095: a daemon killed between the build and the repair still owes it,
/// and the repaired graph reaches disk.
#[tokio::test]
async fn a_restart_before_the_repair_still_repairs_and_saves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let points = corpus();
    let store = build(&points).await;
    store.save(&path).await.expect("checkpoint");
    drop(store);

    // The fields a release without `build_open` reads: it sees an unhealed
    // graph and rebuilds it.
    #[derive(serde::Deserialize)]
    struct Released {
        id_to_key: std::collections::HashMap<String, u64>,
        heal_epoch: u32,
        churn: u64,
    }
    let json = std::fs::read(path.with_extension("keys.json")).expect("sidecar");
    let old: Released = serde_json::from_slice(&json).expect("a released reader parses it");
    assert_eq!(
        (old.id_to_key.len(), old.heal_epoch, old.churn),
        (points.len(), 0, 0)
    );

    let store = reload(&path).await;
    assert!(
        !misses(&store, &points).await.is_empty(),
        "not repaired yet"
    );
    let report = store.heal_on_load(&|| false).await.expect("heal");
    assert_eq!(report.expect("the repair is due").stranded, 0);
    drop(store);

    let store = reload(&path).await;
    assert_eq!(misses(&store, &points).await, Vec::<usize>::new());
    assert!(store.heal_on_load(&|| false).await.expect("heal").is_none());
}

/// #14095: ids removed from a mapped snapshot stay removed, and more than ten
/// identical vectors are ties, not misses that keep the repair open.
#[tokio::test]
async fn tombstones_and_duplicates_do_not_disturb_the_repair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let mut points = corpus();
    for i in 1..20 {
        points[i] = points[0].clone();
    }
    let store = build(&points).await;
    store.save(&path).await.expect("checkpoint");
    drop(store);

    let store = reload(&path).await;
    let gone: Vec<String> = (100..125).map(|i| format!("c{i}")).collect();
    store.remove_many(&gone).await.expect("remove");
    assert!(store.in_view_mode(), "the removals are tombstones");
    let report = end_build(&store).await.expect("due");
    assert_eq!(report.stranded, 0);
    assert_eq!(store.graph_heal_epoch(), GRAPH_HEAL_EPOCH);
    assert_eq!(store.len().await.expect("len"), points.len() - gone.len());
    let missed = misses(&store, &points).await;
    assert!(missed.iter().all(|i| *i < 20), "only ties: {missed:?}");
    let hits = store.search(&points[110], 10).await.expect("search");
    assert!(hits.iter().all(|h| !gone.contains(&h.chunk_id)));
}

/// #14095: searches and writes are answered while the repair runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn searches_and_writes_run_during_the_repair() {
    let points = corpus();
    let store = Arc::new(build(&points).await);
    let repair = {
        let store = store.clone();
        tokio::spawn(async move { end_build(&store).await })
    };
    let mut served = 0;
    while !repair.is_finished() {
        let hits = store
            .search(&points[served % 100], 10)
            .await
            .expect("search");
        assert_eq!(hits.len(), 10);
        let extra = (format!("x{served}"), points[served % 100].clone());
        store.upsert_batch(&[extra]).await.expect("upsert");
        served += 1;
    }
    repair.await.expect("join").expect("due");
    assert!(served > 1, "the repair must not hold the store throughout");
    assert_eq!(store.len().await.expect("len"), points.len() + served);
}

/// #14095: a build past the size step gets the connectivity of its size.
#[tokio::test]
async fn a_large_build_is_widened_and_every_key_finds_itself() {
    let points = clustered_points(LARGE_INDEX_KEYS + 2000, blobs(8), 14095);
    let store = build(&points).await;
    let connectivity = store.index.read().await.connectivity();
    assert_eq!(connectivity, connectivity_for(points.len()));
    let report = end_build(&store).await.expect("due");
    assert_eq!((report.stranded, report.churn_cleared), (0, 0));
    assert_eq!(store.len().await.expect("len"), points.len());
    assert_eq!(misses(&store, &points).await, Vec::<usize>::new());
}

#[test]
fn connectivity_follows_the_tuning_table() {
    assert_eq!(connectivity_for(LARGE_INDEX_KEYS), 16);
    assert_eq!(connectivity_for(LARGE_INDEX_KEYS + 1), 32);
    assert_eq!(
        UsearchStore::new(4)
            .expect("store")
            .index
            .try_read()
            .expect("free")
            .connectivity(),
        16
    );
}

/// #14095 at the size and width of the report.
#[tokio::test]
#[ignore = "builds 150K dim-384 vectors (~90 s release); an extra to the 12K test"]
async fn every_key_finds_itself_at_150k_dim_384() {
    let points = clustered_points(150_000, blobs(384), 9414);
    let started = std::time::Instant::now();
    let store = build(&points).await;
    let built = started.elapsed();
    let as_built = misses(&store, &points).await.len();
    let report = end_build(&store).await.expect("due");
    eprintln!("#14095 150K: build {built:?}, {as_built} misses as built, {report:?}");
    assert_eq!(misses(&store, &points).await, Vec::<usize>::new());
}
