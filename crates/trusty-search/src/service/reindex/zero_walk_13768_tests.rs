//! #13768: a walk that finds zero files never empties a populated index.
//!
//! Why: a forced reindex staged an empty corpus and promoted it over the live
//! one, and an incremental run over an absent root pruned every file.
//! What: each test drives the real `run_reindex` over a data-dir index with a
//! redb corpus, a BM25 lane and a vector store, so the corpus outlives its root.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::core::corpus::CorpusStore;
use crate::core::embed::MockEmbedder;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId};
use crate::core::store::UsearchStore;
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};
use crate::service::storage_layout::storage_layout_8438_tests::Fixture;
use crate::service::storage_layout::StorageLayout;

/// No shared BM25 sub-token (a common digit suffix is one), so each finds one file.
const WORDS: [&str; 2] = ["alphazero", "betazulu"];

/// #13873: shared with `unread_walk_13873_tests`.
pub(super) struct Index {
    /// Declared first: the corpus closes before the fixture's dirs go.
    pub(super) handle: Arc<IndexHandle>,
    pub(super) root: PathBuf,
    fx: Fixture,
}

/// Every store's content: chunk ids, file hashes, warm chunks, BM25 hits, vectors.
#[derive(Debug, PartialEq)]
pub(super) struct Stored {
    pub(super) chunk_ids: Vec<String>,
    pub(super) hashes: Vec<(String, String)>,
    warm_chunks: usize,
    bm25_hits: Vec<usize>,
    vectors: Option<usize>,
}

impl Index {
    /// An empty index; callers are `#[serial]` because [`Fixture`] sets the env.
    pub(super) fn new(id: &str) -> Self {
        Self::configured(id, |_, _| {})
    }

    /// #13873: [`Index::new`] with `configure` applied to the handle (roots,
    /// include paths, globs) before it is shared; the indexer gets the handle's
    /// additional roots.
    pub(super) fn configured(id: &str, configure: impl FnOnce(&mut IndexHandle, &Path)) -> Self {
        let fx = Fixture::new(false);
        // Canonical, so an absent root does not read as a moved one.
        let root = fx.root.path().canonicalize().expect("canonical root");
        let mut indexer = CodeIndexer::new(id, root.clone())
            .with_storage_layout(StorageLayout::DataDir)
            .with_components(
                Arc::new(MockEmbedder::new(8)),
                Arc::new(UsearchStore::new(8).expect("vector store")),
            );
        let live = crate::service::persistence::corpus_redb_path(id).expect("live path");
        indexer.set_corpus_store(Arc::new(CorpusStore::open(&live).expect("open corpus")));
        let indexer = Arc::new(tokio::sync::RwLock::new(indexer));
        let mut handle = IndexHandle::bare(IndexId::new(id), indexer.clone(), root.clone());
        handle.defer_embed = false;
        configure(&mut handle, &root);
        indexer
            .try_write()
            .expect("the indexer is not shared yet")
            .set_additional_roots(handle.additional_roots.clone());
        Self {
            handle: Arc::new(handle),
            root,
            fx,
        }
    }

    /// An index whose two files are chunked, hashed and embedded.
    pub(super) async fn seeded(id: &str) -> Self {
        let index = Self::new(id);
        index.write_files();
        assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
        let stored = index.stored().await;
        assert!(stored.chunk_ids.len() >= 2, "setup: {stored:?}");
        assert!(stored.bm25_hits.iter().all(|n| *n > 0), "setup: {stored:?}");
        assert!(stored.vectors >= Some(2), "setup: {stored:?}");
        index
    }

    fn write_files(&self) {
        for word in WORDS {
            std::fs::write(
                self.root.join(format!("{word}.rs")),
                format!("pub fn {word}() -> u8 {{\n    7\n}}\n"),
            )
            .expect("write source");
        }
    }

    fn remove_files(&self) {
        for word in WORDS {
            std::fs::remove_file(self.root.join(format!("{word}.rs"))).expect("remove source");
        }
    }

    pub(super) async fn reindex(&self, force: bool) -> ReindexStatus {
        let progress = Arc::new(ReindexProgress::new());
        spawn_reindex_awaitable(self.handle.clone(), progress.clone(), force)
            .await
            .expect("reindex task must not panic");
        progress.status.load()
    }

    pub(super) async fn stored(&self) -> Stored {
        let indexer = self.handle.indexer.read().await;
        let corpus = indexer.corpus_store().expect("a corpus is attached");
        let mut chunk_ids: Vec<String> = corpus
            .list_chunk_ids()
            .expect("chunk ids")
            .into_iter()
            .collect();
        chunk_ids.sort();
        let mut hashes = corpus.load_file_hashes().expect("hashes");
        hashes.sort();
        let mut bm25_hits = Vec::new();
        for word in WORDS {
            bm25_hits.push(
                indexer
                    .bm25_search(word, 5, None)
                    .await
                    .expect("bm25")
                    .len(),
            );
        }
        Stored {
            chunk_ids,
            hashes,
            warm_chunks: indexer.in_memory_chunk_count().await,
            bm25_hits,
            vectors: indexer.vector_count().await,
        }
    }

    /// The run was refused: the reason is recorded and no staging file is left.
    pub(super) async fn assert_refused(&self, id: &str, status: ReindexStatus) {
        assert_eq!(status, ReindexStatus::Failed);
        let diag = self.handle.walk_diagnostics.read().await.clone();
        let reason = diag.last_walk_error.clone().unwrap_or_default();
        assert!(reason.contains("nothing was replaced"), "{reason}");
        assert!(diag.walk_refused, "{diag:?}");
        let redb_files: Vec<String> = std::fs::read_dir(self.fx.data_index_dir(id))
            .expect("index dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("redb"))
            .collect();
        assert_eq!(redb_files, vec!["index.redb"], "staging left behind");
    }
}

/// Why: the #13768 data loss. Also pins the state after the refusal: a
/// restart opens the old corpus, and the next forced run over files works.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_over_zero_files_keeps_every_store() {
    let id = "ts-13768-force";
    let index = Index::seeded(id).await;
    let before = index.stored().await;
    index.remove_files();

    let status = index.reindex(true).await;
    assert_eq!(
        index.stored().await,
        before,
        "#13768: the index was replaced"
    );
    index.assert_refused(id, status).await;

    // A restart: close the corpus and open it again from disk.
    drop(index.handle.indexer.write().await.take_corpus_store());
    let live = crate::service::persistence::corpus_redb_path(id).expect("live path");
    let reopened = CorpusStore::open(&live).expect("reopen");
    index
        .handle
        .indexer
        .write()
        .await
        .set_corpus_store(Arc::new(reopened));
    assert_eq!(index.stored().await, before, "the old corpus is on disk");

    // One file back: the next forced run replaces the index as before.
    std::fs::write(index.root.join("alphazero.rs"), "pub fn alphazero() {}\n")
        .expect("write source");
    assert_eq!(index.reindex(true).await, ReindexStatus::Complete);
    let after = index.stored().await;
    assert!(after.bm25_hits[0] > 0, "{after:?}");
    assert_eq!(after.bm25_hits[1], 0, "the deleted file is gone: {after:?}");
    let diag = index.handle.walk_diagnostics.read().await.clone();
    assert!(
        !diag.walk_refused && diag.last_walk_error.is_none(),
        "{diag:?}"
    );
}

/// Why: an absent root makes every stored path look deleted.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_over_an_absent_root_prunes_nothing() {
    let id = "ts-13768-absent";
    let index = Index::seeded(id).await;
    let before = index.stored().await;
    let aside = index.root.with_extension("aside13768");
    std::fs::rename(&index.root, &aside).expect("unmount");

    let status = index.reindex(false).await;
    std::fs::rename(&aside, &index.root).expect("remount");
    assert_eq!(index.stored().await, before, "#13768: chunks were pruned");
    index.assert_refused(id, status).await;

    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert_eq!(index.stored().await, before, "the root is back, unchanged");
}

/// Why: `Path::exists` answers false under an unreadable root too, so the
/// prune's on-disk guard does not protect these files.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_over_an_unreadable_root_prunes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    // Root ignores directory permissions, so the walk would succeed.
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let id = "ts-13768-unreadable";
    let index = Index::seeded(id).await;
    let before = index.stored().await;
    let mode = |m| std::fs::set_permissions(&index.root, std::fs::Permissions::from_mode(m));
    mode(0o000).expect("lock the root");

    let status = index.reindex(false).await;
    mode(0o755).expect("unlock the root");
    assert_eq!(index.stored().await, before, "#13768: chunks were pruned");
    index.assert_refused(id, status).await;
}

/// Why: a quarantined corpus cannot be counted, and unknown is not empty.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_over_zero_files_is_refused_when_the_count_is_unknown() {
    let index = Index::new("ts-13768-unknown");
    {
        let mut indexer = index.handle.indexer.write().await;
        drop(indexer.take_corpus_store());
        indexer.corpus_open_failed = true;
    }
    assert_eq!(index.reindex(true).await, ReindexStatus::Failed);
}

/// Why: criterion 4. An empty index over an empty root has nothing to lose.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_over_zero_files_completes_on_an_empty_index() {
    let index = Index::new("ts-13768-empty");
    assert_eq!(index.reindex(true).await, ReindexStatus::Complete);
    let diag = index.handle.walk_diagnostics.read().await.clone();
    assert!(!diag.walk_refused, "{diag:?}");
    let reason = diag.last_walk_error.unwrap_or_default();
    assert!(reason.contains("zero files"), "{reason}");
}

/// Why: a readable root whose indexed files were all deleted, but which keeps
/// another entry, is a real deletion, so the incremental run still prunes
/// (#848; ruling of 2026-12-20 on #13873).
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_still_prunes_when_every_file_was_deleted() {
    let index = Index::seeded("ts-13768-prune").await;
    index.remove_files();
    // #13873: a root with no entry at all is kept; see the test below.
    std::fs::write(index.root.join("other.bin"), [0u8]).expect("write other entry");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let after = index.stored().await;
    assert!(after.chunk_ids.is_empty(), "{after:?}");
}

/// Why: a root with no entry at all may be an unmounted volume, so the
/// incremental run keeps its files, says so and stamps nothing (ruling of
/// 2026-12-20 on #13873).
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_over_an_empty_root_keeps_its_files() {
    let index = Index::seeded("ts-13873-empty-root").await;
    let before = index.stored().await;
    index.remove_files();
    *index.handle.last_indexed_at.write().await = None;
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let after = index.stored().await;
    assert_eq!(after.chunk_ids, before.chunk_ids, "#13873: pruned");
    assert_eq!(after.hashes, before.hashes);
    assert!(index.handle.last_indexed_at.read().await.is_none());
    let diag = index.handle.walk_diagnostics.read().await.clone();
    let reason = diag.last_walk_error.unwrap_or_default();
    assert!(reason.contains("is empty"), "{reason}");
    assert!(reason.contains("stored chunks kept"), "{reason}");
}

/// Why: the root lists, but every indexed file sits in a subdirectory that does
/// not, so the walk finds zero files and each stored path looks deleted.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_over_an_unreadable_subdirectory_prunes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    // Root ignores directory permissions, so the walk would succeed.
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let id = "ts-13768-subdir";
    let index = Index::seeded(id).await;
    let sub = index.root.join("nested");
    std::fs::create_dir(&sub).expect("create subdirectory");
    for word in WORDS {
        let name = format!("{word}.rs");
        std::fs::rename(index.root.join(&name), sub.join(&name)).expect("move source");
    }
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let before = index.stored().await;
    assert!(before.bm25_hits.iter().all(|n| *n > 0), "setup: {before:?}");
    let mode = |m| std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(m));
    mode(0o000).expect("lock the subdirectory");

    let status = index.reindex(false).await;
    mode(0o755).expect("unlock the subdirectory");
    assert_eq!(index.stored().await, before, "#13768: chunks were pruned");
    index.assert_refused(id, status).await;
}

/// Why: a dangling symlink is a walk error too, but nothing is unreadable: the
/// deletion is real and the prune must run.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_still_prunes_beside_a_dangling_symlink() {
    let index = Index::seeded("ts-13768-dangling").await;
    assert!(index.handle.follow_links, "setup: links are followed");
    std::os::unix::fs::symlink(index.root.join("alphazero.rs"), index.root.join("link.rs"))
        .expect("symlink");
    index.remove_files();
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let diag = index.handle.walk_diagnostics.read().await.clone();
    assert!(diag.last_walk_files_skipped > 0, "setup: {diag:?}");
    let after = index.stored().await;
    assert!(after.chunk_ids.is_empty(), "{after:?}");
}

/// Why: #14545, an unload takes the corpus out and can put it back. The check
/// read that state as "nothing stored" and let a forced run pass.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_check_refuses_a_corpus_that_is_taken_out() {
    let index = Index::seeded("ts-14545-forced").await;
    let walk = crate::service::index_admission::walk(&index.handle);
    assert_eq!(walk.files.len(), 2, "setup");
    let store = index.handle.indexer.write().await.take_corpus_store();

    let verdict = super::zero_walk::check_forced_walk(&index.handle, &walk).await;
    assert!(
        verdict.as_ref().is_err_and(|why| why.contains("#14545")),
        "#14545: the check passed with the corpus taken out: {verdict:?}"
    );

    let store = store.expect("the seeded corpus");
    let _ = index.handle.indexer.write().await.swap_corpus_store(store);
    let verdict = super::zero_walk::check_forced_walk(&index.handle, &walk).await;
    assert_eq!(verdict, Ok(()), "the corpus is back");
}

/// Why: #14545, as above for a walk with no files. The maps are evicted, so
/// only the corpus knows that the index holds chunks.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_zero_file_check_refuses_a_corpus_that_is_taken_out() {
    let index = Index::seeded("ts-14545-zero").await;
    index.remove_files();
    let walk = crate::service::index_admission::walk(&index.handle);
    assert!(walk.files.is_empty(), "setup");
    let evicted = index.handle.indexer.read().await.reclaim_memory_now().await;
    assert!(evicted > 0, "setup: the maps held rows");
    drop(index.handle.indexer.write().await.take_corpus_store());

    let verdict = super::zero_walk::check_zero_walk(&index.handle, true, &walk).await;
    assert!(
        verdict.as_ref().is_err_and(|why| why.contains("#14545")),
        "#14545: the check passed with the corpus taken out: {verdict:?}"
    );
}

/// Why: "taken out" must not cover an index that never had a corpus.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_index_that_never_had_a_corpus_passes_both_checks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    let id = "ts-14545-no-corpus";
    let indexer = Arc::new(tokio::sync::RwLock::new(CodeIndexer::new(id, &root)));
    let handle = Arc::new(IndexHandle::bare(IndexId::new(id), indexer, root));
    let walk = crate::service::index_admission::walk(&handle);

    let zero = super::zero_walk::check_zero_walk(&handle, true, &walk).await;
    assert_eq!(zero, Ok(()));
    let forced = super::zero_walk::check_forced_walk(&handle, &walk).await;
    assert_eq!(forced, Ok(()));
}

/// Why: #14545, the whole path. A forced run starts while an unload has the
/// corpus out. The unload rolls back after the check, and the run then staged
/// an empty corpus and promoted it over the live one.
/// What: the test holds the progress log, which the run needs after the check
/// and before it stages. The check's outcome in the diagnostics shows that the
/// check is done; the corpus goes back before the log is released.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_during_a_rolled_back_unload_keeps_the_stored_chunks() {
    let id = "ts-14545-rollback";
    let index = Index::seeded(id).await;
    let before = index.stored().await;
    index.remove_files();
    let evicted = index.handle.indexer.read().await.reclaim_memory_now().await;
    assert!(evicted > 0, "setup: the maps held rows");
    let store = index.handle.indexer.write().await.take_corpus_store();
    let store = store.expect("the seeded corpus");

    let progress = Arc::new(ReindexProgress::new());
    let log = progress.events.lock().await;
    let run = spawn_reindex_awaitable(index.handle.clone(), progress.clone(), true);
    let checked = async {
        let diagnostics = &index.handle.walk_diagnostics;
        while diagnostics.read().await.last_walk_error.is_none() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), checked)
        .await
        .expect("the run reaches its check");
    let _ = index.handle.indexer.write().await.swap_corpus_store(store);
    drop(log);
    run.await.expect("reindex task must not panic");

    let after = index.stored().await;
    assert_eq!(
        (after.chunk_ids, after.hashes),
        (before.chunk_ids, before.hashes),
        "#14545: the index was replaced"
    );
    index.assert_refused(id, progress.status.load()).await;
}
