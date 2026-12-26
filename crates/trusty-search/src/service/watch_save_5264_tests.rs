//! #5264: a save seen by the watcher keeps the file's old rows searchable until
//! its new ones are committed, and keeps them when the embedding fails.

use std::sync::Arc;

use tempfile::TempDir;
use tokio::sync::{Notify, RwLock, Semaphore};

use crate::core::indexer::{SearchQuery, SearchStage};
use crate::core::{corpus::CorpusStore, registry::IndexId, store::UsearchStore, CodeIndexer};
use crate::service::{watch_loop::handle_modified, IndexedFiles};

/// Reports each batch, then holds it for a permit; a closed gate fails it.
struct Gate(Notify, Semaphore);

#[async_trait::async_trait]
impl crate::core::embed::Embedder for Gate {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        unimplemented!("a save embeds through embed_batch")
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.0.notify_one();
        self.1.acquire().await?.forget();
        Ok(vec![vec![0.5; 8]; texts.len()])
    }
    fn dimension(&self) -> usize {
        8
    }
}

struct Fixture(TempDir, Arc<Gate>, Arc<RwLock<CodeIndexer>>, IndexedFiles);

impl Fixture {
    /// An index that holds two chunks of `a.rs`, saved through the watcher.
    async fn new(id: &str) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let gate = Arc::new(Gate(Notify::new(), Semaphore::new(1)));
        let vectors = Arc::new(UsearchStore::new(8).expect("vectors"));
        let mut idx = CodeIndexer::new(id, dir.path()).with_components(gate.clone(), vectors);
        let corpus = CorpusStore::open(&dir.path().join("index.redb")).expect("corpus");
        idx.set_corpus_store(Arc::new(corpus));
        let fx = Self(dir, gate, Arc::new(RwLock::new(idx)), IndexedFiles::new());
        fx.save("fn zebra() {}\nfn yak() {}\n").await;
        fx.1 .0.notified().await;
        assert_eq!(fx.found().await, (vec![1], 2));
        fx
    }

    async fn save(&self, content: &str) {
        let root = self.0.path().canonicalize().expect("root");
        std::fs::write(root.join("a.rs"), content).expect("write");
        let id = IndexId::new(self.2.read().await.index_id.as_str());
        handle_modified(&root.join("a.rs"), &id, &root, &root, &self.2, &self.3).await;
    }

    /// The start lines a search for `zebra` answers, and the file's row count.
    async fn found(&self) -> (Vec<usize>, usize) {
        let query = SearchQuery {
            text: "zebra".into(),
            stage: Some(SearchStage::Lexical),
            ..Default::default()
        };
        let idx = self.2.read().await;
        let (hits, _) = idx.search_with_drops(&query).await.expect("search");
        let lines = hits.iter().map(|c| c.start_line).collect();
        (lines, idx.chunk_ids_for_file("a.rs").await.len())
    }
}

#[tokio::test]
#[serial_test::parallel]
async fn a_search_while_a_watcher_save_embeds_finds_the_old_rows() {
    let fx = Fixture::new("watch-save-5264-held").await;
    let mut save = Box::pin(fx.save("\n\n\nfn zebra() {}\n"));
    tokio::select! {
        () = &mut save => panic!("the save did not wait for its embedding"),
        () = fx.1 .0.notified() => {}
    }
    assert_eq!(fx.found().await, (vec![1], 2), "the old rows left early");
    fx.1 .1.add_permits(1);
    save.await;
    assert_eq!(fx.found().await, (vec![4], 1), "an old row stayed");
}

#[tokio::test]
#[serial_test::parallel]
async fn a_watcher_save_whose_embedding_fails_keeps_the_old_rows() {
    let fx = Fixture::new("watch-save-5264-failed").await;
    fx.1 .1.close();
    fx.save("\n\n\nfn zebra() {}\n").await;
    assert_eq!(fx.found().await, (vec![1], 2), "a failed save lost rows");
    let tracked = fx.3.take(std::path::Path::new("a.rs")).await;
    assert_eq!(tracked.map(|ids| ids.len()), Some(2), "not tracked");
}
