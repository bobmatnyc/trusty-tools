//! #13896: a redb batch write that fails must not pass as an indexed file.
//!
//! Why: the batch writer answered `Ok` when redb refused the batch, so the
//! rescan ended as in sync over chunks that only memory held and no retry
//! followed. The single-file writer also stored a hash over them, so later
//! rescans skipped the file, and a restart lost it.
//! What: each test forces a real redb failure under a durable corpus, then
//! repairs redb and requires the next rescan to write the file.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_13896_tests`.

use super::*;

use std::path::Path;

use crate::core::corpus::CorpusStore;
use crate::core::indexer::set_batch_writes_fail;
use crate::service::reindex::hash::hashes_for;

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

    /// The ids of the chunks the resident map holds for `file`.
    async fn chunks_in_memory(&self, file: &str) -> Vec<String> {
        self.indexer.read().await.chunk_ids_for_file(file).await
    }

    /// The text of every chunk redb holds.
    fn durable_text(&self) -> String {
        let chunks = self.corpus.load_all_chunks().expect("chunk rows");
        chunks.into_iter().map(|c| c.content).collect()
    }
}

/// Why: the defect itself. Red before the fix at the first assertion: the pass
/// answers `Ok`, so the watch loop arms no retry.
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
/// #14284: an empty root proves no deletion, so one file stays.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_deleted_after_a_failed_batch_write_leaves_no_chunk() {
    let fx = Fx::new().await;
    fx.write(OLD);
    std::fs::write(fx.root.join("kept.rs"), "fn kept() {}\n").expect("write kept.rs");
    set_batch_writes_fail(&fx.corpus, true);
    let failed = fx.rescan().await;
    set_batch_writes_fail(&fx.corpus, false);
    assert!(failed.is_err(), "the pass must fail: {failed:?}");
    assert!(
        !fx.chunks_in_memory("a.rs").await.is_empty(),
        "precondition: the chunk is in memory"
    );

    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    let retry = fx.rescan().await.expect("retry");
    assert_eq!(retry.files_removed, 1, "{retry:?}");
    assert_eq!(fx.chunks_in_memory("a.rs").await, Vec::<String>::new());
    assert_eq!(fx.chunks_in_memory("kept.rs").await.len(), 1);
}

/// Why: as above for a delete the watcher sees before the retry runs. It acts
/// on a tracked file or on redb rows, and a refused file has no redb rows.
/// Red when the failed batch is not tracked.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_after_a_failed_batch_write_leaves_no_chunk() {
    let fx = Fx::new().await;
    fx.write(OLD);
    std::fs::write(fx.root.join("kept.rs"), "fn kept() {}\n").expect("write kept.rs");
    set_batch_writes_fail(&fx.corpus, true);
    let failed = fx.rescan().await;
    set_batch_writes_fail(&fx.corpus, false);
    assert!(failed.is_err(), "the pass must fail: {failed:?}");
    assert!(
        !fx.chunks_in_memory("a.rs").await.is_empty(),
        "precondition"
    );

    let path = fx.root.join("a.rs");
    std::fs::remove_file(&path).expect("delete a.rs");
    crate::service::watch_loop::handle_removed(
        &path,
        &fx.id,
        &fx.root,
        &fx.root,
        &fx.indexer,
        &fx.tracker,
    )
    .await;
    assert_eq!(fx.chunks_in_memory("a.rs").await, Vec::<String>::new());
}

/// Why: the single-file writer answers `Ok` for the same redb failure, so it
/// must not record a hash either, or the rescan skips the file it missed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_single_file_write_redb_refused_keeps_no_hash_and_the_next_rescan_indexes_it() {
    let fx = Fx::new().await;
    fx.write(OLD);
    set_batch_writes_fail(&fx.corpus, true);
    let outcome = fx.indexer.read().await.index_file("a.rs", OLD).await;
    set_batch_writes_fail(&fx.corpus, false);
    outcome.expect("a failed redb batch is only logged for one file");
    fx.assert_no_hash();

    let pass = fx.rescan().await.expect("rescan");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert!(fx.durable_text().contains("{ 1 }"), "the file is durable");
}
