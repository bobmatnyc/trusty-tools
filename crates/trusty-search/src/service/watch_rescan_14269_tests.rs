//! #14269: a rescan's content hashes outlive a daemon restart, and a hash is
//! never stored for content redb does not hold.
//!
//! Why: the rescan forgot each file's stored hash, re-indexed the file and
//! kept the new hash in memory only, so every restart embedded the whole tree
//! again.
//! What: each test runs the production rescan over a real redb corpus. A
//! restart drops the in-process state and loads a new indexer from redb.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14269_tests`.

use super::*;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::core::corpus::{CorpusStore, TEST_FAIL_HASH_SAVE};
use crate::core::indexer::TEST_FAIL_BATCH_COMMIT;
use crate::service::reindex::hash::{hash_content, hashes_for};

pub(super) const A: &str = "fn alpha() -> u8 { 1 }\n";
/// Same span and name as [`A`], so the chunk id is reused and a failed write
/// leaves the old row under the new content's id.
pub(super) const A_EDITED: &str = "fn alpha() -> u8 { 2 }\n";
pub(super) const B: &str = "fn beta() -> u8 { 1 }\n";

/// One index over a tree, its corpus outside the walked tree.
pub(super) struct Fx {
    _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) id: IndexId,
    pub(super) indexer: Arc<RwLock<CodeIndexer>>,
    pub(super) tracker: IndexedFiles,
    pub(super) corpus: Arc<CorpusStore>,
}

impl Fx {
    pub(super) async fn new() -> Self {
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

    pub(super) fn write(&self, name: &str, content: &str) {
        std::fs::write(self.root.join(name), content).expect("write source");
    }

    pub(super) async fn rescan(&self) -> Result<RescanStats, RescanError> {
        reconcile_after_rescan(
            &self.id,
            &self.root,
            &self.root,
            &self.indexer,
            &self.tracker,
        )
        .await
    }

    /// Drop everything a daemon exit drops: hashes, tracked files and the
    /// indexer. The new indexer loads its chunks from redb, as a boot does.
    pub(super) async fn restart(&mut self) {
        hashes_for(&self.id).clear();
        let mut fresh = CodeIndexer::new(&self.id.0, &self.root);
        fresh.set_corpus_store(self.corpus.clone());
        fresh.load_chunks_from_redb().await.expect("load chunks");
        self.indexer = Arc::new(RwLock::new(fresh));
        self.tracker = IndexedFiles::new();
    }

    /// The stored `(file, hash)` rows, sorted.
    pub(super) fn saved(&self) -> Vec<(String, String)> {
        let mut rows = self.corpus.load_file_hashes().expect("hash rows");
        rows.sort();
        rows
    }

    /// The text of every chunk redb holds for `file`.
    pub(super) fn durable_text(&self, file: &str) -> String {
        let chunks = self.corpus.load_all_chunks().expect("chunk rows");
        chunks
            .into_iter()
            .filter(|c| c.file == file)
            .map(|c| c.content)
            .collect()
    }
}

pub(super) fn row(file: &str, content: &str) -> (String, String) {
    (file.to_string(), hash_content(content))
}

/// Why: AC 1, the defect. Red before the fix: no hash is stored and the pass
/// after the restart re-indexes every file, the empty one included.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_restart_after_a_rescan_reindexes_no_unchanged_file() {
    let mut fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.write("empty.rs", "");
    let first = fx.rescan().await.expect("first pass");
    assert_eq!(first.files_reindexed, 3, "{first:?}");
    let want = vec![row("a.rs", A), row("b.rs", B), row("empty.rs", "")];
    assert_eq!(fx.saved(), want, "the pass must store every file's hash");

    fx.restart().await;
    let after = fx.rescan().await.expect("pass after the restart");
    assert_eq!(after.files_reindexed, 0, "{after:?}");
    assert_eq!(after.files_unchanged, 3, "{after:?}");
    assert_eq!(fx.saved(), want, "the stored hashes stay");
}

/// Why: AC 1. A single-file write can put one hash in memory before the first
/// pass after a boot; the stored hashes of every other file must still load.
/// Red before the fix: the load is skipped for a map that is not empty.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_single_file_write_before_the_first_rescan_keeps_the_stored_hashes_in_use() {
    let mut fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");
    fx.restart().await;
    fx.write("a.rs", A_EDITED);
    fx.indexer
        .read()
        .await
        .index_file("a.rs", A_EDITED)
        .await
        .expect("single-file write");

    let pass = fx.rescan().await.expect("pass after the restart");
    assert_eq!(pass.files_reindexed, 0, "{pass:?}");
    assert_eq!(pass.files_unchanged, 2, "{pass:?}");
}

/// Why: AC 2. Only the file edited while the daemon was down is re-indexed.
/// Red before the fix: the unchanged file is re-indexed too.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_edited_while_the_daemon_was_down_is_reindexed() {
    let mut fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");

    fx.restart().await;
    fx.write("a.rs", A_EDITED);
    let pass = fx.rescan().await.expect("pass after the restart");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert_eq!(pass.files_unchanged, 1, "{pass:?}");
    assert!(fx.durable_text("a.rs").contains("{ 2 }"), "edit is durable");
    assert_eq!(fx.saved(), vec![row("a.rs", A_EDITED), row("b.rs", B)]);
}

/// Why: AC 3, the error arm. A batch that fails before its commit leaves no
/// stored hash, and a restart re-indexes the file even when its content went
/// back to the bytes of the earlier hash.
/// Red before the fix at the precondition: no hash was ever stored.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_batch_leaves_no_stored_hash_across_a_restart() {
    let mut fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.rescan().await.expect("first pass");
    assert_eq!(fx.saved(), vec![row("a.rs", A)], "precondition");

    // A line shift: every old row is removed before the commit fails.
    fx.write("a.rs", &format!("\n\n{A}"));
    TEST_FAIL_BATCH_COMMIT
        .lock()
        .expect("seam")
        .push(fx.id.0.clone());
    let failed = fx.rescan().await;
    TEST_FAIL_BATCH_COMMIT
        .lock()
        .expect("seam")
        .retain(|id| *id != fx.id.0);
    assert!(failed.is_err(), "the injected failure fails the pass");
    assert_eq!(fx.saved(), Vec::new(), "a hash outlived a failed batch");

    fx.restart().await;
    fx.write("a.rs", A);
    let retry = fx.rescan().await.expect("pass after the restart");
    assert_eq!(retry.files_reindexed, 1, "{retry:?}");
    assert!(fx.durable_text("a.rs").contains("{ 1 }"));
}

/// Why: AC 3 under #13896. redb refuses the batch write and the batch writer
/// only logs it, so the rescan must not take that `Ok` as a landed write.
/// Red before the fix: the hash is cached and the next pass skips the file.
/// What: accepts an `Err` from the pass too, which is what #13896 asks for.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_batch_write_redb_refused_keeps_no_hash() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    crate::core::indexer::break_chunk_writes(&*fx.indexer.read().await);
    let _ = fx.rescan().await;

    assert_eq!(fx.saved(), Vec::new(), "a hash was stored over no row");
    assert!(
        hashes_for(&fx.id).get(Path::new("a.rs")).is_none(),
        "a hash is cached for content redb does not hold"
    );
}

/// Why: AC 3. A write of the same file by another path must not land between
/// the batch's commit and its hash save.
/// What: holds the file's write lock, as `index_file` does for its whole
/// write, and requires the rescan to write nothing until it is released.
/// Red before the fix: the rescan took no path lock and wrote at once.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_batch_waits_for_another_writer_of_the_same_file() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let idx = fx.indexer.read().await;
    let held = idx.lock_path_for_write("a.rs").await;
    let mut pass = Box::pin(fx.rescan());
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut pass)
            .await
            .is_err(),
        "the rescan finished while another writer held the file"
    );
    assert_eq!(fx.durable_text("a.rs"), "", "a row landed under the lock");
    drop(held);
    let stats = pass.await.expect("rescan");
    assert_eq!(stats.files_reindexed, 1, "{stats:?}");
    assert_eq!(fx.saved(), vec![row("a.rs", A)]);
}

/// Why: AC 4 and AC 3. A pass after a restart now skips unchanged files, so it
/// has to track them, or a later watcher delete finds no ids and the file's
/// chunks stay. The delete has to take the stored hash too, or the same
/// content restored while the daemon is down is skipped and never indexed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_watcher_delete_of_a_skipped_file_takes_its_chunks_and_its_hash() {
    let mut fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.rescan().await.expect("first pass");
    assert_eq!(fx.saved(), vec![row("a.rs", A)], "precondition");
    fx.restart().await;
    let skipped = fx.rescan().await.expect("pass after the restart");
    assert_eq!(skipped.files_unchanged, 1, "{skipped:?}");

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
    assert_eq!(fx.durable_text("a.rs"), "", "the deleted file's rows stay");
    assert_eq!(fx.saved(), Vec::new(), "a hash outlived the file's rows");

    fx.restart().await;
    fx.write("a.rs", A);
    let restored = fx.rescan().await.expect("pass over the restored file");
    assert_eq!(restored.files_reindexed, 1, "{restored:?}");
    assert!(fx.durable_text("a.rs").contains("{ 1 }"));
}

/// Why: AC 3. A hash save that fails after the batch committed costs one more
/// index of the file; it never leaves a hash.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_hash_save_leaves_no_hash_and_the_next_pass_indexes_again() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let at = fx.corpus.path().to_path_buf();
    TEST_FAIL_HASH_SAVE.lock().expect("seam").push(at.clone());
    let pass = fx.rescan().await;
    TEST_FAIL_HASH_SAVE
        .lock()
        .expect("seam")
        .retain(|p| *p != at);
    pass.expect("the batch itself landed");
    assert!(fx.durable_text("a.rs").contains("{ 1 }"), "precondition");
    assert_eq!(fx.saved(), Vec::new(), "a failed save left a hash");

    let retry = fx.rescan().await.expect("next pass");
    assert_eq!(retry.files_reindexed, 1, "{retry:?}");
    assert_eq!(fx.saved(), vec![row("a.rs", A)]);
}

/// Why: a reindex that resumes fills the hash cache from its staging corpus
/// only. A rescan before the staging swap must not add the live hash of a file
/// staging lacks, or the reindex skips it and promotes a corpus without it.
/// What: the cache holds the staged file; the live corpus holds that file, an
/// unchanged one and one the rescan indexes. Red before the fix: the rescan
/// copied every live hash into the cache.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_adds_nothing_to_a_resumed_reindexs_hash_cache() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");
    let cache = hashes_for(&fx.id);
    cache.clear();
    cache.insert(PathBuf::from("a.rs"), hash_content(A));

    fx.write("c.rs", "fn gamma() -> u8 { 3 }\n");
    let pass = fx.rescan().await.expect("rescan before the swap");
    assert_eq!(pass.files_unchanged, 2, "{pass:?}");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    let cached: Vec<PathBuf> = cache.iter().map(|e| e.key().clone()).collect();
    assert_eq!(
        cached,
        vec![PathBuf::from("a.rs")],
        "the reindex skips these"
    );
}

/// Why: a watcher delete forgets the hash, then removes the rows. A write of
/// the same file between the two stored its hash over rows the delete then
/// took, and every later pass skipped the file.
/// What: holds the file's write lock, as `index_file` does for its whole
/// write, and requires the delete to change nothing until it is released.
/// Red before the fix: the delete took no path lock.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_watcher_delete_waits_for_another_writer_of_the_same_file() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.rescan().await.expect("first pass");
    let path = fx.root.join("a.rs");
    let idx = fx.indexer.read().await;
    let held = idx.lock_path_for_write("a.rs").await;
    let mut delete = Box::pin(crate::service::watch_loop::handle_removed(
        &path,
        &fx.id,
        &fx.root,
        &fx.root,
        &fx.indexer,
        &fx.tracker,
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut delete)
            .await
            .is_err(),
        "the delete finished while another writer held the file"
    );
    assert_eq!(
        fx.saved(),
        vec![row("a.rs", A)],
        "the hash left under the lock"
    );
    assert!(fx.durable_text("a.rs").contains("{ 1 }"));
    drop(held);
    delete.await;
    assert_eq!(fx.saved(), Vec::new());
    assert_eq!(fx.durable_text("a.rs"), "");
}
