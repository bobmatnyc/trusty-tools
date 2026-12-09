//! #10664 ruling D3b: a mismatched index is text-only and rebuilds by itself.
//!
//! Why: #10664 ruling D3b — "Stop vector search, rebuild automatically."
//! What: a model or dimension mismatch at load blocks the vector lane and
//! queues a rebuild; a precision-only, unknown or unreadable stamp does not.
//! The queue runs one rebuild at a time, waits for other runs, never wakes a
//! parked index, stops after three failures, and re-enables the lane only on
//! a verified matching stamp.
//! Test: `a_model_mismatch_answers_text_only_and_skips_the_vector_lane`,
//! `a_dimension_mismatch_answers_text_only_and_skips_the_vector_lane`,
//! `a_precision_only_difference_keeps_the_vector_lane`,
//! `an_unknown_or_unreadable_stamp_neither_blocks_nor_queues`,
//! `a_mismatch_on_load_queues_a_rebuild_that_restores_the_vector_lane`,
//! `two_mismatched_indexes_rebuild_one_at_a_time_and_a_repeat_is_deduplicated`,
//! `the_rebuild_waits_while_a_user_reindex_holds_the_index`,
//! `three_failed_attempts_leave_the_index_text_only_and_stop`,
//! `an_embedder_change_mid_rebuild_is_not_stamped_as_a_match`,
//! `a_parked_index_is_not_woken_to_rebuild`,
//! `a_retry_does_not_run_after_the_index_is_deleted_during_backoff`,
//! `a_retry_after_a_reload_starts_over_on_the_new_handle`,
//! `a_full_rebuild_whose_stamp_write_fails_leaves_no_stale_stamp`,
//! `blocks_vectors_only_on_model_or_dimension`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::embedder_identity_10664::{capture, entry, fp32, int8, seed, switchable, MODEL};
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::embedder_identity::{EmbedderIdentity, IdentityCheck, StampRead};
use crate::core::indexer::vector_gate::RebuildState;
use crate::core::indexer::{CodeIndexer, SearchQuery};
use crate::core::registry::{IndexHandle, IndexId};
use crate::core::store::UsearchStore;
use crate::service::auto_rebuild::{self, AutoRebuildQueue, BoxFuture, RebuildConfig, RebuildHost};
use crate::service::embedder_supervisor::{
    ActiveBackend, BackendKind, BootstrapState, SwitchableEmbedder,
};
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::reindex::auto_launch::{run_force_rebuild, LaunchMaps, LaunchOutcome};
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};
use trusty_common::embedder::{ExecutionProvider, EMBED_DIM};

/// Wait for `cond` up to 30 s, re-checking every 5 ms; panics naming `what`.
async fn wait_for<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        while !cond().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(found.is_ok(), "timed out waiting for: {what}");
}

/// Counts every embed call, so a test can see whether a query embedded.
struct Counting {
    inner: Arc<dyn Embedder>,
    calls: AtomicUsize,
}

#[async_trait]
impl Embedder for Counting {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.embed(text).await
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.embed_batch(texts).await
    }
    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
    fn identity(&self) -> Option<EmbedderIdentity> {
        self.inner.identity()
    }
}

const BODY: &str = "pub fn zebra_quokka_10664() -> u32 { 7 }\n";

/// Seed an index stamped `stored`, reload it under fp32 through the counting
/// embedder, and index one file. Returns the indexer, its counter and WARNs.
async fn loaded(
    id: &str,
    root: &std::path::Path,
    stored: StampRead,
) -> (CodeIndexer, Arc<Counting>, Vec<String>) {
    std::fs::write(root.join("a.rs"), BODY).expect("source");
    seed(id, root, |c| match &stored {
        StampRead::Stamped(s) => c.write_embedder_identity_sync(s).expect("plant"),
        StampRead::Unreadable(_) => c.write_embedder_identity_bytes(b"{bad").expect("plant"),
        StampRead::Absent => {}
    })
    .await;
    let counting = Arc::new(Counting {
        inner: switchable(false),
        calls: AtomicUsize::new(0),
    });
    let embedder: Arc<dyn Embedder> = counting.clone();
    let (cap, guard) = capture();
    let indexer = build_indexer_from_entry(&entry(id, root), &embedder)
        .await
        .expect("load");
    drop(guard);
    indexer
        .index_file("src/z.rs", BODY)
        .await
        .expect("index file");
    (indexer, counting, cap.identity_warnings())
}

fn query(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_string(),
        top_k: 5,
        expand_graph: false,
        ..Default::default()
    }
}

/// Search once; return the hits and how many embed calls the search made.
async fn search_counting(
    ix: &CodeIndexer,
    counting: &Counting,
    text: &str,
) -> (Vec<String>, usize) {
    let before = counting.calls.load(Ordering::SeqCst);
    let hits = ix.search(&query(text)).await.expect("search");
    let reasons = hits.iter().map(|h| h.match_reason.clone()).collect();
    (reasons, counting.calls.load(Ordering::SeqCst) - before)
}

/// Shared body of tests a and b.
async fn assert_text_only(id: &str, stored: EmbedderIdentity) {
    let root = tempfile::tempdir().expect("tempdir");
    let (ix, counting, warnings) =
        loaded(id, root.path(), StampRead::Stamped(stored.clone())).await;
    assert!(
        ix.vector_gate.is_blocked(),
        "the mismatch blocks the vector lane"
    );
    assert_eq!(warnings.len(), 1, "one WARN: {warnings:?}");
    let (reasons, embeds) = search_counting(&ix, &counting, "zebra_quokka_10664").await;
    assert!(!reasons.is_empty(), "the text lane still answers");
    assert_eq!(
        embeds, 0,
        "the vector lane is not consulted: no query embed"
    );
    assert!(
        reasons
            .iter()
            .all(|r| !r.contains("vector") && !r.contains("hybrid")),
        "text-only results: {reasons:?}"
    );
    let (lane, block) = ix.vector_gate.status_json();
    assert_eq!(lane, "disabled");
    assert_eq!(block["reason"], "embedder_mismatch");
    assert_eq!(
        block["stored"],
        serde_json::to_value(&stored).expect("json")
    );
    assert_eq!(block["active"], serde_json::to_value(fp32()).expect("json"));
    assert!(
        auto_rebuild::global().is_queued(&IndexId::new(id)),
        "an automatic rebuild is queued"
    );
}

/// Why: D3b (a) — another model's vectors rank noise.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_model_mismatch_answers_text_only_and_skips_the_vector_lane() {
    let stored = EmbedderIdentity::new("other-model", EMBED_DIM, false);
    assert_text_only("model-mismatch-10664", stored).await;
}

/// Why: D3b (b) — another dimension's vectors cannot be compared at all.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_dimension_mismatch_answers_text_only_and_skips_the_vector_lane() {
    let stored = EmbedderIdentity::new(MODEL, 768, false);
    assert_text_only("dim-mismatch-10664", stored).await;
}

/// Why: D3b (c) — a precision difference alone stays one WARN, as in #12174.
/// What: also the positive control: the unblocked query DOES embed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_precision_only_difference_keeps_the_vector_lane() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = "precision-10664";
    let (ix, counting, warnings) = loaded(id, root.path(), StampRead::Stamped(int8())).await;
    assert!(
        !ix.vector_gate.is_blocked(),
        "precision alone does not block"
    );
    assert_eq!(warnings.len(), 1, "exactly one WARN: {warnings:?}");
    let (_, embeds) = search_counting(&ix, &counting, "zebra_quokka_10664 precision").await;
    assert!(embeds > 0, "the vector lane runs: the query embedded");
    assert_eq!(ix.vector_gate.status_json().0, "enabled");
    assert!(
        !auto_rebuild::global().is_queued(&IndexId::new(id)),
        "no rebuild queued"
    );
}

/// Why: D3b (d) — owner rulings: unknown and unreadable never block.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_unknown_or_unreadable_stamp_neither_blocks_nor_queues() {
    for (id, stored, warns) in [
        ("unknown-d3b-10664", StampRead::Absent, 0),
        (
            "unreadable-d3b-10664",
            StampRead::Unreadable(String::new()),
            1,
        ),
    ] {
        let root = tempfile::tempdir().expect("tempdir");
        let (ix, _, warnings) = loaded(id, root.path(), stored).await;
        assert!(!ix.vector_gate.is_blocked(), "{id}: not blocked");
        assert_eq!(warnings.len(), warns, "{id}: {warnings:?}");
        assert!(
            !auto_rebuild::global().is_queued(&IndexId::new(id)),
            "{id}: not queued"
        );
    }
}

/// A host over fixed handles whose launch the test scripts.
struct TestHost {
    handles: HashMap<IndexId, Arc<IndexHandle>>,
    launches: Arc<AtomicUsize>,
    launch: Box<dyn Fn(Arc<IndexHandle>) -> BoxFuture<LaunchOutcome> + Send + Sync>,
}

impl RebuildHost for TestHost {
    fn resolve(&self, id: &IndexId) -> Option<Arc<IndexHandle>> {
        self.handles.get(id).cloned()
    }
    fn launch(&self, handle: Arc<IndexHandle>) -> BoxFuture<LaunchOutcome> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        (self.launch)(handle)
    }
}

fn fast() -> RebuildConfig {
    RebuildConfig {
        max_attempts: 3,
        backoff_base: Duration::from_millis(1),
        poll: Duration::from_millis(5),
        missing_grace: Duration::ZERO,
    }
}

/// A handle over a bare indexer whose gate is already blocked.
fn blocked_handle(id: &str) -> Arc<IndexHandle> {
    let ix = CodeIndexer::new(id, std::env::temp_dir());
    ix.vector_gate.block(
        EmbedderIdentity::new("other-model", EMBED_DIM, false),
        fp32(),
    );
    Arc::new(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(ix)),
        std::env::temp_dir(),
    ))
}

async fn rebuild_state(h: &IndexHandle) -> Option<RebuildState> {
    h.indexer
        .read()
        .await
        .vector_gate
        .snapshot()
        .map(|b| b.state)
}

/// Why: D3b (f) — one daemon-wide queue, one rebuild at a time, deduplicated.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn two_mismatched_indexes_rebuild_one_at_a_time_and_a_repeat_is_deduplicated() {
    let (a, b) = (blocked_handle("f-a-10664"), blocked_handle("f-b-10664"));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (in_flight, max_in_flight) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let launches = Arc::new(AtomicUsize::new(0));
    let (r, f, m) = (release.clone(), in_flight.clone(), max_in_flight.clone());
    let host = TestHost {
        handles: [(a.id.clone(), a.clone()), (b.id.clone(), b.clone())].into(),
        launches: launches.clone(),
        launch: Box::new(move |_| {
            let (r, f, m) = (r.clone(), f.clone(), m.clone());
            Box::pin(async move {
                let now = f.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(now, Ordering::SeqCst);
                r.acquire().await.expect("open").forget();
                f.fetch_sub(1, Ordering::SeqCst);
                LaunchOutcome::Refused("scripted".into())
            })
        }),
    };
    let queue = Arc::new(AutoRebuildQueue::new(RebuildConfig {
        max_attempts: 1,
        ..fast()
    }));
    assert!(queue.enqueue(a.id.clone()));
    assert!(!queue.enqueue(a.id.clone()), "a repeat is deduplicated");
    assert!(queue.enqueue(b.id.clone()));
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("the first rebuild starts", || async {
        launches.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(queue.running(), Some(a.id.clone()));
    assert!(
        !queue.enqueue(a.id.clone()),
        "a running index is not queued again"
    );
    assert!(queue.is_queued(&b.id), "the second index waits its turn");
    release.add_permits(1);
    wait_for("the second rebuild starts", || async {
        launches.load(Ordering::SeqCst) == 2
    })
    .await;
    release.add_permits(1);
    wait_for("both finish", || async {
        rebuild_state(&b).await == Some(RebuildState::Failed { attempts: 1 })
    })
    .await;
    worker.abort();
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1, "never two at once");
    assert_eq!(
        launches.load(Ordering::SeqCst),
        2,
        "the duplicate got no rebuild"
    );
}

/// Why: D3b (g) — the rebuild never pre-empts a user reindex.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn the_rebuild_waits_while_a_user_reindex_holds_the_index() {
    let h = blocked_handle("g-user-10664");
    let launches = Arc::new(AtomicUsize::new(0));
    let host = TestHost {
        handles: [(h.id.clone(), h.clone())].into(),
        launches: launches.clone(),
        launch: Box::new(|_| Box::pin(async { LaunchOutcome::Refused("scripted".into()) })),
    };
    let user =
        crate::service::reindex::try_claim_reindex(&h.id, "http", false).expect("user claim");
    let queue = Arc::new(AutoRebuildQueue::new(fast()));
    queue.enqueue(h.id.clone());
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("the rebuild waits", || async {
        rebuild_state(&h).await == Some(RebuildState::WaitingForIndex)
    })
    .await;
    assert_eq!(
        launches.load(Ordering::SeqCst),
        0,
        "nothing launched under the user run"
    );
    drop(user);
    wait_for("the rebuild starts after", || async {
        launches.load(Ordering::SeqCst) > 0
    })
    .await;
    worker.abort();
}

/// Why: D3b (h) — bounded attempts, no loop.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn three_failed_attempts_leave_the_index_text_only_and_stop() {
    let h = blocked_handle("h-fail-10664");
    let launches = Arc::new(AtomicUsize::new(0));
    let host = TestHost {
        handles: [(h.id.clone(), h.clone())].into(),
        launches: launches.clone(),
        launch: Box::new(|_| Box::pin(async { LaunchOutcome::Finished(ReindexStatus::Failed) })),
    };
    let queue = Arc::new(AutoRebuildQueue::new(fast()));
    queue.enqueue(h.id.clone());
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("rebuild_failed", || async {
        rebuild_state(&h).await == Some(RebuildState::Failed { attempts: 3 })
    })
    .await;
    queue.enqueue(h.id.clone());
    wait_for("the failed entry leaves the queue", || async {
        !queue.is_queued(&h.id)
    })
    .await;
    worker.abort();
    assert_eq!(launches.load(Ordering::SeqCst), 3, "no fourth attempt");
    let ix = h.indexer.read().await;
    assert!(ix.vector_gate.is_blocked(), "still text-only");
    assert_eq!(ix.vector_gate.status_json().1["rebuild"], "rebuild_failed");
}

/// Why: D3b (j) — a parked index is never woken just to rebuild.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_parked_index_is_not_woken_to_rebuild() {
    let launches = Arc::new(AtomicUsize::new(0));
    let host = TestHost {
        handles: HashMap::new(),
        launches: launches.clone(),
        launch: Box::new(|_| Box::pin(async { LaunchOutcome::Busy })),
    };
    let queue = Arc::new(AutoRebuildQueue::new(fast()));
    let id = IndexId::new("j-parked-10664");
    queue.enqueue(id.clone());
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("the parked entry is dropped", || async {
        !queue.is_queued(&id)
    })
    .await;
    worker.abort();
    assert_eq!(launches.load(Ordering::SeqCst), 0, "nothing launched");
}

/// A host whose handles a scripted launch can delete or replace (#10664).
struct MapHost {
    handles: Arc<std::sync::Mutex<HashMap<IndexId, Arc<IndexHandle>>>>,
    launched_on: Arc<std::sync::Mutex<Vec<Arc<IndexHandle>>>>,
    launch: Box<dyn Fn(&IndexId) + Send + Sync>,
}

impl RebuildHost for MapHost {
    fn resolve(&self, id: &IndexId) -> Option<Arc<IndexHandle>> {
        self.handles.lock().expect("handles").get(id).cloned()
    }
    fn launch(&self, handle: Arc<IndexHandle>) -> BoxFuture<LaunchOutcome> {
        (self.launch)(&handle.id);
        self.launched_on.lock().expect("launches").push(handle);
        Box::pin(async { LaunchOutcome::Finished(ReindexStatus::Failed) })
    }
}

/// Run `queue` over `host` until nothing is queued or running; returns the
/// handles each launch ran on.
async fn drain(queue: Arc<AutoRebuildQueue>, host: MapHost, id: &IndexId) -> Vec<Arc<IndexHandle>> {
    let launched_on = host.launched_on.clone();
    queue.enqueue(id.clone());
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("the queue settles", || async {
        !launched_on.lock().expect("launches").is_empty()
            && queue.running().is_none()
            && !queue.is_queued(id)
    })
    .await;
    worker.abort();
    let out = launched_on.lock().expect("launches").clone();
    out
}

/// Why: #10664 — a retry must not force-reindex a handle that was deleted or
/// parked during the backoff (both resolve to nothing).
/// What: the first attempt fails and deletes the index; the retry re-resolves,
/// finds nothing, and leaves the queue without a second launch.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_retry_does_not_run_after_the_index_is_deleted_during_backoff() {
    let h = blocked_handle("k-deleted-10664");
    let handles = Arc::new(std::sync::Mutex::new(HashMap::from([(
        h.id.clone(),
        h.clone(),
    )])));
    let map = handles.clone();
    let host = MapHost {
        handles,
        launched_on: Arc::default(),
        launch: Box::new(move |id| {
            map.lock().expect("handles").remove(id);
        }),
    };
    let launched = drain(Arc::new(AutoRebuildQueue::new(fast())), host, &h.id).await;
    assert_eq!(launched.len(), 1, "no attempt ran on the deleted index");
}

/// Why: #10664 — a retry runs only on the handle it failed on; a reload is a
/// new handle whose own rebuild starts at attempt 1.
/// What: the first attempt fails and reloads the index as a new handle; the
/// next three attempts all run on the new handle, none on the old one.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_retry_after_a_reload_starts_over_on_the_new_handle() {
    let old = blocked_handle("k-reloaded-10664");
    let new = blocked_handle("k-reloaded-10664");
    let handles = Arc::new(std::sync::Mutex::new(HashMap::from([(
        old.id.clone(),
        old.clone(),
    )])));
    let (map, replacement) = (handles.clone(), new.clone());
    let host = MapHost {
        handles,
        launched_on: Arc::default(),
        launch: Box::new(move |id| {
            map.lock()
                .expect("handles")
                .insert(id.clone(), replacement.clone());
        }),
    };
    let launched = drain(Arc::new(AutoRebuildQueue::new(fast())), host, &old.id).await;
    assert_eq!(launched.len(), 4, "one on the old handle, three on the new");
    assert!(Arc::ptr_eq(&launched[0], &old));
    assert!(
        launched[1..].iter().all(|h| Arc::ptr_eq(h, &new)),
        "no retry ran on the stale handle"
    );
    assert_eq!(
        rebuild_state(&new).await,
        Some(RebuildState::Failed { attempts: 3 })
    );
}

/// A real colocated index handle for `id` under `root`, embedding with `embedder`.
fn real_handle(id: &str, root: &std::path::Path, embedder: Arc<dyn Embedder>) -> Arc<IndexHandle> {
    std::fs::create_dir_all(root.join(".trusty-search")).expect("store dir");
    std::fs::write(root.join("a.rs"), BODY).expect("source");
    let corpus = CorpusStore::open(&root.join(".trusty-search/index.redb")).expect("open");
    let mut ix = CodeIndexer::new(id, root.to_path_buf())
        .with_storage_layout(crate::service::storage_layout::StorageLayout::Colocated)
        .with_components(
            embedder,
            Arc::new(UsearchStore::new(EMBED_DIM).expect("usearch")),
        );
    ix.set_corpus_store(Arc::new(corpus));
    let mut handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(ix)),
        root.to_path_buf(),
    );
    handle.defer_embed = false;
    handle.extra_skip_dirs.push(".trusty-search".into());
    Arc::new(handle)
}

async fn stamp_of(h: &IndexHandle) -> StampRead {
    h.indexer
        .read()
        .await
        .corpus_store()
        .expect("corpus")
        .read_embedder_identity_sync()
}

/// Why: D3b (e) — a load-time mismatch rebuilds by itself and the lane returns.
/// What: a model-mismatched index loads blocked and queued on the daemon's
/// queue; a worker on a private queue runs the real forced rebuild; the stamp
/// then matches, the lane is enabled, and a query embeds again.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_mismatch_on_load_queues_a_rebuild_that_restores_the_vector_lane() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = "e2e-rebuild-10664";
    let stored = EmbedderIdentity::new("other-model", EMBED_DIM, false);
    let (ix, counting, _) = loaded(id, root.path(), StampRead::Stamped(stored)).await;
    assert!(ix.vector_gate.is_blocked());
    assert!(
        auto_rebuild::global().is_queued(&IndexId::new(id)),
        "queued at load"
    );
    let mut handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(ix)),
        root.path().to_path_buf(),
    );
    handle.defer_embed = false;
    handle.extra_skip_dirs.push(".trusty-search".into());
    let handle = Arc::new(handle);
    let host = TestHost {
        handles: [(handle.id.clone(), handle.clone())].into(),
        launches: Arc::new(AtomicUsize::new(0)),
        launch: Box::new(|h| Box::pin(run_force_rebuild(h, LaunchMaps::default()))),
    };
    // #10664: a private queue, so this worker never drains entries other
    // tests leave on the daemon-wide one.
    let queue = Arc::new(AutoRebuildQueue::new(RebuildConfig::default()));
    queue.enqueue(handle.id.clone());
    let worker = tokio::spawn(queue.run(Arc::new(host)));
    let h = handle.clone();
    wait_for("the vector lane is re-enabled", || {
        let h = h.clone();
        async move { !h.indexer.read().await.vector_gate.is_blocked() }
    })
    .await;
    worker.abort();
    assert_eq!(
        stamp_of(&handle).await,
        StampRead::Stamped(fp32()),
        "the new stamp matches"
    );
    let ix = handle.indexer.read().await;
    assert_eq!(
        ix.embedder_identity_check().await,
        IdentityCheck::Match(fp32())
    );
    let (_, embeds) = search_counting(&ix, &counting, "zebra_quokka_10664 after").await;
    assert!(embeds > 0, "the vector lane answers again");
}

/// Why: D3b (i) — an embedder change during the run produces mixed vectors.
/// What: (1) the stamp step with a start identity the embedder no longer
/// reports writes no stamp; (2) a rebuild whose run switches the embedder is
/// not accepted even though the new stamp matches the new embedder.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_embedder_change_mid_rebuild_is_not_stamped_as_a_match() {
    let root = tempfile::tempdir().expect("tempdir");
    let sw = Arc::new(SwitchableEmbedder::new(
        Arc::new(MockEmbedder::new(EMBED_DIM)),
        backend(MODEL),
    ));
    let h = real_handle("i-change-10664", root.path(), sw.clone());
    h.indexer
        .read()
        .await
        .stamp_embedder_identity(&int8())
        .await;
    assert_eq!(
        stamp_of(&h).await,
        StampRead::Absent,
        "(1) no stamp for a changed embedder"
    );

    h.indexer.read().await.vector_gate.block(
        EmbedderIdentity::new("other-model", EMBED_DIM, false),
        fp32(),
    );
    let sw2 = sw.clone();
    let host = TestHost {
        handles: [(h.id.clone(), h.clone())].into(),
        launches: Arc::new(AtomicUsize::new(0)),
        launch: Box::new(move |h| {
            let sw = sw2.clone();
            Box::pin(async move {
                sw.swap_to(
                    Arc::new(MockEmbedder::new(EMBED_DIM)),
                    backend("switched-model"),
                );
                let ix = h.indexer.read().await;
                let now = ix.active_embedder_identity().expect("identity");
                ix.corpus_store()
                    .expect("corpus")
                    .write_embedder_identity_sync(&now)
                    .expect("w");
                LaunchOutcome::Finished(ReindexStatus::Complete)
            })
        }),
    };
    let queue = Arc::new(AutoRebuildQueue::new(RebuildConfig {
        max_attempts: 1,
        ..fast()
    }));
    queue.enqueue(h.id.clone());
    let worker = tokio::spawn(queue.clone().run(Arc::new(host)));
    wait_for("the attempt ends", || async {
        rebuild_state(&h).await == Some(RebuildState::Failed { attempts: 1 })
    })
    .await;
    worker.abort();
    assert!(
        h.indexer.read().await.vector_gate.is_blocked(),
        "(2) the index stays blocked"
    );
}

fn backend(model: &str) -> ActiveBackend {
    ActiveBackend {
        kind: BackendKind::Ort,
        provider: ExecutionProvider::Cpu,
        model: model.to_string(),
        quantized: false,
        bootstrap: BootstrapState::NotApplicable,
    }
}

/// Why: D3b item 7 — the #12174 critic MEDIUM: a full rebuild that copied
/// the old stamp into staging and then failed its write kept the old stamp.
/// What: an int8 stamp, a full (empty-hash-cache) rebuild under fp32 whose
/// stamp write is made to fail: the corpus ends with no stamp.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_full_rebuild_whose_stamp_write_fails_leaves_no_stale_stamp() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = "k-stale-10664";
    let h = real_handle(id, root.path(), switchable(false));
    // The corpus handle is dropped before the run: promotion needs it released.
    {
        let corpus = h.indexer.read().await.corpus_store().expect("corpus");
        corpus.write_embedder_identity_sync(&int8()).expect("plant");
    }
    crate::core::indexer::embedder_identity::FAIL_STAMP_WRITE
        .lock()
        .expect("lock")
        .push(id.to_string());
    let progress = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(h.clone(), progress.clone(), false)
        .await
        .expect("task");
    crate::core::indexer::embedder_identity::FAIL_STAMP_WRITE
        .lock()
        .expect("lock")
        .retain(|i| i != id);
    assert_eq!(progress.status.load(), ReindexStatus::Complete);
    assert_eq!(
        stamp_of(&h).await,
        StampRead::Absent,
        "no stale int8 stamp on fp32 vectors"
    );
}

/// Why: precision alone never blocks; model or dimension always does.
/// Test: this test.
#[test]
#[serial_test::parallel]
fn blocks_vectors_only_on_model_or_dimension() {
    let mismatch = |s: EmbedderIdentity| IdentityCheck::Mismatch {
        stored: s,
        active: fp32(),
    };
    assert!(!mismatch(int8()).blocks_vectors());
    assert!(mismatch(EmbedderIdentity::new("other-model", EMBED_DIM, false)).blocks_vectors());
    assert!(mismatch(EmbedderIdentity::new(MODEL, 768, false)).blocks_vectors());
    assert!(!IdentityCheck::Unknown.blocks_vectors());
    assert!(!IdentityCheck::Unreadable("x".into()).blocks_vectors());
}
