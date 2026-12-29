//! #14094: an index stays resident until the repair its load started has ended.
//!
//! Why: the load heal (#9450, #14095) runs in the background, queues on a
//! daemon-wide gate and then saves the snapshot. An unload in that time
//! detached the index while the task still held its store and still owed the
//! write.
//! What: the first case holds that gate, so the repair stays queued for as long
//! as the test wants. The second pins the contract the hold relies on: the
//! repair task drops its probe on every exit.
//! Test: this file. Each test runs in a child process, because the gate is
//! process-global.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::index_resolve::resolve_or_load_index;
use super::state::SearchAppState;
use super::test_support::{allowlisted_index_root, park_when_unheld};
use crate::core::indexer::SearchQuery;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::store::{hold_heal_gate, ReindexProbe, UsearchStore, VectorStore};
use crate::core::Embedder;
use crate::service::lazy_loader::cold_park_index;
use crate::service::persistence::{hnsw_path_for_entry, PersistedIndex};
use crate::service::reindex::{hold_index, try_claim_reindex, unload_hold, HoldReason};
use crate::service::test_isolation::isolate_in_child;

const DIM: usize = 8;

/// Wait up to `limit` for `id` to have no hold; `true` once it has none.
async fn released_within(id: &IndexId, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while unload_hold(id).is_some() {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

/// The heal marker in the sidecar beside `hnsw`; `0` when it has none.
fn saved_heal_epoch(hnsw: &Path) -> u64 {
    let raw = std::fs::read(hnsw.with_extension("keys.json")).expect("sidecar");
    let map: serde_json::Value = serde_json::from_slice(&raw).expect("sidecar json");
    map["heal_epoch"].as_u64().unwrap_or(0)
}

/// Rewrite the sidecar beside `hnsw` as one whose graph was never repaired.
fn owe_a_repair(hnsw: &Path) {
    let sidecar = hnsw.with_extension("keys.json");
    let raw = std::fs::read(&sidecar).expect("sidecar");
    let mut map: serde_json::Value = serde_json::from_slice(&raw).expect("sidecar json");
    map.as_object_mut().expect("object").remove("heal_epoch");
    std::fs::write(&sidecar, map.to_string()).expect("rewrite sidecar");
}

/// An index is held from the moment its load starts the repair until the
/// repaired graph is saved, including the time the repair is queued.
///
/// What: reloads a parked index whose snapshot owes a repair, with the heal
/// gate taken. While the repair is queued a park is refused, and a search and
/// a reindex claim of the same index are not. Once the gate is free, the first
/// moment without a hold already has the repaired snapshot on disk, and the
/// index parks.
/// Fails before the fix: nothing holds the index, so it is unloaded while its
/// repair is queued.
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_index_stays_resident_until_its_load_repair_ends() {
    if !isolate_in_child(
        "service::server::load_repair_hold_14094_tests::\
         an_index_stays_resident_until_its_load_repair_ends",
    ) {
        return;
    }
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(DIM));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let (_dir, root) = allowlisted_index_root("ts-14094-repair-");
    let name = "load-repair-14094";
    let id = IndexId::new(name);
    let entry = PersistedIndex {
        colocated: true,
        ..PersistedIndex::new(name, &root)
    };
    let hnsw = hnsw_path_for_entry(&entry).expect("hnsw path");
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    let put = serde_json::from_value(serde_json::json!({
        "path": "src/a.rs", "content": "fn repaired_after_load() -> bool { true }",
    }))
    .expect("IndexFileRequest");
    super::files::index_file_report(&state, name, put)
        .await
        .expect("the write loads the index");
    assert!(
        park_when_unheld(&state, entry.clone()).await,
        "premise: the park saves the snapshot"
    );
    owe_a_repair(&hnsw);

    let gate = hold_heal_gate().await;
    let handle = match resolve_or_load_index(&state, &id).await {
        Ok(handle) => handle,
        Err((status, body)) => panic!("the reload failed: {status}: {}", body.0),
    };
    assert!(
        handle.indexer.read().await.vector_count().await > Some(0),
        "premise: there is a graph to repair"
    );
    // Longer than any other job of this load holds the index.
    let released = released_within(&id, Duration::from_secs(2)).await;
    let parked = cold_park_index(
        &id,
        &state.registry,
        &state.cold_store,
        entry.clone(),
        || false,
    )
    .await;
    assert_eq!(
        saved_heal_epoch(&hnsw),
        0,
        "premise: the repair is still queued"
    );
    assert!(
        !parked && !released,
        "the index was unloaded while its load repair was queued \
         (parked: {parked}, hold released: {released})"
    );
    assert!(state.registry.get(&id).is_some(), "still resident");

    let claim = try_claim_reindex(&id, "test", false);
    assert!(claim.is_ok(), "the hold must not block a reindex");
    drop(claim);
    // Asks the indexer: `search_report` would also start a watcher rescan.
    let query = SearchQuery {
        text: "repaired_after_load".to_string(),
        ..Default::default()
    };
    let found = tokio::time::timeout(Duration::from_secs(20), async {
        handle.indexer.read().await.search(&query).await
    })
    .await
    .expect("the hold must not block a search")
    .expect("search");
    assert!(!found.is_empty(), "the search finds the indexed file");
    drop(handle);

    drop(gate);
    assert!(
        released_within(&id, Duration::from_secs(20)).await,
        "the hold must end with the repair: {:?}",
        unload_hold(&id)
    );
    assert_eq!(
        saved_heal_epoch(&hnsw),
        1,
        "the hold must outlast the repair's own save"
    );
    assert!(
        park_when_unheld(&state, entry).await,
        "the index parks once its repair has ended"
    );
}

/// A store loaded from a snapshot under `dir` whose graph still owes a repair.
async fn store_owing_a_repair(dir: &Path) -> Arc<UsearchStore> {
    let path = dir.join("hnsw.usearch");
    let store = UsearchStore::new(DIM).expect("store");
    let items: Vec<(String, Vec<f32>)> = (0..50)
        .map(|n| {
            let mut v = vec![0.01; DIM];
            v[n % DIM] = 1.0 + n as f32;
            (format!("chunk-{n}"), v)
        })
        .collect();
    store.upsert_batch(&items).await.expect("seed");
    store.save(&path).await.expect("save");
    drop(store);
    let loaded = UsearchStore::load_from(&path)
        .await
        .expect("load")
        .expect("snapshot");
    assert_eq!(loaded.graph_heal_epoch(), 0, "premise: a repair is due");
    Arc::new(loaded)
}

/// Replace `dir` with a file, so nothing can be saved into it.
fn block_saves(dir: &Path) {
    std::fs::remove_dir_all(dir).expect("remove the snapshot folder");
    std::fs::write(dir, b"not a folder").expect("block the folder");
}

/// The repair task drops its probe, and so the hold in it, on every exit:
/// not due, skipped for a reindex, failed, and panicked.
///
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_load_repair_releases_its_hold_however_it_ends() {
    if !isolate_in_child(
        "service::server::load_repair_hold_14094_tests::\
         a_load_repair_releases_its_hold_however_it_ends",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = |name: &str| {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).expect("folder");
        dir
    };
    let unsaved = folder("premise");
    let failing = store_owing_a_repair(&unsaved).await;
    block_saves(&unsaved);
    assert!(
        failing.heal_on_load(&|| false).await.is_err(),
        "premise: a repair that cannot save fails"
    );

    let fresh = Arc::new(UsearchStore::new(DIM).expect("store"));
    let skipped = store_owing_a_repair(&folder("skipped")).await;
    let failed_dir = folder("failed");
    let failed = store_owing_a_repair(&failed_dir).await;
    block_saves(&failed_dir);
    let panicked = store_owing_a_repair(&folder("panicked")).await;
    let idle: fn() -> bool = || false;
    let reindexing: fn() -> bool = || true;
    let panics: fn() -> bool = || panic!("injected probe panic (#14094)");
    for (case, store, answer) in [
        ("not-due", fresh, idle),
        ("skipped", skipped, reindexing),
        ("failed", failed, idle),
        ("panicked", panicked, panics),
    ] {
        let id = IndexId::new(format!("repair-{case}-14094"));
        let hold = hold_index(&id, HoldReason::Restore);
        let probe: ReindexProbe = Arc::new(move || {
            let _held = &hold;
            answer()
        });
        assert!(unload_hold(&id).is_some(), "premise: {case} starts held");
        UsearchStore::spawn_heal_on_load(store, id.0.clone(), probe);
        assert!(
            released_within(&id, Duration::from_secs(20)).await,
            "a load repair that ended ({case}) kept its hold"
        );
    }
}
