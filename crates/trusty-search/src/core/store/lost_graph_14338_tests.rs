//! Queries after a failed `view` or `load` emptied the graph (#14095, #14338).
//!
//! What: the snapshot is moved away or replaced, so the open fails for real.
//! Only names that exist before the fix are used, so this file also compiles
//! against the commit it must fail on.
//! Not covered: an adoption whose `view` fails after its own probe load of the
//! same file succeeded; nothing can be changed between the two opens.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::super::chunk_id::ChunkIdShapes;
use super::types::VectorStore;
use super::usearch_store::UsearchStore;

const DIM: usize = 8;
const N: usize = 50;

/// A different direction for every `i`.
fn vector(i: usize) -> Vec<f32> {
    (0..DIM)
        .map(|d| ((i * 7 + d * 3) % 11 + 1) as f32 + (i * d) as f32 * 0.05)
        .collect()
}

/// `store` holds [`N`] vectors and its clean snapshot is at `path`.
async fn saved_store(path: &Path) -> UsearchStore {
    let store = UsearchStore::new(DIM).expect("store");
    let items: Vec<_> = (0..N).map(|i| (format!("c{i}"), vector(i))).collect();
    store.upsert_batch(&items).await.expect("upsert");
    store.save(path).await.expect("save");
    store
}

fn moved(path: &Path) -> PathBuf {
    path.with_extension("moved")
}

/// Fail a demotion of `store`: its snapshot cannot be opened.
async fn fail_demotion(store: &UsearchStore, path: &Path) {
    std::fs::rename(path, moved(path)).expect("hide the snapshot");
    assert!(!store.try_demote_to_view().await.expect("demote"));
}

/// Both query methods return an error that names the forced reindex.
async fn assert_queries_refused(store: &UsearchStore) {
    let plain = store.search(&vector(3), 5).await;
    let filtered = store
        .search_filtered(&vector(3), 5, Some("c"), &[], ChunkIdShapes::NewOnly)
        .await;
    for answer in [plain, filtered] {
        let text = answer.expect_err("a query answered").to_string();
        assert!(text.contains("--force"), "{text}");
    }
}

/// Red without the fix: the query answers `Ok` with no hits.
#[tokio::test]
async fn a_query_after_a_failed_demotion_is_refused_until_the_reload() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = saved_store(&path).await;
    fail_demotion(&store, &path).await;
    assert_queries_refused(&store).await;

    // Still unreadable: the next idle sweep changes nothing.
    assert!(!store.try_demote_to_view().await.expect("sweep"));
    assert_queries_refused(&store).await;

    std::fs::rename(moved(&path), &path).expect("bring the snapshot back");
    assert!(store.try_demote_to_view().await.expect("sweep"));
    let hits = store.search(&vector(3), 5).await.expect("search");
    assert_eq!(hits.len(), 5, "the reloaded graph answers");
}

/// A write the store accepts makes the graph usable; removing that vector
/// again leaves the graph empty under the old ids.
/// Red without the fix: the first query answers `Ok` with no hits.
#[tokio::test]
async fn an_accepted_write_ends_the_refusal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = saved_store(&path).await;
    fail_demotion(&store, &path).await;
    assert_queries_refused(&store).await;

    store.upsert("late", vector(N)).await.expect("upsert");
    let hits = store.search(&vector(N), 5).await.expect("search");
    assert_eq!(hits.len(), 1);

    store.remove("late").await.expect("remove");
    assert_queries_refused(&store).await;

    // With no id left the index is empty, not damaged.
    let all: Vec<_> = (0..N).map(|i| format!("c{i}")).collect();
    store.remove_many(&all).await.expect("remove_many");
    let hits = store.search(&vector(3), 5).await.expect("search");
    assert!(hits.is_empty());
}

/// A promotion whose `load` fails while parsing.
/// Red without the fix: the query answers `Ok` with no hits.
#[tokio::test]
async fn a_query_after_a_failed_promotion_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    drop(saved_store(&path).await);
    let store = UsearchStore::load_from(&path).await.expect("load");
    let store = store.expect("snapshot");
    // Settle the mode: `TRUSTY_HNSW_MMAP_SERVE` decides how a load serves.
    store.try_demote_to_view().await.expect("demote");
    std::fs::rename(&path, moved(&path)).expect("hide the snapshot");
    // Zero vectors, then a header without usearch's magic.
    std::fs::write(&path, [0u8; 128]).expect("write the broken file");
    // Its result is not the subject: the graph is empty either way.
    let _ = store.ensure_mutable().await;
    assert_queries_refused(&store).await;
}

/// A write maps its new id before it adds the vector. A query in between must
/// answer in a first build and in a real empty index, also when that index's
/// own snapshot failed to open earlier. Passes before the fix too.
#[tokio::test]
async fn a_first_write_never_refuses_a_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = UsearchStore::new(DIM).expect("store");
    for failed_open in [false, true] {
        if failed_open {
            store.save(&path).await.expect("save");
            fail_demotion(&store, &path).await;
        }
        let hits = store.search(&vector(0), 5).await.expect("empty index");
        assert!(hits.is_empty());
        let key = store.next_key.fetch_add(1, Ordering::Relaxed);
        store.id_to_key.write().await.insert("new".into(), key);
        let hits = store.search(&vector(0), 5).await.expect("mid-write");
        assert!(hits.is_empty());
        store.id_to_key.write().await.clear();
    }
}
