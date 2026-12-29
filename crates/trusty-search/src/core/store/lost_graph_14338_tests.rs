//! Queries after a failed `view` or `load` emptied the graph (#14095, #14338).
//!
//! What: the snapshot is replaced by a file that opens but holds no index, so
//! usearch itself fails and empties the graph. A missing file would not do: it
//! is refused before usearch sees it (#14484), and the graph stays.
//! Only names that exist before the fix are used, so this file also compiles
//! against the commit it must fail on.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::task::Poll;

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

/// `store` holds [`N`] vectors, all under the path `c`, and its clean snapshot is at `path`.
async fn saved_store(path: &Path) -> UsearchStore {
    let store = UsearchStore::new(DIM).expect("store");
    let items: Vec<_> = (0..N).map(|i| (format!("c/{i}"), vector(i))).collect();
    store.upsert_batch(&items).await.expect("upsert");
    store.save(path).await.expect("save");
    store
}

fn moved(path: &Path) -> PathBuf {
    path.with_extension("moved")
}

/// Move the snapshot aside and put a file without usearch's magic in its
/// place: zero vectors, then a zero header. usearch opens and maps it, so its
/// failure closes no descriptor but the file's own.
fn corrupt(path: &Path) {
    std::fs::rename(path, moved(path)).expect("move the snapshot aside");
    std::fs::write(path, [0u8; 128]).expect("write the broken file");
}

/// Fail a demotion of `store` inside usearch, which empties the graph.
async fn fail_demotion(store: &UsearchStore, path: &Path) {
    corrupt(path);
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

    // Still corrupt: the next idle sweep changes nothing.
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
    let all: Vec<_> = (0..N).map(|i| format!("c/{i}")).collect();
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
    corrupt(&path);
    // Its result is not the subject: the graph is empty either way.
    let _ = store.ensure_mutable().await;
    assert_queries_refused(&store).await;
}

/// An adoption whose `view` fails after its own probe load of the same file
/// succeeded. A read guard on the graph stops it between the two opens.
/// Red without the fix: the query answers `Ok` with no hits.
#[tokio::test]
async fn a_query_after_a_failed_adoption_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = saved_store(&path).await;
    let graph = store.index.read().await;
    let mut adoption = Box::pin(store.adopt_on_disk_snapshot(&path));
    let first = std::future::poll_fn(|cx| Poll::Ready(adoption.as_mut().poll(cx))).await;
    assert!(first.is_pending(), "the adoption must wait for the graph");
    corrupt(&path);
    drop(graph);
    assert!(!adoption.await.expect("adopt"));
    assert_queries_refused(&store).await;
}

/// #14484: a missing snapshot is refused before usearch sees it, so the graph
/// stays in memory and both query methods keep answering from it.
#[tokio::test]
async fn a_missing_snapshot_leaves_queries_working() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = saved_store(&path).await;
    std::fs::remove_file(&path).expect("remove the snapshot");
    assert!(!store.try_demote_to_view().await.expect("demote"));
    let plain = store.search(&vector(3), 5).await.expect("search");
    let filtered = store
        .search_filtered(&vector(3), 5, Some("c"), &[], ChunkIdShapes::NewOnly)
        .await
        .expect("search_filtered");
    assert_eq!((plain.len(), filtered.len()), (5, 5));
}

/// A cancelled first write leaves an id without a vector in an empty index.
/// A refused file emptied nothing, so queries still answer.
/// Red when a refused file also runs `note_failed_open`.
#[tokio::test]
async fn a_refused_snapshot_never_marks_an_empty_graph_lost() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = UsearchStore::new(DIM).expect("store");
    store.save(&path).await.expect("save");
    let key = store.next_key.fetch_add(1, Ordering::Relaxed);
    store.id_to_key.write().await.insert("cut".into(), key);
    std::fs::remove_file(&path).expect("remove the snapshot");
    assert!(!store.try_demote_to_view().await.expect("demote"));
    let hits = store.search(&vector(0), 5).await.expect("search");
    assert!(hits.is_empty());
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
