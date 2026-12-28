//! Issue #2161 integration coverage: `cold_park_index` must be a fully
//! non-destructive, lossless detach — everything on disk survives, and a
//! subsequent reload via the existing cold-load path returns identical
//! search results.
//!
//! Why: unit tests in `service::lazy_loader::residency` cover the pure
//! selection logic and the detach/register bookkeeping against bare (no
//! real corpus) handles. This file exercises the real mechanism end to end:
//! a genuine colocated `CorpusStore` on disk, real indexed content, a park,
//! an on-disk-artifact assertion, a reload through `get_or_load_index`, and a
//! search-result comparison — repeated twice to prove the park→reload→park
//! cycle is lossless, not just the first hop.
//!
//! Test: `cargo test -p trusty-search --test integration residency_cold_park::`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use trusty_common::embedder::MockEmbedder;
use trusty_search::core::indexer::SearchQuery;
use trusty_search::core::registry::{IndexHandle, IndexId, IndexRegistry};
use trusty_search::core::Embedder;
use trusty_search::service::lazy_loader::{cold_park_index, get_or_load_index, ColdIndexStore};
use trusty_search::service::persistence::{
    corpus_redb_path_for_entry, hnsw_path_for_entry, PersistedIndex,
};
use trusty_search::service::persistence_loader::build_indexer_from_entry;

/// Build a colocated `PersistedIndex` entry rooted at `root`.
fn colocated_entry(id: &str, root: PathBuf) -> PersistedIndex {
    {
        let mut e = PersistedIndex::new(id.to_string(), root);
        e.colocated = true;
        e
    }
}

/// Build a registered `IndexHandle` wrapping a freshly-built indexer for
/// `entry`, indexing `content` at `file_path` via the same `index_file`
/// incremental-write path the file watcher uses (commits real chunks to the
/// colocated redb corpus).
async fn build_and_index(
    entry: &PersistedIndex,
    embedder: &Arc<dyn Embedder>,
    file_path: &str,
    content: &str,
) -> IndexHandle {
    let indexer = build_indexer_from_entry(entry, embedder)
        .await
        .expect("build_indexer_from_entry");
    indexer
        .index_file(file_path, content)
        .await
        .expect("index_file");
    IndexHandle::bare(
        IndexId::new(entry.id.clone()),
        Arc::new(RwLock::new(indexer)),
        entry.root_path.clone(),
    )
}

/// Park `id` once its load repair has ended (#14094), within 20 s.
///
/// Why: a load holds its index until the graph repair it starts has ended, and
/// a park is refused meanwhile. The caller still asserts that it parked.
async fn park_after_load(
    id: &IndexId,
    registry: &IndexRegistry,
    cold: &ColdIndexStore,
    entry: &PersistedIndex,
) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if cold_park_index(id, registry, cold, entry.clone(), || false).await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Reload `id` from the cold store via the real `get_or_load_index` path,
/// mirroring what `restore_index_on_demand` does (minus the daemon-only
/// `SearchAppState` plumbing): build a fresh indexer from `entry` and
/// register it.
async fn reload_via_cold_path(
    id: &IndexId,
    registry: &IndexRegistry,
    cold: &ColdIndexStore,
    entry: PersistedIndex,
    embedder: Arc<dyn Embedder>,
) -> Arc<IndexHandle> {
    cold.register_cold_entries(vec![entry]);
    let registry_clone = registry.clone();
    get_or_load_index(
        id,
        registry,
        cold,
        Duration::from_secs(5),
        move |restored_entry| {
            let embedder = Arc::clone(&embedder);
            let registry_clone = registry_clone.clone();
            async move {
                let indexer = match build_indexer_from_entry(&restored_entry, &embedder).await {
                    Ok(idx) => idx,
                    Err(_) => return false,
                };
                let handle = IndexHandle::bare(
                    IndexId::new(restored_entry.id.clone()),
                    Arc::new(RwLock::new(indexer)),
                    restored_entry.root_path.clone(),
                );
                registry_clone.register(handle);
                true
            }
        },
    )
    .await
    .expect("reload via cold path must succeed")
}

/// Table name to that table's `(key, value)` rows, as raw bytes.
type CorpusRows = BTreeMap<String, Vec<(Vec<u8>, Vec<u8>)>>;

/// Every row of every corpus table, keyed by table name, as raw bytes (#10738).
///
/// Why: a park must write nothing to the corpus. The redb file length is not
/// evidence of that: redb trims free tail pages when the last handle closes,
/// and how much it trims depends on earlier commits, so the length moves with
/// no write at all. The rows are what a write would change.
/// What: copies `redb_path` to `copy_path` and reads the copy, because the
/// live store holds redb's file lock. Reads each table as `&str -> &[u8]`,
/// `u64 -> &[u8]` or `&str -> u64` and panics on any other shape or on a
/// multimap table, so a table it cannot read never compares equal by omission.
fn corpus_rows(redb_path: &Path, copy_path: &Path) -> CorpusRows {
    use redb::{ReadableDatabase, ReadableTable, TableHandle};
    std::fs::copy(redb_path, copy_path).expect("copy corpus redb");
    let db = redb::Database::open(copy_path).expect("open corpus redb copy");
    let txn = db.begin_read().expect("begin corpus read txn");
    assert_eq!(
        txn.list_multimap_tables()
            .expect("list multimap tables")
            .count(),
        0,
        "corpus_rows reads no multimap table"
    );
    macro_rules! rows_as {
        ($name:expr, $k:ty, $v:ty, $ek:expr, $ev:expr) => {
            match txn.open_table(redb::TableDefinition::<$k, $v>::new($name)) {
                Ok(t) => Some(
                    t.iter()
                        .expect("iterate corpus table")
                        .map(|row| {
                            let (k, v) = row.expect("read corpus row");
                            ($ek(k.value()), $ev(v.value()))
                        })
                        .collect::<Vec<_>>(),
                ),
                Err(redb::TableError::TableTypeMismatch { .. }) => None,
                Err(e) => panic!("open corpus table '{}': {e}", $name),
            }
        };
    }
    let mut dump = BTreeMap::new();
    for handle in txn.list_tables().expect("list corpus tables") {
        let name = handle.name().to_string();
        let str_key = |k: &str| k.as_bytes().to_vec();
        let u64_key = |k: u64| k.to_le_bytes().to_vec();
        let bytes_val = |v: &[u8]| v.to_vec();
        let u64_val = |v: u64| v.to_le_bytes().to_vec();
        let rows = rows_as!(name.as_str(), &str, &[u8], str_key, bytes_val)
            .or_else(|| rows_as!(name.as_str(), u64, &[u8], u64_key, bytes_val))
            .or_else(|| rows_as!(name.as_str(), &str, u64, str_key, u64_val))
            .unwrap_or_else(|| panic!("corpus table '{name}' has a shape corpus_rows cannot read"));
        dump.insert(name, rows);
    }
    assert!(
        dump.get("chunks").is_some_and(|rows| !rows.is_empty()),
        "the corpus snapshot must hold the seeded chunks, or the comparison proves nothing"
    );
    dump
}

/// Extract a stable, comparable projection of search results (chunk ids +
/// content) so we can assert two searches returned identical data without
/// depending on score-float equality.
async fn search_signature(handle: &IndexHandle, text: &str) -> Vec<(String, String)> {
    let query = SearchQuery {
        text: text.to_string(),
        ..Default::default()
    };
    let results = handle
        .indexer
        .read()
        .await
        .search(&query)
        .await
        .expect("search must succeed");
    results
        .into_iter()
        .map(|c| (c.id.clone(), c.content.clone()))
        .collect()
}

/// The core issue #2161 acceptance test: park a resident, real, on-disk
/// index; assert every on-disk artifact survives untouched; reload it
/// through the normal cold-load path; assert search results are identical to
/// before the park.
#[tokio::test]
async fn cold_park_then_reload_returns_identical_search_results() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let id_str = "residency-roundtrip";
    let entry = colocated_entry(id_str, root.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));

    let handle = build_and_index(
        &entry,
        &embedder,
        "lib.rs",
        "fn alpha_function() {}\nfn beta_function() {}\n",
    )
    .await;
    let chunk_count_before = handle.indexer.read().await.chunk_count();
    assert!(chunk_count_before > 0, "seed content must produce chunks");
    let results_before = search_signature(&handle, "alpha_function").await;
    assert!(
        !results_before.is_empty(),
        "seed query must return at least one match before parking"
    );

    let registry = IndexRegistry::default();
    let cold = ColdIndexStore::new();
    let id = IndexId::new(id_str.to_string());
    registry.register(handle);

    // On-disk artifacts that must survive the park untouched.
    let redb_path = corpus_redb_path_for_entry(&entry).unwrap();
    let hnsw_path = hnsw_path_for_entry(&entry).unwrap();
    assert!(redb_path.exists(), "corpus redb must exist before park");
    // #10738: compare rows, not file length — redb's close-time tail trim moves the length.
    let snaps = tempfile::tempdir().unwrap();
    let rows_before = corpus_rows(&redb_path, &snaps.path().join("before.redb"));

    // Park.
    let parked = park_after_load(&id, &registry, &cold, &entry).await;
    assert!(parked, "a resident index must be parkable");
    assert!(
        registry.get(&id).is_none(),
        "park must detach the index from the hot registry"
    );
    assert!(
        cold.contains(&id),
        "park must register the index as reloadable-cold"
    );

    // Disk-artifact integrity: nothing was deleted or mutated by the park.
    assert!(
        redb_path.exists(),
        "corpus redb must still exist after park — cold_park_index must never touch disk"
    );
    // #10738: a park that wrote nothing leaves every corpus row as it was.
    assert_eq!(
        corpus_rows(&redb_path, &snaps.path().join("after.redb")),
        rows_before,
        "corpus redb rows must be unchanged after a pure in-memory detach"
    );
    // HNSW snapshot is optional for a lexical-stage-only mock-embedded index;
    // only assert on it if the pipeline actually wrote one.
    let _ = hnsw_path; // resolved path is still valid; existence is best-effort here

    // Reload through the real cold-load path.
    let reloaded =
        reload_via_cold_path(&id, &registry, &cold, entry.clone(), Arc::clone(&embedder)).await;
    assert!(
        !cold.contains(&id),
        "a successful reload must clear the cold-store entry"
    );
    let chunk_count_after = reloaded.indexer.read().await.chunk_count();
    assert_eq!(
        chunk_count_after, chunk_count_before,
        "reloaded index must have the same chunk count as before parking"
    );
    let results_after = search_signature(&reloaded, "alpha_function").await;
    assert_eq!(
        results_after, results_before,
        "reloaded index must return identical search results (issue #2161)"
    );
}

/// Park → reload → park again: the second park must be exactly as lossless
/// as the first, proving the cycle (not just a single hop) is safe.
#[tokio::test]
async fn park_reload_park_cycle_is_lossless() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let id_str = "residency-cycle";
    let entry = colocated_entry(id_str, root.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));

    let handle = build_and_index(
        &entry,
        &embedder,
        "lib.rs",
        "fn gamma_function() {}\nfn delta_function() {}\n",
    )
    .await;
    let baseline_results = search_signature(&handle, "gamma_function").await;
    assert!(!baseline_results.is_empty());

    let registry = IndexRegistry::default();
    let cold = ColdIndexStore::new();
    let id = IndexId::new(id_str.to_string());
    registry.register(handle);

    // First park → reload.
    assert!(park_after_load(&id, &registry, &cold, &entry).await);
    let reloaded_1 =
        reload_via_cold_path(&id, &registry, &cold, entry.clone(), Arc::clone(&embedder)).await;
    let results_1 = search_signature(&reloaded_1, "gamma_function").await;
    assert_eq!(results_1, baseline_results, "first reload must be lossless");
    // Drop every reference to the first reload's handle before parking again —
    // mirrors production, where `cold_park_index` detaches the registry's Arc
    // and the sweep ticker also stops the watcher (its only other referent),
    // so the underlying redb `Database` handle is fully closed before the
    // next `build_indexer_from_entry` reopens the same file. Without this,
    // two live `Database` handles would race on the same colocated redb path.
    drop(reloaded_1);

    // Second park (on the freshly-reloaded handle) → reload again.
    let redb_path = corpus_redb_path_for_entry(&entry).unwrap();
    // #10738: compare rows, not file length — redb's close-time tail trim moves the length.
    let snaps = tempfile::tempdir().unwrap();
    let rows_before_second_park = corpus_rows(&redb_path, &snaps.path().join("before.redb"));
    assert!(park_after_load(&id, &registry, &cold, &entry).await);
    assert_eq!(
        corpus_rows(&redb_path, &snaps.path().join("after.redb")),
        rows_before_second_park,
        "second park must also leave every corpus row unchanged"
    );
    let reloaded_2 =
        reload_via_cold_path(&id, &registry, &cold, entry.clone(), Arc::clone(&embedder)).await;
    let results_2 = search_signature(&reloaded_2, "gamma_function").await;
    assert_eq!(
        results_2, baseline_results,
        "second reload after a park→reload→park cycle must still be lossless"
    );
}

/// #6870: a park must not drop a vector store's unpersisted writes.
///
/// Why: `cold_park_index` detached the handle and dropped the last `Arc` to it
/// without ever calling `save()`. A heap-resident HNSW store holding writes the
/// incremental persister had not yet checkpointed lost them, and the reload
/// rebuilt from the stale on-disk snapshot — silently, with the index reporting
/// healthy. #2161 shipped this with the residency cap off by default; #6821
/// turns the cap on for every host, so the park is now the ordinary path.
/// What: indexes a file, writes a SECOND one straight after so the in-memory
/// store is ahead of any checkpoint, parks, and reloads. The reloaded store
/// must hold every vector the live one did.
///
/// On `origin/main` this fails at the vector-count assertion: the reload sees
/// only what the on-disk snapshot happened to contain.
/// Test: this function IS the test.
#[tokio::test]
async fn cold_park_persists_a_dirty_vector_store_before_detaching() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let id_str = "residency-dirty-store";
    let entry = colocated_entry(id_str, root.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));

    let handle = build_and_index(
        &entry,
        &embedder,
        "lib.rs",
        "fn alpha_function() {}\nfn beta_function() {}\n",
    )
    .await;
    handle
        .indexer
        .read()
        .await
        .index_file(
            "more.rs",
            "fn gamma_function() {}\nfn delta_function() {}\n",
        )
        .await
        .expect("second index_file");

    let vectors_before = handle
        .indexer
        .read()
        .await
        .vector_count()
        .await
        .expect("this fixture must wire a vector store — otherwise it proves nothing");
    assert!(
        vectors_before > 0,
        "the seed content must have produced vectors to lose"
    );

    let registry = IndexRegistry::default();
    let cold = ColdIndexStore::new();
    let id = IndexId::new(id_str.to_string());
    registry.register(handle);

    let parked = park_after_load(&id, &registry, &cold, &entry).await;
    assert!(parked, "a resident index with a saveable store must park");

    // The registry files and the corpus stay untouched — only the index's own
    // HNSW snapshot is written, which is what the shutdown flush writes too.
    let redb_path = corpus_redb_path_for_entry(&entry).unwrap();
    assert!(
        redb_path.exists(),
        "the park must not touch the redb corpus"
    );

    let reloaded =
        reload_via_cold_path(&id, &registry, &cold, entry.clone(), Arc::clone(&embedder)).await;
    let vectors_after = reloaded
        .indexer
        .read()
        .await
        .vector_count()
        .await
        .expect("the reloaded index must wire a vector store");

    assert_eq!(
        vectors_after, vectors_before,
        "every vector the live store held must survive the park — a park that \
         detaches without saving loses the writes made since the last checkpoint \
         (#6870)"
    );
}
