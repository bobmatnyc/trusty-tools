//! #13896: a redb batch write that fails must not pass as an indexed file.
//!
//! Why: the batch writer answered `Ok` when redb refused the batch, so the
//! rescan recorded a hash over chunks that only memory held. Later rescans
//! skipped the file, and a restart lost it.
//! What: each test forces a real redb failure under a durable corpus, then
//! repairs redb and requires the next rescan to write the file.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_13896_tests`.

use super::*;

use std::path::Path;

use crate::core::corpus::CorpusStore;
use crate::service::reindex::hash::hashes_for;
use crate::service::reindex::set_batch_writes_fail;

const OLD: &str = "fn alpha() -> u8 { 1 }\n";
/// Same span and name as [`OLD`], so the chunk id is reused and the batch
/// write, not the superseded-row delete, is what redb refuses.
const NEW: &str = "fn alpha() -> u8 { 2 }\n";

/// One index over `root/src`, its corpus outside the walked tree.
struct Fx {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    id: IndexId,
    indexer: Arc<RwLock<CodeIndexer>>,
    tracker: IndexedFiles,
    corpus: Arc<CorpusStore>,
}

impl Fx {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonicalize");
        let root = base.join("tree");
        std::fs::create_dir(&root).expect("mkdir");
        let (id, indexer, tracker) = fixture(&root);
        let corpus = Arc::new(CorpusStore::open(&base.join("index.redb")).expect("open"));
        indexer.write().await.set_corpus_store(corpus.clone());
        Self {
            _dir: dir,
            root,
            id,
            indexer,
            tracker,
            corpus,
        }
    }

    fn write(&self, content: &str) {
        std::fs::write(self.root.join("a.rs"), content).expect("write a.rs");
    }

    async fn rescan(&self) -> Result<RescanStats, RescanError> {
        reconcile_after_rescan(
            &self.id,
            &self.root,
            &self.root,
            &self.indexer,
            &self.tracker,
        )
        .await
    }

    fn assert_no_hash(&self) {
        assert!(
            hashes_for(&self.id).get(Path::new("a.rs")).is_none(),
            "a hash is cached for content redb does not hold"
        );
        assert_eq!(
            self.corpus.load_file_hashes().expect("hash rows"),
            Vec::new(),
            "a hash row is stored for content redb does not hold"
        );
    }

    /// The text of every chunk redb holds.
    fn durable_text(&self) -> String {
        let chunks = self.corpus.load_all_chunks().expect("chunk rows");
        chunks.into_iter().map(|c| c.content).collect()
    }
}

/// Why: the defect itself. Red before the fix at the first assertion: the pass
/// answers `Ok`, and the hash then skips the file on the next pass.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_failed_redb_batch_write_fails_the_rescan_and_the_next_one_indexes_the_file() {
    let fx = Fx::new().await;
    fx.write(OLD);
    fx.rescan().await.expect("first pass");
    assert!(fx.durable_text().contains("{ 1 }"), "precondition");

    fx.write(NEW);
    set_batch_writes_fail(&fx.corpus, true);
    let failed = fx.rescan().await;
    set_batch_writes_fail(&fx.corpus, false);
    assert!(
        matches!(failed, Err(RescanError::Index { files: 1, .. })),
        "a batch redb refused must fail the pass: {failed:?}"
    );
    assert!(fx.durable_text().contains("{ 1 }"), "redb took no new row");
    fx.assert_no_hash();

    let retry = fx.rescan().await.expect("retry");
    assert_eq!(retry.files_reindexed, 1, "the retry must index it again");
    assert!(fx.durable_text().contains("{ 2 }"), "the edit is durable");
    let settled = fx.rescan().await.expect("settled pass");
    assert_eq!(settled.files_unchanged, 1, "a landed write keeps its hash");
}

/// Why: the failed batch's chunks stay in memory. A file deleted before the
/// retry must still lose them, or the shutdown flush writes them to redb.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_deleted_after_a_failed_batch_write_leaves_no_chunk() {
    let fx = Fx::new().await;
    fx.write(OLD);
    set_batch_writes_fail(&fx.corpus, true);
    let failed = fx.rescan().await;
    set_batch_writes_fail(&fx.corpus, false);
    assert!(failed.is_err(), "the pass must fail: {failed:?}");
    assert!(
        fx.indexer.read().await.chunk_count() > 0,
        "precondition: the chunk is in memory"
    );

    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    let retry = fx.rescan().await.expect("retry");
    assert_eq!(retry.files_removed, 1, "{retry:?}");
    assert_eq!(fx.indexer.read().await.chunk_count(), 0);
}

/// Why: the single-file writer must not record a hash for a write redb
/// refused, or the rescan skips the file it missed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_single_file_write_redb_refused_keeps_no_hash_and_the_next_rescan_indexes_it() {
    let fx = Fx::new().await;
    fx.write(OLD);
    set_batch_writes_fail(&fx.corpus, true);
    let outcome = fx.indexer.read().await.index_file("a.rs", OLD).await;
    set_batch_writes_fail(&fx.corpus, false);
    // #13905: the refusal is an error; the next test pins it.
    assert!(outcome.is_err(), "{outcome:?}");
    fx.assert_no_hash();

    let pass = fx.rescan().await.expect("rescan");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert!(fx.durable_text().contains("{ 1 }"), "the file is durable");
}

/// #13905: a single-file write redb refused is an error to its caller.
///
/// Why: it answered `Ok`, so `POST /index-file` replied `indexed: true` and
/// the reconcile delta stamped the new HEAD over chunks only memory held.
/// What: forces the refusal and requires `Err` with no row in redb.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_single_file_write_redb_refused_is_an_error_to_its_caller() {
    let fx = Fx::new().await;
    fx.write(OLD);
    set_batch_writes_fail(&fx.corpus, true);
    let outcome = fx
        .indexer
        .read()
        .await
        .index_file_outcome("a.rs", OLD)
        .await;
    set_batch_writes_fail(&fx.corpus, false);
    let err = outcome.expect_err("a write redb refused must not answer Ok");
    assert!(format!("{err:#}").contains("redb"), "{err:#}");
    assert_eq!(fx.durable_text(), "", "redb took no row");
    fx.assert_no_hash();
}

/// #13905: a watched save redb refused arms a rescan, and that rescan indexes
/// the file.
///
/// Why: the watcher logged the refusal and armed nothing, so after a crash or
/// an eviction the file stayed out of redb until the next edit or reindex.
/// What: a live save through `apply_modified` with redb refusing must leave
/// the rescan gate armed. The rescan it stands for, run with redb writing
/// again, must make the file durable.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_watched_save_redb_refused_is_retried_by_a_rescan() {
    use crate::core::registry::{IndexHandle, IndexRegistry};
    use crate::service::watch_roots::WatchedRoot;

    let fx = Fx::new().await;
    fx.write(OLD);
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        fx.id.clone(),
        fx.indexer.clone(),
        fx.root.clone(),
    ));
    let watched = WatchedRoot::from_pair(&fx.root, &fx.root);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = RescanGate::new(tx);

    set_batch_writes_fail(&fx.corpus, true);
    crate::service::index_admission::apply_modified(
        &registry,
        &fx.id,
        &fx.root.join("a.rs"),
        &watched,
        &fx.indexer,
        &fx.tracker,
        Some(&gate),
    )
    .await;
    set_batch_writes_fail(&fx.corpus, false);
    assert_eq!(fx.durable_text(), "", "precondition: redb took no row");
    fx.assert_no_hash();
    assert!(
        !gate.request(),
        "a save redb refused armed no rescan, so nothing retries the file"
    );

    let retry = fx.rescan().await.expect("the retry rescan");
    assert_eq!(retry.files_reindexed, 1, "{retry:?}");
    assert!(fx.durable_text().contains("{ 1 }"), "the save is durable");
}
