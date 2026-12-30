//! #13894: after a rolled-back staged reindex, the retry must remove the old
//! chunks of a file that was changed or deleted between the two runs.
//!
//! Every case ends in [`assert_only_current`], which reads the durable corpus
//! and the search results, then closes the index and repeats both from disk.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::corpus_swap::detach_hook::{self, Parked, Window};
use super::identity_10738_tests::{
    begin, put_generation, reindex, resolve, rollback_settled, walkable_handle,
    walkable_handle_with, PUSHED, PUSHED_BODY,
};
use super::progress::{ReindexProgress, ReindexStatus};
use super::rollback_hashes_13888_tests::{
    files_with_text, rollback, write_files, FaultyEmbedder, NoIndexLimit,
};
use super::spawn_reindex_awaitable;
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::indexer::{warm_corpus, RedbChunkDelete, SearchQuery, TEST_REHYDRATE_DELAY_MS};
use crate::core::memguard::{current_rss_mb, set_index_memory_limit_mb};
use crate::core::registry::{IndexHandle, IndexRegistry, StageStatus};
use crate::service::colocated_storage::COLOCATED_DIR_NAME;
use crate::service::corpus_reopen::{reopen_guarded, ReopenOutcome, REOPEN_ATTEMPT_BUDGET};
use crate::service::server::SearchAppState;
use crate::service::storage_layout::REDB_FILE;

const OLD: &str = "pub fn old_text_13894() -> u8 {\n    1\n}\n";
// Two lines longer, so no chunk id of the old text is reused.
const CHANGED: &str =
    "// one\n// two\npub fn changed_text_13894() -> u8 {\n    let x = 2;\n    x\n}\n";
const GONE: &str = "pub fn gone_text_13894() -> u8 {\n    3\n}\n";
const NONE: &[String] = &[];

/// A registered index over `a.rs` (old text) and `gone.rs`, both indexed.
struct Fixture {
    dir: tempfile::TempDir,
    registry: IndexRegistry,
    handle: Arc<IndexHandle>,
    state: Arc<SearchAppState>,
}

impl Fixture {
    async fn new(id: &str) -> Self {
        Self::with_embedder(id, Arc::new(MockEmbedder::new(8))).await
    }

    async fn with_embedder(id: &str, embedder: Arc<dyn Embedder>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.rs"), OLD).expect("a.rs");
        std::fs::write(dir.path().join("gone.rs"), GONE).expect("gone.rs");
        let registry = IndexRegistry::new();
        let handle = registry.register(walkable_handle_with(id, dir.path(), embedder));
        let state = Arc::new(SearchAppState::new(registry.clone()));
        state.install_embedder(Arc::new(MockEmbedder::new(8))).await;
        reindex(&handle, false).await;
        assert_eq!(files_with_text(&handle, "old_text_13894").await, ["a.rs"]);
        assert_eq!(
            files_with_text(&handle, "gone_text_13894").await,
            ["gone.rs"]
        );
        Self {
            dir,
            registry,
            handle,
            state,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Change `a.rs` and delete `gone.rs` on disk.
    fn edit_disk(&self) {
        std::fs::write(self.root().join("a.rs"), CHANGED).expect("change a.rs");
        std::fs::remove_file(self.root().join("gone.rs")).expect("delete gone.rs");
    }

    /// Edit the disk, then begin a staged run and write the same edits into
    /// staging, as its batches and its prune do. Returns the staging path.
    async fn staged_edits(&self, force: bool) -> PathBuf {
        self.edit_disk();
        let tmp = begin(&self.handle, force).await;
        let indexer = self.handle.indexer.read().await;
        indexer.index_file("a.rs", CHANGED).await.expect("a.rs");
        indexer
            .remove_file_no_kg_rebuild_with("gone.rs", RedbChunkDelete::FailClosed)
            .await
            .expect("gone.rs");
        tmp
    }

    /// The rolled-back live corpus still holds the pre-run text of both files.
    async fn assert_rolled_back(&self) {
        for text in ["old_text_13894", "gone_text_13894"] {
            assert_eq!(
                files_with_text(&self.handle, text).await.len(),
                1,
                "test setup: the rollback keeps the old corpus ({text})"
            );
        }
    }

    /// Retry without force, then assert only the current chunks remain, now
    /// and after the index is closed and opened again from disk.
    async fn retry_and_assert(self) {
        reindex(&self.handle, false).await;
        assert_only_current(&self.handle, "after the retry").await;

        let Self {
            dir,
            registry,
            handle,
            state,
        } = self;
        let id = handle.id.0.clone();
        registry.unregister(&handle.id);
        super::hash::file_hashes().remove(&handle.id);
        drop((registry, handle, state));
        let live = dir.path().join(COLOCATED_DIR_NAME).join(REDB_FILE);
        closed(&live).await;
        let reopened = Arc::new(walkable_handle(&id, dir.path()));
        reopened
            .indexer
            .read()
            .await
            .load_chunks_from_redb()
            .await
            .expect("load from disk");
        assert_only_current(&reopened, "after a restart").await;
    }
}

/// Wait until no detached task of the dropped index holds `live` open.
async fn closed(live: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while let Err(e) = CorpusStore::open(live) {
        assert!(std::time::Instant::now() < deadline, "still open: {e:#}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The files of the search results for `text` whose content contains it.
async fn found(handle: &Arc<IndexHandle>, text: &str) -> Vec<String> {
    warm_corpus(&handle.indexer).await.expect("warm");
    let query = SearchQuery {
        text: text.to_string(),
        top_k: 500,
        ..SearchQuery::default()
    };
    let hits = handle.indexer.read().await.search(&query).await;
    let mut files: Vec<String> = hits
        .expect("search")
        .into_iter()
        .filter(|c| c.content.contains(text))
        .map(|c| {
            let path = Path::new(&c.file);
            let path = path.strip_prefix(&handle.root_path).unwrap_or(path);
            path.to_string_lossy().into_owned()
        })
        .collect();
    files.sort();
    files.dedup();
    files
}

/// The in-memory chunk map holds exactly as many chunks as the corpus does.
async fn assert_map_is_the_corpus(handle: &Arc<IndexHandle>) {
    warm_corpus(&handle.indexer).await.expect("warm");
    let indexer = handle.indexer.read().await;
    let corpus = indexer.corpus_store().expect("corpus");
    assert_eq!(
        indexer.chunk_count(),
        corpus.chunk_count().expect("count"),
        "the chunk map keeps no chunk of the staged run"
    );
}

/// The corpus and the search results hold the changed text of `a.rs`, and
/// neither its old text nor any chunk of the deleted `gone.rs`.
async fn assert_only_current(handle: &Arc<IndexHandle>, when: &str) {
    for text in ["old_text_13894", "gone_text_13894"] {
        assert_eq!(files_with_text(handle, text).await, NONE, "corpus, {when}");
        assert_eq!(found(handle, text).await, NONE, "search, {when}");
    }
    let changed = "changed_text_13894";
    assert_eq!(files_with_text(handle, changed).await, ["a.rs"], "{when}");
    assert_eq!(found(handle, changed).await, ["a.rs"], "search, {when}");
}

/// Why: the rollback kept the staged run's chunk map, so the retry asked it
/// for the old ids of both files, got none, and deleted nothing.
/// What: for an incremental and a force run, change one file and delete
/// another in staging, roll back, check that search serves the old corpus
/// again, retry and assert only current chunks remain.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_retry_after_a_rollback_drops_old_chunks_of_changed_and_deleted_files() {
    for force in [false, true] {
        let fx = Fixture::new(&format!("stale-rollback-{force}-13894")).await;
        let tmp = fx.staged_edits(force).await;
        resolve(&fx.handle, &tmp, &rollback(), force).await;
        fx.assert_rolled_back().await;
        assert_eq!(
            found(&fx.handle, "old_text_13894").await,
            ["a.rs"],
            "force={force}: search serves the re-attached corpus"
        );
        assert_eq!(
            found(&fx.handle, "changed_text_13894").await,
            NONE,
            "force={force}: search does not serve discarded chunks"
        );

        assert_map_is_the_corpus(&fx.handle).await;
        fx.retry_and_assert().await;
    }
}

/// Why: a failed re-open quarantines the index, and the later re-open merged
/// the live rows into the staged run's map, so discarded chunks stayed.
/// What: hold live so the rollback's re-open fails, release it, re-open, and
/// assert search serves the live corpus only; then retry.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_retry_after_a_failed_reopen_drops_old_chunks() {
    let fx = Fixture::new("stale-reopen-fails-13894").await;
    let tmp = fx.staged_edits(false).await;
    let live = fx.root().join(COLOCATED_DIR_NAME).join(REDB_FILE);
    let holder = CorpusStore::open(&live).expect("hold the live corpus");
    resolve(&fx.handle, &tmp, &rollback(), false).await;
    assert!(
        fx.handle.indexer.read().await.is_write_quarantined(),
        "test setup: the failed re-open quarantines"
    );
    drop(holder);
    let reopened = reopen_guarded(&fx.registry, &fx.handle, REOPEN_ATTEMPT_BUDGET).await;
    assert!(
        matches!(reopened, ReopenOutcome::Reopened { .. }),
        "test setup: {reopened:?}"
    );
    fx.assert_rolled_back().await;
    assert_eq!(
        found(&fx.handle, "changed_text_13894").await,
        NONE,
        "search does not serve discarded chunks"
    );
    assert_map_is_the_corpus(&fx.handle).await;

    fx.retry_and_assert().await;
}

/// Why: as above over an EMPTY live corpus, whose load returns before it
/// publishes anything, so it left the whole staged map in place.
/// What: put during a first staged run, fail its rollback's re-open, re-open,
/// and assert the discarded put is not served.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_reopen_of_an_empty_corpus_drops_the_staged_chunks() {
    let id = "stale-reopen-empty-13894";
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = IndexRegistry::new();
    let handle = registry.register(walkable_handle(id, dir.path()));
    let tmp = begin(&handle, false).await;
    handle
        .indexer
        .read()
        .await
        .index_file("a.rs", CHANGED)
        .await
        .expect("a.rs");
    let live = dir.path().join(COLOCATED_DIR_NAME).join(REDB_FILE);
    let holder = CorpusStore::open(&live).expect("hold the live corpus");
    resolve(&handle, &tmp, &rollback(), false).await;
    drop(holder);
    let reopened = reopen_guarded(&registry, &handle, REOPEN_ATTEMPT_BUDGET).await;
    assert!(
        matches!(reopened, ReopenOutcome::Reopened { chunks: 0 }),
        "test setup: {reopened:?}"
    );
    assert_eq!(found(&handle, "changed_text_13894").await, NONE);
    assert_map_is_the_corpus(&handle).await;
}

/// Why: a write path can record a hash while the index is quarantined, and the
/// next reindex replaces the cache at its start, so only a look at the cache
/// before it shows the clear of the re-open.
/// What: fail a rollback's re-open, plant a cache entry, re-open, and assert
/// the entry is gone.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_reopen_empties_the_hash_cache() {
    let fx = Fixture::new("stale-reopen-hashes-13894").await;
    let tmp = fx.staged_edits(false).await;
    let live = fx.root().join(COLOCATED_DIR_NAME).join(REDB_FILE);
    let holder = CorpusStore::open(&live).expect("hold the live corpus");
    resolve(&fx.handle, &tmp, &rollback(), false).await;
    assert!(
        fx.handle.indexer.read().await.is_write_quarantined(),
        "test setup: the failed re-open quarantines"
    );
    drop(holder);
    let cache = super::hash::hashes_for(&fx.handle.id);
    cache.insert(PathBuf::from("ghost.rs"), "stale".into());

    let reopened = reopen_guarded(&fx.registry, &fx.handle, REOPEN_ATTEMPT_BUDGET).await;
    assert!(
        matches!(reopened, ReopenOutcome::Reopened { .. }),
        "test setup: {reopened:?}"
    );
    assert!(
        !cache.contains_key(Path::new("ghost.rs")),
        "the re-open keeps no hash from the quarantine"
    );
}

/// Why: the whole path of a failed run: its batches, its prune and its
/// rollback, as `finish_reindex` runs them.
/// What: 129 new files make two batches and the embedder panics on the
/// second; the first changed `a.rs`. Retry and assert.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_retry_after_a_failed_run_drops_old_chunks() {
    let embedder = Arc::new(FaultyEmbedder {
        inner: MockEmbedder::new(8),
        armed: AtomicBool::new(true),
    });
    let fx = Fixture::with_embedder("stale-failed-run-13894", embedder.clone()).await;
    fx.edit_disk();
    write_files(fx.root(), 129);
    let failed = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(fx.handle.clone(), failed.clone(), false)
        .await
        .expect("reindex task");
    assert_eq!(failed.status.load(), ReindexStatus::Failed, "test setup");
    fx.assert_rolled_back().await;

    embedder.armed.store(false, Ordering::Release);
    fx.retry_and_assert().await;
}

/// Run a reindex until it parks inside its batch commit, after the delete of
/// the changed file's old chunks; returns its task, its progress and the park.
async fn parked_run(
    fx: &Fixture,
) -> (
    tokio::task::JoinHandle<()>,
    Arc<ReindexProgress>,
    tokio::sync::oneshot::Sender<()>,
) {
    let Parked { reached, release } = detach_hook::park(&fx.handle.id.0, Window::BatchCommit);
    let progress = Arc::new(ReindexProgress::new());
    let run = spawn_reindex_awaitable(fx.handle.clone(), progress.clone(), false);
    tokio::time::timeout(Duration::from_secs(60), reached)
        .await
        .expect("the run reaches its batch commit")
        .expect("the park stays registered");
    (run, progress, release)
}

/// Run a reindex that stops at the memory limit after its batch commit.
///
/// Sets the process-wide index memory limit, so callers are `#[serial]`.
async fn stopped_at_the_memory_limit(fx: &Fixture) {
    let restore = NoIndexLimit;
    let rss = current_rss_mb().expect("RSS is readable");
    set_index_memory_limit_mb(Some(rss + 256));
    let (run, stopped, release) = parked_run(fx).await;
    // Other tests free memory meanwhile, so grow until the RSS is past the limit.
    let mut ballast = Vec::new();
    while current_rss_mb().expect("RSS is readable") < rss + 512 && ballast.len() < 32 {
        ballast.push(std::hint::black_box(vec![1u8; 256 << 20]));
    }
    release.send(()).expect("the run is still parked");
    run.await.expect("reindex task");
    drop(ballast);
    drop(restore);
    assert_eq!(
        stopped.status.load(),
        ReindexStatus::AbortedMemory,
        "test setup: the run stops at the memory limit"
    );
}

/// Why: the reported case, a run stopped at the memory limit.
/// What: as `a_reindex_after_a_memory_stop_indexes_every_file`: allocate past
/// the limit while the run is parked in its batch commit, then retry.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
// Sets the process-wide index memory limit.
#[serial_test::serial]
async fn a_retry_after_a_memory_stop_drops_old_chunks() {
    let fx = Fixture::new("stale-memory-13894").await;
    fx.edit_disk();
    stopped_at_the_memory_limit(&fx).await;
    fx.assert_rolled_back().await;

    fx.retry_and_assert().await;
}

/// Makes every cache reload take 1 s while a reader waits 5 ms for it, as a
/// reload longer than the 9 s wait does in production; undone on drop.
struct SlowReload(Option<String>);

impl SlowReload {
    fn set() -> Self {
        let prev = std::env::var("TRUSTY_REHYDRATE_WAIT_MS").ok();
        // SAFETY: the caller is `#[serial_test::serial]`, as every test that
        // sets this variable is.
        unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "5") };
        TEST_REHYDRATE_DELAY_MS.store(1_000, Ordering::Relaxed);
        Self(prev)
    }
}

impl Drop for SlowReload {
    fn drop(&mut self) {
        TEST_REHYDRATE_DELAY_MS.store(0, Ordering::Relaxed);
        // SAFETY: as in `set`.
        match self.0.take() {
            Some(v) => unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", v) },
            None => unsafe { std::env::remove_var("TRUSTY_REHYDRATE_WAIT_MS") },
        }
    }
}

/// The graph stage, and whether the serving graph holds each `*_text_13894`
/// function: `[old, gone, changed]`.
async fn graph_state(handle: &Arc<IndexHandle>) -> (StageStatus, [bool; 3]) {
    let graph = handle.indexer.read().await.snapshot_symbol_graph().await;
    let nodes = graph.all_nodes();
    let holds = |name: &str| nodes.iter().any(|(symbol, ..)| symbol.as_str() == name);
    let status = handle.stages.read().await.graph.status;
    let held = ["old_text_13894", "gone_text_13894", "changed_text_13894"].map(holds);
    (status, held)
}

/// Why: the rollback leaves the caches evicted. With a reload longer than a
/// reader's wait, the graph rebuild at the end of the run gave up and the
/// graph stage stayed `Failed` until the next reindex.
/// What: stop a run at the memory limit with such a reload; the graph stage
/// must be `Ready` over a graph of the live corpus. The next reindex must
/// leave it `Ready` over the current files.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
// Sets the process-wide index memory limit and the environment.
#[serial_test::serial]
async fn a_memory_stop_over_a_slow_reload_leaves_the_graph_ready() {
    let fx = Fixture::new("stale-graph-13894").await;
    fx.edit_disk();
    let slow = SlowReload::set();
    stopped_at_the_memory_limit(&fx).await;
    drop(slow);
    assert_eq!(
        graph_state(&fx.handle).await,
        (StageStatus::Ready, [true, true, false]),
        "after the stop: the graph of the live corpus"
    );
    fx.assert_rolled_back().await;

    reindex(&fx.handle, false).await;
    assert_eq!(
        graph_state(&fx.handle).await,
        (StageStatus::Ready, [false, false, true]),
        "after the next reindex: the graph of the current files"
    );
}

/// Why: a run whose task dies rolls back through its termination guard.
/// What: cancel the run inside its batch commit, after it deleted the old
/// chunks of `a.rs`, wait for the rollback, then retry.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_retry_after_a_dropped_run_drops_old_chunks() {
    let fx = Fixture::new("stale-dropped-13894").await;
    fx.edit_disk();
    let (run, _progress, _release) = parked_run(&fx).await;
    run.abort();
    let died = run.await.expect_err("the run is dropped in its commit");
    assert!(died.is_cancelled(), "{died}");
    rollback_settled(&super::index_semaphore(&fx.handle.id)).await;
    fx.assert_rolled_back().await;

    fx.retry_and_assert().await;
}

/// Why: a put admitted right after the attach must not look up the file's old
/// ids in the staged run's map, and must not be lost to the cache reload.
/// What: put `a.rs` and a new file during the run, park the rollback with the
/// corpus detached, and repeat the same puts from a task until each is
/// accepted; release the rollback after the first refusal. Both must be in the
/// corpus and in search at once, with no old text, and survive the retry.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_put_at_the_end_of_a_rollback_is_kept_and_replaces_the_old_chunks() {
    let id = "stale-put-13894";
    let fx = Fixture::new(id).await;
    let tmp = fx.staged_edits(false).await;
    put_generation(&fx.state, id).await;

    let Parked { reached, release } = detach_hook::park(id, Window::Abort);
    let (handle, reason) = (fx.handle.clone(), rollback());
    let aborted = tokio::spawn(async move { resolve(&handle, &tmp, &reason, false).await });
    reached.await.expect("the rollback reaches its window");
    let handle = fx.handle.clone();
    let (refused_tx, refused) = tokio::sync::oneshot::channel();
    let puts = tokio::spawn(async move {
        let mut refused_tx = Some(refused_tx);
        for (path, body) in [("a.rs", CHANGED), (PUSHED, PUSHED_BODY)] {
            while let Err(e) = handle.indexer.read().await.index_file(path, body).await {
                assert!(format!("{e:#}").contains("#10738"), "{e:#}");
                if let Some(first) = refused_tx.take() {
                    let _ = first.send(());
                }
                tokio::task::yield_now().await;
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(60), refused)
        .await
        .expect("no put was refused within 60 s while the corpus was detached")
        .expect("the put task ended without a refusal while the corpus was detached");
    release.send(()).expect("the rollback is still parked");
    aborted.await.expect("rollback task");
    puts.await.expect("put task");

    for text in ["changed_text_13894", "pushed_10738"] {
        assert_eq!(files_with_text(&fx.handle, text).await.len(), 1, "{text}");
        assert_eq!(found(&fx.handle, text).await.len(), 1, "search, {text}");
    }
    assert_eq!(files_with_text(&fx.handle, "old_text_13894").await, NONE);
    assert_eq!(found(&fx.handle, "old_text_13894").await, NONE);

    let pushed = fx.root().join(PUSHED);
    std::fs::create_dir_all(pushed.parent().expect("parent")).expect("src dir");
    std::fs::write(pushed, PUSHED_BODY).expect("write the pushed file");
    reindex(&fx.handle, false).await;
    assert_eq!(files_with_text(&fx.handle, "pushed_10738").await, [PUSHED]);
    fx.retry_and_assert().await;
}

/// Why: a cache reload started during the run reads STAGING and holds no
/// indexer lock, so it can publish the discarded rows after the rollback.
/// What: evict the caches during the run, pause the reload after its read,
/// roll back, let it publish, and assert search serves only the live corpus.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_reload_of_the_staged_corpus_does_not_outlive_the_rollback() {
    let fx = Fixture::new("stale-reload-13894").await;
    let tmp = fx.staged_edits(false).await;
    let pause = {
        let indexer = fx.handle.indexer.read().await;
        indexer.reclaim_memory_now().await;
        let pause = crate::core::indexer::RehydrateScanPause::arm(&indexer);
        indexer.begin_corpus_rehydrate().expect("a reload starts");
        pause
    };
    pause.scanned().await;
    resolve(&fx.handle, &tmp, &rollback(), false).await;
    pause.release();
    drop(pause);

    assert_eq!(
        found(&fx.handle, "changed_text_13894").await,
        NONE,
        "the discarded chunks are not served"
    );
    assert_eq!(found(&fx.handle, "old_text_13894").await, ["a.rs"]);
    assert_map_is_the_corpus(&fx.handle).await;
    fx.retry_and_assert().await;
}
