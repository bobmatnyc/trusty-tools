//! #14411: a save seen by the watcher keeps the file's old rows searchable until
//! its new ones are committed, and keeps them when the embedding fails, which
//! arms a rescan; a graph id the save replaced takes no result's place.

use std::sync::Arc;

use tempfile::TempDir;
use tokio::sync::{Notify, RwLock, Semaphore};

use crate::core::indexer::{SearchQuery, SearchStage};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::{corpus::CorpusStore, store::UsearchStore, CodeIndexer};
use crate::service::index_admission::apply_modified;
use crate::service::watch_roots::WatchedRoot;
use crate::service::{watch_loop::handle_modified, watch_rescan::RescanGate, IndexedFiles};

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
        let vectors = Arc::new(UsearchStore::new(8).expect("vectors"));
        let fx = Self::open(id, |idx, gate| idx.with_components(gate, vectors));
        fx.save("fn zebra() {}\nfn yak() {}\n").await;
        fx.1 .0.notified().await;
        assert_eq!(fx.found().await, (vec![1], 2));
        fx
    }

    /// An empty index, as `build` sets it up.
    fn open(id: &str, build: impl FnOnce(CodeIndexer, Arc<Gate>) -> CodeIndexer) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let gate = Arc::new(Gate(Notify::new(), Semaphore::new(1)));
        let mut idx = build(CodeIndexer::new(id, dir.path()), gate.clone());
        let corpus = CorpusStore::open(&dir.path().join("index.redb")).expect("corpus");
        idx.set_corpus_store(Arc::new(corpus));
        Self(dir, gate, Arc::new(RwLock::new(idx)), IndexedFiles::new())
    }

    async fn save(&self, content: &str) {
        self.save_as("a.rs", content).await;
    }

    async fn save_as(&self, name: &str, content: &str) {
        let root = self.0.path().canonicalize().expect("root");
        std::fs::write(root.join(name), content).expect("write");
        let id = IndexId::new(self.2.read().await.index_id.as_str());
        handle_modified(&root.join(name), &id, &root, &root, &self.2, &self.3).await;
    }

    /// Whether a save of `a.rs` through the watch loop's path arms a rescan.
    async fn save_arms_a_rescan(&self, content: &str) -> bool {
        let root = self.0.path().canonicalize().expect("root");
        let file = root.join("a.rs");
        std::fs::write(&file, content).expect("write");
        let id = IndexId::new(self.2.read().await.index_id.as_str());
        let registry = IndexRegistry::new();
        registry.register(IndexHandle::bare(id.clone(), self.2.clone(), root.clone()));
        let watched = WatchedRoot::from_pair(&root, &root);
        let gate = RescanGate::new(tokio::sync::mpsc::unbounded_channel().0);
        let armed = Some(&gate);
        apply_modified(&registry, &id, &file, &watched, &self.2, &self.3, armed).await;
        !gate.request()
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

#[tokio::test]
#[serial_test::parallel]
async fn a_watcher_save_whose_embedding_fails_arms_a_rescan() {
    let fx = Fixture::new("watch-save-5264-armed").await;
    fx.1 .1.close();
    let armed = fx.save_arms_a_rescan("\n\n\nfn zebra() {}\n").await;
    assert_eq!(fx.found().await, (vec![1], 2), "a failed save lost rows");
    assert!(armed, "the old text stays until the next save");
}

#[tokio::test]
#[serial_test::parallel]
async fn a_save_refused_at_the_chunk_cap_arms_no_rescan() {
    let fx = Fixture::open("watch-save-5264-cap", |idx, _| idx.with_chunk_cap(1));
    let armed = fx.save_arms_a_rescan("fn zebra() {}\nfn yak() {}\n").await;
    assert_eq!(fx.found().await, (vec![1], 1), "the cap did not refuse");
    assert!(!armed, "every save at the cap would walk the whole tree");
}

/// `zebra` calls `alpha` and `beta`; the graph ranks `a.rs` ahead of `z.rs`.
#[tokio::test]
#[serial_test::parallel]
async fn a_dead_graph_id_does_not_take_the_place_of_a_live_result() {
    let fx = Fixture::open("watch-save-5264-graph", |idx, _| idx);
    fx.save_as("q.rs", "fn zebra() { alpha(); beta(); }\n")
        .await;
    fx.save("fn alpha() {}\n").await;
    fx.save_as("z.rs", "fn beta() {}\n").await;
    let query = SearchQuery {
        text: "zebra".into(),
        top_k: 2,
        stage: Some(SearchStage::Graph),
        ..Default::default()
    };
    let files = || async {
        let idx = fx.2.read().await;
        let (hits, dropped) = idx.search_with_drops(&query).await.expect("search");
        let names = hits
            .iter()
            .map(|c| c.file.rsplit('/').next().map(String::from));
        let names: Vec<_> = names.flatten().collect();
        (names.join(" "), dropped.unresolved_corpus)
    };
    assert!(fx.2.read().await.flush_symbol_graph().await);
    assert_eq!(files().await, ("q.rs a.rs".into(), 0));
    fx.save("\n\n\nfn alpha() {}\n").await; // no ticker runs here
    assert_eq!(files().await, ("q.rs z.rs".into(), 1), "before the rebuild");
    assert!(fx.2.read().await.flush_symbol_graph().await);
    assert_eq!(files().await, ("q.rs a.rs".into(), 0), "after the rebuild");
}
