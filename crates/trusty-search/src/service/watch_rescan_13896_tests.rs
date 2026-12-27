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
use crate::core::indexer::{set_batch_writes_fail, SearchQuery, SearchStage};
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

    /// The start lines a search for `alpha` answers, and its `index_changing`.
    async fn search(&self) -> (Vec<usize>, bool) {
        let query = SearchQuery {
            text: "alpha".into(),
            stage: Some(SearchStage::Lexical),
            ..Default::default()
        };
        let idx = self.indexer.read().await;
        let (hits, dropped) = idx.search_with_drops(&query).await.expect("search");
        let lines = hits.iter().map(|c| c.start_line).collect();
        (lines, dropped.index_changing)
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

/// #13905: a write redb refuses after the file's old rows were deleted.
///
/// Why: the delete commits first, so redb then holds neither version, and a
/// search reads chunk text from redb. The save still answered `Ok` and stored
/// the new hash, so every rescan skipped the file and no search said so.
/// What: an edit that moves the function changes its chunk id, so the old row
/// is deleted. Redb then refuses the new one. No hash may stay, a search must
/// carry the mark, and a plain rescan must bring the file back and end it.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_refused_write_after_the_delete_marks_searches_until_a_rescan_lands_it() {
    let fx = Fx::new().await;
    fx.write(OLD);
    fx.rescan().await.expect("first pass");
    assert_eq!(fx.search().await, (vec![1], false), "precondition");

    let moved = "\n\n\nfn alpha() -> u8 { 2 }\n";
    fx.write(moved);
    set_batch_writes_fail(&fx.corpus, true);
    let outcome = fx.indexer.read().await.index_file("a.rs", moved).await;
    set_batch_writes_fail(&fx.corpus, false);
    assert_eq!(
        fx.durable_text(),
        "",
        "the old rows left, no new row landed"
    );
    fx.assert_no_hash();
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(
        fx.search().await,
        (vec![], true),
        "a search missed the file without a mark"
    );

    let retry = fx.rescan().await.expect("a rescan that is not forced");
    assert_eq!(retry.files_reindexed, 1, "{retry:?}");
    assert_eq!(fx.search().await, (vec![4], false), "the mark outlived it");
}

/// #13905: a file that no longer has chunks to save must not keep the mark.
///
/// What: a refused write, then the same file emptied; a second refused write,
/// then the file removed. Each must end the mark.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_refused_file_that_is_deleted_or_emptied_leaves_no_mark() {
    let fx = Fx::new().await;
    let idx = fx.indexer.read().await;
    let refuse = || async {
        set_batch_writes_fail(&fx.corpus, true);
        let outcome = idx.index_file("a.rs", OLD).await;
        set_batch_writes_fail(&fx.corpus, false);
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(idx.has_unsaved_files(), "precondition: no mark");
    };
    refuse().await;
    idx.index_file("a.rs", "").await.expect("empty the file");
    assert!(!idx.has_unsaved_files(), "an emptied file kept the mark");
    refuse().await;
    idx.remove_file("a.rs").await.expect("remove the file");
    assert!(!idx.has_unsaved_files(), "a removed file kept the mark");
}

/// #13905: a live delete of a refused file the tracker does not hold.
///
/// Why: the watcher asked redb whether it holds the file. Redb has no row for
/// a refused write, so the delete returned early: the chunk stayed in memory
/// for the shutdown flush to write back, and the mark stayed. Red before the
/// fix at the chunks.
/// What: the delete must empty every store. A delete redb refuses must be an
/// error that keeps the mark, for the retry.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_of_an_untracked_refused_file_leaves_nothing() {
    use crate::core::indexer::TEST_FAIL_CHUNK_DELETE;
    use crate::service::watch_loop::handle_removed_in_root;
    use crate::service::watch_roots::WatchedRoot;

    let fx = Fx::new().await;
    std::fs::write(fx.root.join("kept.rs"), "fn kept() {}\n").expect("write kept.rs");
    let watched = WatchedRoot::from_pair(&fx.root, &fx.root);
    let path = fx.root.join("a.rs");
    let refuse_then_delete = || async {
        fx.write(OLD);
        set_batch_writes_fail(&fx.corpus, true);
        let outcome = fx.indexer.read().await.index_file("a.rs", OLD).await;
        set_batch_writes_fail(&fx.corpus, false);
        assert!(outcome.is_err(), "precondition: {outcome:?}");
        std::fs::remove_file(&path).expect("delete a.rs");
        handle_removed_in_root(&path, &fx.id, &watched, &fx.indexer, &fx.tracker).await
    };

    let failed = refuse_then_delete().await;
    assert!(failed.is_none(), "{failed:?}");
    let left = fx.chunks_in_memory("a.rs").await;
    assert!(left.is_empty(), "the delete kept {left:?}");
    {
        let idx = fx.indexer.read().await;
        assert!(!idx.has_unsaved_files(), "a removed file kept the mark");
        idx.flush_corpus_to_disk(&fx.root).await.expect("flush");
    }
    assert_eq!(fx.durable_text(), "", "the flush wrote removed text back");

    let seam = &TEST_FAIL_CHUNK_DELETE;
    seam.lock().expect("seam").push(fx.id.0.clone());
    let failed = refuse_then_delete().await;
    seam.lock().expect("seam").retain(|id| *id != fx.id.0);
    assert!(failed.is_some(), "redb refused the delete");
    let marked = fx.indexer.read().await.has_unsaved_files();
    assert!(marked, "an unfinished delete ended the mark");
}

/// #13905: the rescan sweep of a refused file that memory no longer holds.
///
/// Why: the sweep lists the tracked files, the hashes and the stored chunks. A
/// refused, untracked file is in none of them once the chunk map is evicted,
/// so its mark stayed until a restart. Red before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_ends_the_mark_of_a_deleted_refused_file_after_an_eviction() {
    let fx = Fx::new().await;
    std::fs::write(fx.root.join("kept.rs"), "fn kept() {}\n").expect("write kept.rs");
    {
        let idx = fx.indexer.read().await;
        set_batch_writes_fail(&fx.corpus, true);
        let outcome = idx.index_file("a.rs", OLD).await;
        set_batch_writes_fail(&fx.corpus, false);
        assert!(outcome.is_err(), "precondition: {outcome:?}");
        assert!(idx.reclaim_memory_now().await > 0, "precondition");
    }
    let pass = fx.rescan().await.expect("rescan");
    let marked = fx.indexer.read().await.has_unsaved_files();
    assert!(!marked, "a deleted file kept the mark: {pass:?}");
}
