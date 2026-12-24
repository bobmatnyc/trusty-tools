//! #13216 — a residency park must close the index's redb corpus, or refuse.
//!
//! Why: after a staged-swap force reindex, a park dropped only the registry's
//! handle. Another holder kept the redb `Database` open, so every reopen
//! failed `DatabaseAlreadyOpen` and each query answered `503 index_loading`
//! until a restart.
//! What: a real colocated corpus in a tempdir, a real staged-swap force
//! reindex, the real park and the real lazy reload through `search_report`.
//! A held handle clone stands in for the unnamed holder (the
//! `work_tree_8499_tests` pattern); a held store clone forces the rollback.
//! Test: this file.

use std::sync::Arc;

use super::index_resolve::resolve_or_load_index;
use super::state::SearchAppState;
use crate::core::corpus::CorpusStore;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::cold_park_index;
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};

const PROBE: &str = "park_probe_13216";

async fn mock_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// Load a colocated index over a one-file root, then force-reindex it.
///
/// The force run with a durable corpus stages a fresh corpus and swaps it in
/// (`begin_staged_corpus_swap` → `commit_staged_corpus_swap`).
async fn staged_swap_index(
    state: &Arc<SearchAppState>,
    name: &str,
) -> (tempfile::TempDir, PersistedIndex, Arc<IndexHandle>) {
    let (dir, root) = super::test_support::allowlisted_index_root("ts-13216-");
    std::fs::write(root.join("lib.rs"), format!("pub fn {PROBE}() {{}}\n")).expect("write");
    let mut entry = PersistedIndex::new(name.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    let id = IndexId::new(name.to_string());
    let handle = match resolve_or_load_index(state, &id).await {
        Ok(h) => h,
        Err((s, b)) => panic!("first load: {s}: {}", b.0),
    };
    assert!(
        handle.indexer.read().await.has_corpus_store(),
        "the staged swap needs a durable corpus"
    );
    let progress = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(Arc::clone(&handle), Arc::clone(&progress), true)
        .await
        .expect("reindex task");
    assert_eq!(progress.status.load(), ReindexStatus::Complete);
    // #14094: the reindex queued an embed pass, and a park is refused while it
    // is live. These cases are about the corpus close, so let it end first.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while crate::service::reindex::deferred_embed_queue_depth() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the reindex's embed pass never ended"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (dir, entry, handle)
}

/// The number of hits a real search returns, or a panic naming the refusal.
async fn hits(state: &Arc<SearchAppState>, name: &str) -> usize {
    let query = serde_json::from_value(serde_json::json!({ "text": PROBE })).expect("query");
    match super::search::search_report(state, name, query).await {
        Ok(body) => body["results"].as_array().map_or(0, Vec::len),
        Err((s, b)) => panic!("search refused with {s}: {}", b),
    }
}

async fn park(state: &Arc<SearchAppState>, entry: PersistedIndex) -> bool {
    let id = IndexId::new(entry.id.clone());
    cold_park_index(&id, &state.registry, &state.cold_store, entry, || false).await
}

/// After a staged-swap force reindex, a park closes the corpus even while
/// another handle clone lives, and the reload serves with no restart.
///
/// Why (#13216): pre-fix the held clone kept `index.redb` open, so the direct
/// open below failed `DatabaseAlreadyOpen`; reverting the take-and-wait in
/// `close_corpus_for_park` turns this red.
/// What: staged-swap force reindex, hold a handle clone, park; assert the
/// park succeeded, the file opens exclusively, and a search reloads the index
/// and returns the probe.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn staged_swap_park_with_a_held_handle_reloads_and_serves() {
    let state = mock_state().await;
    let name = "park-closes-13216";
    let (_dir, entry, handle) = staged_swap_index(&state, name).await;
    assert!(hits(&state, name).await > 0, "the rebuilt index serves");
    let redb = handle
        .indexer
        .read()
        .await
        .corpus_store()
        .expect("corpus")
        .path()
        .to_path_buf();

    // Stands in for the unnamed holder: a tail task or job holding the handle.
    let held = Arc::clone(&handle);
    drop(handle);
    assert!(park(&state, entry).await, "the park must succeed");
    assert!(state.registry.get(&IndexId::new(name)).is_none());

    match CorpusStore::open(&redb) {
        Ok(store) => drop(store),
        Err(e) => panic!("#13216: the park left {} open: {e:#}", redb.display()),
    }
    assert!(
        hits(&state, name).await > 0,
        "#13216: the reload serves with no restart"
    );
    drop(held);
}

/// A store clone that outlives the wait rolls the park back; the index stays
/// resident and queryable, and parks once the clone is gone.
///
/// Why (#13216, Fail-Open Check): a park that reports success with the file
/// still open is the defect, so the rollback must report `false`.
/// What: hold an `Arc<CorpusStore>` clone across the park; assert `false`, the
/// same handle still registered with the same store installed, no cold entry,
/// and a search that answers. Then drop the clone and assert a second park
/// succeeds and the reload serves.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn park_rolls_back_while_a_store_clone_is_held() {
    let state = mock_state().await;
    let name = "park-rollback-13216";
    let id = IndexId::new(name);
    let (_dir, entry, handle) = staged_swap_index(&state, name).await;
    let store = handle.indexer.read().await.corpus_store().expect("corpus");

    assert!(
        !park(&state, entry.clone()).await,
        "#13216: a park whose corpus is still held must not report success"
    );
    let resident = state.registry.get(&id).expect("the handle stays resident");
    assert!(
        Arc::ptr_eq(&resident, &handle),
        "the same handle is restored"
    );
    let installed = resident.indexer.read().await.corpus_store();
    assert!(
        installed.is_some_and(|s| Arc::ptr_eq(&s, &store)),
        "the same store is back in the indexer"
    );
    assert!(
        !state.cold_store.contains(&id),
        "no cold entry is left behind"
    );
    assert!(hits(&state, name).await > 0, "the index stays queryable");

    drop(store);
    drop(resident);
    drop(handle);
    assert!(park(&state, entry).await, "the park succeeds once released");
    assert!(hits(&state, name).await > 0, "the reload serves");
}
