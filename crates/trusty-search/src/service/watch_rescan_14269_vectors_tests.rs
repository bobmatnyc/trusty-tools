//! #14269: a rescan never embeds the files of a `skip_vector` index.
//!
//! Why: the batch writer behind the rescan embedded every file, whatever the
//! index's vector setting, so four keyword-only indexes each paid a full embed.
//! What: a recording embedder and a real vector store under the production
//! rescan, once with the vector lane off and once with it on. The later tests
//! kill the process: they reload the vector store from its snapshot on disk
//! and compare it with the stored hashes.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14269_vectors_tests`.

use super::watch_rescan_14269_tests::{row, Fx, A, A_EDITED, B};
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::core::embed::Embedder;
use crate::core::indexer::SearchQuery;
use crate::core::store::{UsearchStore, VectorStore};
use crate::service::reindex::hash::hash_content;
use crate::service::storage_layout::{StorageLayout, HNSW_FILE};

const DIM: usize = 8;

/// Answers each text with its own vector, counts the calls and keeps the last
/// vector it gave.
#[derive(Default)]
pub(super) struct RecordingEmbedder {
    pub(super) calls: AtomicUsize,
    last: std::sync::Mutex<Vec<f32>>,
}

impl RecordingEmbedder {
    fn vector(&self, text: &str) -> Vec<f32> {
        let digest = hash_content(text);
        let vector: Vec<f32> = digest
            .bytes()
            .take(DIM)
            .map(|b| f32::from(b) - 75.0)
            .collect();
        *self.last.lock().expect("last") = vector.clone();
        vector
    }
}

#[async_trait::async_trait]
impl Embedder for RecordingEmbedder {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.vector(text))
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|text| self.vector(text)).collect())
    }
    fn dimension(&self) -> usize {
        DIM
    }
}

/// An [`Fx`] with an embedder and a vector store, holding `a.rs` and `b.rs`
/// with their vectors. The snapshot goes to the colocated directory.
pub(super) async fn vector_fixture() -> (Fx, Arc<RecordingEmbedder>, Arc<dyn VectorStore>) {
    let fx = Fx::new().await;
    let embedder = Arc::new(RecordingEmbedder::default());
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("store"));
    std::fs::create_dir(fx.root.join(".trusty-search")).expect("mkdir");
    let mut indexer = CodeIndexer::new(&fx.id.0, &fx.root)
        .with_components(embedder.clone(), store.clone())
        .with_storage_layout(StorageLayout::Colocated);
    indexer.set_corpus_store(fx.corpus.clone());
    *fx.indexer.write().await = indexer;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");
    (fx, embedder, store)
}

fn snapshot_path(fx: &Fx) -> std::path::PathBuf {
    let layout = StorageLayout::Colocated;
    layout.file(&fx.id.0, &fx.root, HNSW_FILE).expect("path")
}

/// What a kill leaves of the vectors: the store read back from its snapshot.
pub(super) async fn after_a_kill(fx: &Fx) -> UsearchStore {
    let loaded = UsearchStore::load_from(&snapshot_path(fx)).await;
    loaded.expect("load").expect("a snapshot on disk")
}

pub(super) async fn only_id(fx: &Fx, file: &str) -> String {
    let ids = fx.indexer.read().await.chunk_ids_for_file(file).await;
    assert_eq!(ids.len(), 1, "{file}: {ids:?}");
    ids[0].clone()
}

/// Why: a rescan of a keyword-only index calls no embedder and adds no vector,
/// while keyword search, symbols and stored hashes follow the files. A vector
/// left from the time the lane was on goes with its old text, even when the
/// new chunk reuses the id; an unchanged file keeps a vector that is still
/// true. Red before the fix: the embedder is called.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_of_a_skip_vector_index_calls_no_embedder_and_leaves_no_stale_vector() {
    let (fx, embedder, store) = vector_fixture().await;
    let (a, b) = (only_id(&fx, "a.rs").await, only_id(&fx, "b.rs").await);
    assert!(store.contains(&a).await && store.contains(&b).await);
    fx.indexer.write().await.set_skip_vector(true);
    embedder.calls.store(0, Ordering::SeqCst);

    let gamma = "fn gamma_14269() -> u8 { 3 }\n";
    fx.write("a.rs", A_EDITED);
    fx.write("c.rs", gamma);
    let pass = fx.rescan().await.expect("rescan");
    assert_eq!(pass.files_reindexed, 2, "{pass:?}");
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 0, "embedder called");

    assert_eq!(
        only_id(&fx, "a.rs").await,
        a,
        "precondition: the id is reused"
    );
    assert!(!store.contains(&a).await, "a vector of the old text stays");
    assert!(
        store.contains(&b).await,
        "an unchanged file lost its vector"
    );
    assert_eq!(store.len().await.expect("len"), 1, "a vector was added");

    let want = vec![row("a.rs", A_EDITED), row("b.rs", B), row("c.rs", gamma)];
    assert_eq!(fx.saved(), want);
    let idx = fx.indexer.read().await;
    let nodes = idx.symbol_graph().await.all_nodes();
    assert!(
        nodes.iter().any(|(symbol, ..)| symbol == "gamma_14269"),
        "the new symbol is missing: {nodes:?}"
    );
    let query = SearchQuery {
        text: "gamma_14269".to_string(),
        top_k: 5,
        expand_graph: false,
        ..Default::default()
    };
    let hits = idx.search(&query).await.expect("search");
    // A hit names its file by absolute path (#402).
    let files: Vec<&str> = hits.iter().map(|h| h.file.as_str()).collect();
    assert!(files.iter().any(|f| f.ends_with("/c.rs")), "{files:?}");
}

/// Why: the control. An index with vectors embeds a re-indexed file as before.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_of_an_index_with_vectors_still_embeds() {
    let (fx, embedder, store) = vector_fixture().await;
    assert_eq!(store.len().await.expect("len"), 2);
    embedder.calls.store(0, Ordering::SeqCst);

    fx.write("a.rs", A_EDITED);
    let pass = fx.rescan().await.expect("rescan");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert!(
        embedder.calls.load(Ordering::SeqCst) > 0,
        "nothing embedded"
    );
    assert!(store.contains(&only_id(&fx, "a.rs").await).await);
}

/// Why: AC 3 for vectors. A kill right after the pass must not leave the hash
/// of the new content beside a snapshot with the old vector: the edited file
/// keeps its chunk id, so no count check sees it. Red before the fix: the hash
/// was stored with the rows, and no snapshot was written.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_saved_hash_has_its_vector_in_the_snapshot_after_a_kill() {
    let (fx, embedder, _store) = vector_fixture().await;
    let a = only_id(&fx, "a.rs").await;
    fx.write("a.rs", A_EDITED);
    let pass = fx.rescan().await.expect("rescan");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert_eq!(
        only_id(&fx, "a.rs").await,
        a,
        "precondition: the id is reused"
    );
    let new_vector = embedder.last.lock().expect("last").clone();

    assert_eq!(fx.saved(), vec![row("a.rs", A_EDITED), row("b.rs", B)]);
    assert!(
        snapshot_path(&fx).is_file(),
        "a saved hash with no snapshot"
    );
    let reloaded = after_a_kill(&fx).await;
    let hits = reloaded.search(&new_vector, 1).await.expect("search");
    assert_eq!(hits[0].chunk_id, a, "{hits:?}");
    assert!(hits[0].score > 0.999, "the old vector is on disk: {hits:?}");
}

/// Edit `a.rs` over a snapshot that cannot be written, then let the save work
/// again. No hash of the edit may exist until it does.
async fn no_hash_until_the_snapshot_is_written(
    fx: &Fx,
    embedder: &RecordingEmbedder,
    repair: impl FnOnce(),
) {
    fx.write("a.rs", A_EDITED);
    let pass = fx.rescan().await.expect("the batch itself lands");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert_eq!(
        fx.saved(),
        vec![row("b.rs", B)],
        "a hash without a snapshot"
    );

    repair();
    embedder.calls.store(0, Ordering::SeqCst);
    let retry = fx.rescan().await.expect("next pass");
    assert_eq!(retry.files_reindexed, 1, "{retry:?}");
    assert!(
        embedder.calls.load(Ordering::SeqCst) > 0,
        "not embedded again"
    );
    assert_eq!(fx.saved(), vec![row("a.rs", A_EDITED), row("b.rs", B)]);
}

/// Why: a snapshot save that fails stores no hash, and the cost is one more
/// embed. A directory at the sidecar's path fails the publish.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_snapshot_save_stores_no_hash() {
    let (fx, embedder, _store) = vector_fixture().await;
    let sidecar = snapshot_path(&fx).with_extension("keys.json");
    let _ = std::fs::remove_file(&sidecar);
    std::fs::create_dir(&sidecar).expect("block the sidecar");
    std::fs::write(sidecar.join("x"), "x").expect("keep it non-empty");
    no_hash_until_the_snapshot_is_written(&fx, &embedder, || {
        std::fs::remove_dir_all(&sidecar).expect("unblock");
    })
    .await;
}

/// Why: the shrink guard (#1717) refuses a save and answers `Ok`; that `Ok`
/// must not vouch for the vectors. The sidecar claims 4,000 vectors on disk.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_refused_snapshot_save_stores_no_hash() {
    let (fx, embedder, _store) = vector_fixture().await;
    let sidecar = snapshot_path(&fx).with_extension("keys.json");
    let keys: std::collections::HashMap<String, u64> =
        (0..4_000).map(|n| (format!("k{n}"), n)).collect();
    let map = serde_json::json!({ "id_to_key": keys, "next_key": 4_000, "dim": DIM });
    std::fs::write(&sidecar, map.to_string()).expect("sidecar");
    no_hash_until_the_snapshot_is_written(&fx, &embedder, || {
        std::fs::remove_file(&sidecar).expect("remove");
    })
    .await;
}
