//! #13888: a rolled-back staged reindex must not leave its file hashes in the
//! process-wide cache, or the next reindex skips files that have no chunks.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::corpus_swap::detach_hook::{self, Parked, Window};
use super::hash::hashes_for;
use super::identity_10738_tests::{
    begin, corpus_holds, drop_a_staged_run, put_generation, reindex, resolve, rollback_settled,
    walkable_handle, walkable_handle_with, walkable_index, PUSHED, PUSHED_BODY,
};
use super::progress::{ReindexProgress, ReindexStatus};
use super::spawn_reindex_awaitable;
use super::staging::StagingResolution;
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::memguard::{current_rss_mb, set_index_memory_limit_mb};
use crate::core::registry::{IndexHandle, IndexRegistry};
use crate::service::colocated_storage::COLOCATED_DIR_NAME;
use crate::service::corpus_reopen::{reopen_guarded, ReopenOutcome, REOPEN_ATTEMPT_BUDGET};
use crate::service::server::SearchAppState;
use crate::service::storage_layout::REDB_FILE;

/// Write `count` one-function files under `root`; returns their names.
pub(super) fn write_files(root: &Path, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            let name = format!("f{i:03}.rs");
            std::fs::write(
                root.join(&name),
                format!("pub fn f{i:03}_13888() -> usize {{\n    {i}\n}}\n"),
            )
            .expect("write source file");
            name
        })
        .collect()
}

/// Write [`PUSHED`] on disk with the content a put sends.
fn write_pushed(root: &Path) {
    let path = root.join(PUSHED);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("src dir");
    std::fs::write(path, PUSHED_BODY).expect("write pushed file");
}

/// The files of `names` whose chunks the attached corpus lacks.
async fn missing(handle: &Arc<IndexHandle>, names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        if !corpus_holds(handle, name).await {
            out.push(name.clone());
        }
    }
    out
}

/// A registered walkable index with `a.rs` indexed and no reindex running.
async fn registered(
    id: &str,
) -> (
    tempfile::TempDir,
    IndexRegistry,
    Arc<IndexHandle>,
    Arc<SearchAppState>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "pub fn a_13888() -> u8 {\n    1\n}\n",
    )
    .expect("a.rs");
    let registry = IndexRegistry::new();
    let handle = registry.register(walkable_handle(id, dir.path()));
    let state = Arc::new(SearchAppState::new(registry.clone()));
    state.install_embedder(Arc::new(MockEmbedder::new(8))).await;
    reindex(&handle, false).await;
    (dir, registry, handle, state)
}

pub(super) fn rollback() -> StagingResolution {
    StagingResolution::Rollback {
        reason: "test".into(),
    }
}

/// Restores "no index memory limit" when the test ends, pass or fail.
pub(super) struct NoIndexLimit;
impl Drop for NoIndexLimit {
    fn drop(&mut self) {
        set_index_memory_limit_mb(None);
    }
}

/// Why: a first reindex stopped at the memory limit kept its hashes, so the
/// next one skipped every file and ended over an empty corpus.
/// What: the limit sits 256 MiB above the current RSS. The run parks inside
/// its batch commit while the test allocates 768 MiB, so the post-commit check
/// stops it after the hashes are recorded. The next reindex must index every
/// file, and a third must skip every file.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
// Sets the process-wide index memory limit.
#[serial_test::serial]
async fn a_reindex_after_a_memory_stop_indexes_every_file() {
    let id = "rollback-memory-13888";
    let dir = tempfile::tempdir().expect("tempdir");
    let files = write_files(dir.path(), 3);
    let handle = walkable_index(id, dir.path());

    let restore = NoIndexLimit;
    let rss = current_rss_mb().expect("RSS is readable");
    set_index_memory_limit_mb(Some(rss + 256));
    let Parked { reached, release } = detach_hook::park(id, Window::BatchCommit);
    let stopped = Arc::new(ReindexProgress::new());
    let run = spawn_reindex_awaitable(handle.clone(), stopped.clone(), false);
    tokio::time::timeout(std::time::Duration::from_secs(60), reached)
        .await
        .expect("the run reaches its batch commit")
        .expect("the park stays registered");
    let ballast = std::hint::black_box(vec![1u8; 768 << 20]);
    release.send(()).expect("the run is still parked");
    run.await.expect("reindex task");
    drop(ballast);
    drop(restore);
    assert_eq!(
        stopped.status.load(),
        ReindexStatus::AbortedMemory,
        "test setup: the first run stops at the memory limit"
    );
    assert_eq!(
        missing(&handle, &files).await,
        files,
        "test setup: the rollback leaves the live corpus empty"
    );

    let second = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(handle.clone(), second.clone(), false)
        .await
        .expect("reindex task");
    assert_eq!(
        missing(&handle, &files).await,
        Vec::<String>::new(),
        "files with no chunks after the next reindex ({:?}, indexed={}, skipped={})",
        second.status.load(),
        second.indexed.load(Ordering::Acquire),
        second.skipped.load(Ordering::Acquire),
    );

    let third = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(handle.clone(), third.clone(), false)
        .await
        .expect("reindex task");
    assert_eq!(
        third.skipped.load(Ordering::Acquire),
        files.len(),
        "an unchanged file is still skipped after a successful reindex"
    );
}

/// Panics on the marker file while armed, after the first batch committed.
pub(super) struct FaultyEmbedder {
    pub(super) inner: MockEmbedder,
    pub(super) armed: AtomicBool,
}

#[async_trait::async_trait]
impl Embedder for FaultyEmbedder {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.inner.embed(text).await
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        let marked = texts.iter().any(|t| t.contains("f128_13888"));
        assert!(
            !(marked && self.armed.load(Ordering::Acquire)),
            "simulated embedder fault (#13888)"
        );
        self.inner.embed_batch(texts).await
    }
    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
}

/// Why: a run that fails after a committed batch rolls back the same way.
/// What: 129 files make two batches; the embedder panics on the second. The
/// run fails, and the next reindex must index all 129 files.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_reindex_after_a_failed_run_indexes_every_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = write_files(dir.path(), 129);
    let embedder = Arc::new(FaultyEmbedder {
        inner: MockEmbedder::new(8),
        armed: AtomicBool::new(true),
    });
    let handle = Arc::new(walkable_handle_with(
        "rollback-error-13888",
        dir.path(),
        embedder.clone(),
    ));
    let failed = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(handle.clone(), failed.clone(), false)
        .await
        .expect("reindex task");
    assert_eq!(
        failed.status.load(),
        ReindexStatus::Failed,
        "test setup: the first run fails"
    );

    embedder.armed.store(false, Ordering::Release);
    reindex(&handle, false).await;
    assert_eq!(
        missing(&handle, &files).await,
        Vec::<String>::new(),
        "files with no chunks after the next reindex"
    );
}

/// The files whose chunks in the attached corpus contain `text`.
pub(super) async fn files_with_text(handle: &Arc<IndexHandle>, text: &str) -> Vec<String> {
    let corpus = handle.indexer.read().await.corpus_store().expect("corpus");
    let chunks = corpus.load_all_chunks().expect("load chunks");
    let mut files: Vec<String> = chunks
        .into_iter()
        .filter(|c| c.content.contains(text))
        .map(|c| c.file)
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Why: a changed file has a persisted hash that resets its cache entry, and a
/// new file has none, so only the new file was lost.
/// What: index `a.rs`, then change it and add 129 files; the run fails after
/// its first batch commits. A non-forced retry must put the changed text and
/// the new files' text in the live corpus, and drop the old text (#13894).
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_retry_after_a_rollback_indexes_a_new_file_and_a_changed_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("a.rs");
    std::fs::write(&a, "pub fn old_text_13888() {}\n").expect("a.rs");
    let embedder = Arc::new(FaultyEmbedder {
        inner: MockEmbedder::new(8),
        armed: AtomicBool::new(true),
    });
    let handle = Arc::new(walkable_handle_with(
        "rollback-new-and-changed-13888",
        dir.path(),
        embedder.clone(),
    ));
    reindex(&handle, false).await;

    std::fs::write(&a, "pub fn changed_text_13888() {}\n").expect("a.rs");
    write_files(dir.path(), 129);
    let failed = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(handle.clone(), failed.clone(), false)
        .await
        .expect("reindex task");
    assert_eq!(failed.status.load(), ReindexStatus::Failed, "test setup");
    assert_eq!(
        files_with_text(&handle, "old_text_13888").await,
        vec!["a.rs"],
        "test setup: the rollback keeps the old corpus"
    );

    embedder.armed.store(false, Ordering::Release);
    reindex(&handle, false).await;
    assert_eq!(
        files_with_text(&handle, "changed_text_13888").await,
        vec!["a.rs"],
        "the changed file's new text is in the live corpus"
    );
    assert!(
        files_with_text(&handle, "old_text_13888").await.is_empty(),
        "the changed file's old text is gone"
    );
    assert_eq!(
        files_with_text(&handle, "f000_13888").await,
        vec!["f000.rs"],
        "the new file's text is in the live corpus"
    );
}

/// Why: a run whose task is dropped rolls back through its termination guard,
/// and a put taken during that run recorded a hash for discarded chunks.
/// What: drop a staged run that took a put, wait for the rollback, then
/// reindex with the same content on disk; its chunks must be in live.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_reindex_after_a_dropped_run_indexes_the_discarded_put() {
    let id = "rollback-dropped-13888";
    let (run, ()) = drop_a_staged_run(id, || ()).await;
    rollback_settled(&super::index_semaphore(&run.handle.id)).await;
    assert!(
        !corpus_holds(&run.handle, PUSHED).await,
        "test setup: the rollback discards the put"
    );

    write_pushed(&run.root);
    reindex(&run.handle, false).await;
    assert!(
        corpus_holds(&run.handle, PUSHED).await,
        "the next reindex indexes the file whose put was discarded"
    );
}

/// Why: every reindex replaces the cache at its start, so the tests that run
/// one stay green without the rollback's own clear; this one runs none.
/// What: put during a staged run, check that the cache names the put, roll
/// back, and assert the cache is empty.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_rollback_empties_the_hash_cache() {
    let id = "rollback-clear-13888";
    let (_dir, _registry, handle, state) = registered(id).await;
    let tmp = begin(&handle, false).await;
    put_generation(&state, id).await;
    let cache = hashes_for(&handle.id);
    assert!(
        cache.contains_key(Path::new(PUSHED)),
        "test setup: the put recorded its hash"
    );

    resolve(&handle, &tmp, &rollback(), false).await;

    let left: Vec<PathBuf> = cache.iter().map(|e| e.key().clone()).collect();
    assert_eq!(left, Vec::<PathBuf>::new(), "hashes left by the rollback");
}

/// Why: the watcher's rescan skips through the same cache, so a stale hash
/// also kept it from repairing the file.
/// What: roll back a staged run that took a put, then run the rescan; the
/// file's chunks must be in live, and `a.rs` stays there.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_rescan_after_a_rollback_indexes_the_discarded_put() {
    let id = "rollback-rescan-13888";
    let (dir, _registry, handle, state) = registered(id).await;
    let tmp = begin(&handle, false).await;
    put_generation(&state, id).await;
    resolve(&handle, &tmp, &rollback(), false).await;

    write_pushed(dir.path());
    let stats = crate::service::watch_rescan::reconcile_after_rescan(
        &handle.id,
        dir.path(),
        dir.path(),
        &handle.indexer,
        &crate::service::indexed_files::IndexedFiles::new(),
    )
    .await
    .expect("rescan");
    assert!(
        corpus_holds(&handle, PUSHED).await,
        "the rescan indexes the file whose put was discarded: {stats:?}"
    );
    assert!(corpus_holds(&handle, "a.rs").await, "a.rs stays in live");
}

/// Why: fail-open check. When the rollback cannot re-open live, the index is
/// quarantined and re-opened later in the same process; the stale hash must
/// not survive that detour.
/// What: hold live so the rollback's re-open fails, release it, re-open the
/// index, and reindex; the discarded put's file must be in live.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_rollback_whose_reopen_fails_leaves_no_stale_hash() {
    let id = "rollback-reopen-fails-13888";
    let (dir, registry, handle, state) = registered(id).await;
    let tmp = begin(&handle, false).await;
    put_generation(&state, id).await;
    let live = dir.path().join(COLOCATED_DIR_NAME).join(REDB_FILE);
    let holder = CorpusStore::open(&live).expect("hold the live corpus");
    resolve(&handle, &tmp, &rollback(), false).await;
    assert!(
        handle.indexer.read().await.is_write_quarantined(),
        "test setup: the failed re-open quarantines"
    );
    drop(holder);
    let reopened = reopen_guarded(&registry, &handle, REOPEN_ATTEMPT_BUDGET).await;
    assert!(
        matches!(reopened, ReopenOutcome::Reopened { .. }),
        "test setup: {reopened:?}"
    );

    write_pushed(dir.path());
    reindex(&handle, false).await;
    assert!(
        corpus_holds(&handle, PUSHED).await,
        "the next reindex indexes the file whose put was discarded"
    );
}

/// Why: the cache is process-wide, so a hash the attached corpus does not
/// hold must not decide a skip, whatever path left it there.
/// What: plant a cache entry with no persisted row, load, and assert the
/// cache then equals the persisted rows.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn loading_the_cache_drops_a_hash_the_corpus_does_not_hold() {
    let (_dir, _registry, handle, _state) = registered("rollback-load-13888").await;
    let cache = hashes_for(&handle.id);
    cache.insert(PathBuf::from("ghost.rs"), "stale".into());

    let loaded = super::hash_cache::load_into_cache(&handle, &cache).await;

    let keys: Vec<PathBuf> = cache.iter().map(|e| e.key().clone()).collect();
    assert_eq!(loaded, 1);
    assert_eq!(keys, vec![PathBuf::from("a.rs")]);
}

/// One rescan of `root`, as the watch loop runs it.
async fn rescan(
    handle: &Arc<IndexHandle>,
    root: &Path,
) -> Result<crate::service::watch_rescan::RescanStats, crate::service::watch_rescan::RescanError> {
    crate::service::watch_rescan::reconcile_after_rescan(
        &handle.id,
        root,
        root,
        &handle.indexer,
        &crate::service::indexed_files::IndexedFiles::new(),
    )
    .await
}

/// Park a rescan in `window` and roll the staged run back from there.
///
/// With the indexer lock free the rollback completes inside the window. With
/// the rescan holding the lock it queues behind the rescan, which is then
/// released. Either way both have ended on return.
async fn roll_back_during_a_rescan(
    handle: &Arc<IndexHandle>,
    root: &Path,
    tmp: &Path,
    window: Window,
) {
    let Parked { reached, release } = detach_hook::park(&handle.id.0, window);
    let (task_handle, task_root) = (handle.clone(), root.to_path_buf());
    let pass = tokio::spawn(async move { rescan(&task_handle, &task_root).await });
    tokio::time::timeout(std::time::Duration::from_secs(60), reached)
        .await
        .expect("the rescan reaches the window")
        .expect("the park stays registered");
    let lock_is_free = handle.indexer.try_write().is_ok();
    let reason = rollback();
    let aborted = resolve(handle, tmp, &reason, false);
    if lock_is_free {
        aborted.await;
        release.send(()).expect("the rescan is still parked");
    } else {
        tokio::join!(aborted, async {
            release.send(()).expect("the rescan is still parked");
        });
    }
    // A pass that meets the detached corpus is refused; that is no defect.
    let _ = pass.await.expect("rescan task");
}

/// Assert every cached hash names a file the attached corpus holds, and that
/// the next rescan indexes [`PUSHED`].
async fn assert_no_stale_hash(handle: &Arc<IndexHandle>, root: &Path) {
    let cached: Vec<String> = hashes_for(&handle.id)
        .iter()
        .map(|e| e.key().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        missing(handle, &cached).await,
        Vec::<String>::new(),
        "every cached hash names chunks the attached corpus holds"
    );
    write_pushed(root);
    let stats = rescan(handle, root).await.expect("next rescan");
    assert!(
        corpus_holds(handle, PUSHED).await,
        "the next rescan indexes the file: {stats:?}"
    );
}

/// Why: the rescan commits a batch into staging, lets the indexer lock go, and
/// saves the hashes afterwards (#14269). After a rollback in between, a saved
/// hash would name discarded chunks and later rescans would skip the file.
/// What: park the rescan after its batch commit, roll back, release it.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_rollback_after_a_rescan_batch_leaves_no_stale_hash() {
    let (dir, _registry, handle, _state) = registered("rollback-rescan-batch-13888").await;
    let tmp = begin(&handle, false).await;
    write_pushed(dir.path());

    roll_back_during_a_rescan(&handle, dir.path(), &tmp, Window::RescanCommit).await;

    assert_no_stale_hash(&handle, dir.path()).await;
}

/// Why: a rescan loads its hashes from the attached corpus. With staging
/// attached, a rollback after the load must not leave the discarded rows in
/// the cache or in live. Since #14269 the loaded hashes stay in the pass.
/// What: put during a staged run, empty the cache, park the rescan after its
/// load, roll back, release it.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_rollback_while_a_rescan_warms_the_cache_leaves_no_stale_hash() {
    let id = "rollback-rescan-warm-13888";
    let (dir, _registry, handle, state) = registered(id).await;
    let tmp = begin(&handle, false).await;
    put_generation(&state, id).await;
    hashes_for(&handle.id).clear();

    roll_back_during_a_rescan(&handle, dir.path(), &tmp, Window::RescanWarm).await;

    assert_no_stale_hash(&handle, dir.path()).await;
}
