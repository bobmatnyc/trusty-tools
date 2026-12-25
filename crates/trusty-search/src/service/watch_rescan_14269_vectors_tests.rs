//! #14269: a rescan never embeds the files of a `skip_vector` index.
//!
//! Why: the batch writer behind the rescan embedded every file, whatever the
//! index's vector setting, so four keyword-only indexes each paid a full embed.
//! What: a recording embedder and a real vector store under the production
//! rescan, once with the vector lane off and once with it on.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14269_vectors_tests`.

use super::watch_rescan_14269_tests::{row, Fx, A, A_EDITED, B};
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::core::embed::Embedder;
use crate::core::indexer::SearchQuery;
use crate::core::store::{UsearchStore, VectorStore};

const DIM: usize = 8;

/// Answers every text with one valid vector and counts the calls.
#[derive(Default)]
struct RecordingEmbedder {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Embedder for RecordingEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![1.0; DIM])
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![vec![1.0; DIM]; texts.len()])
    }
    fn dimension(&self) -> usize {
        DIM
    }
}

/// An [`Fx`] with an embedder and a vector store, holding `a.rs` and `b.rs`
/// with their vectors.
async fn vector_fixture() -> (Fx, Arc<RecordingEmbedder>, Arc<dyn VectorStore>) {
    let fx = Fx::new().await;
    let embedder = Arc::new(RecordingEmbedder::default());
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("store"));
    let mut indexer =
        CodeIndexer::new(&fx.id.0, &fx.root).with_components(embedder.clone(), store.clone());
    indexer.set_corpus_store(fx.corpus.clone());
    *fx.indexer.write().await = indexer;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");
    (fx, embedder, store)
}

async fn only_id(fx: &Fx, file: &str) -> String {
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
