//! #14094: an index with embedding queued or running is never unloaded.
//!
//! Why: bench5d unloaded an index 146 s into its embed pass. The pass then
//! had its vector save refused and still reported the semantic stage `Ready`.
//! What: every index here is exactly 12 h past its last query, so a tick that
//! keeps it does so for the live job alone. The same tick unloads it once the
//! job has ended, on every way a job can end.
//! Isolation: the tick reads `indexes.toml` under `TRUSTY_DATA_DIR`, so every
//! test is `#[serial_test::serial]` with a private tempdir.
//! Test: `cargo test -p trusty-search --lib -- embed_hold_14094`

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;

use super::idle_budget_sweep::run_idle_budget_tick_at;
use super::query_idle_14094_tests::{
    clear_env, entry, isolate, resident, state_with, H12, QUERIED_AT,
};
use super::state::SearchAppState;
use crate::core::embed::Embedder;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, StageStatus};
use crate::core::store::{UsearchStore, VectorStore};
use crate::service::embed_missing_support_tests::{unembedded_handle, wait_for_stage, DIM};
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::{
    index_semaphore, push_job, spawn_deferred_embed_pass, spawn_reindex_awaitable, wait_for_turn,
    ReindexProgress, ReindexStatus,
};
use crate::service::storage_layout::{StorageLayout, HNSW_FILE};

/// Ceiling on every wait below; headroom on a loaded host, not a budget.
const BOUND: Duration = Duration::from_secs(20);

/// The ends of a parked embed call: `.0` fires when the call arrives, `.1`
/// lets it answer.
type Park = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// What an embed call does once it is let through.
#[derive(Clone, Copy, Default)]
enum Outcome {
    #[default]
    Answer,
    Fail,
    Panic,
}

/// An embedder whose first batch call, or first single-text call, parks until
/// the test releases it.
#[derive(Default)]
struct GateEmbedder {
    batch: Mutex<Option<Park>>,
    single: Mutex<Option<Park>>,
    outcome: Outcome,
}

/// Signal and wait on `gate` once; later calls pass straight through.
async fn pass_gate(gate: &Mutex<Option<Park>>) {
    let park = gate.lock().expect("gate lock").take();
    if let Some((reached, release)) = park {
        let _ = reached.send(());
        let _ = release.await;
    }
}

fn vector(seed: usize) -> Vec<f32> {
    (0..DIM).map(|d| (seed + d + 1) as f32).collect()
}

#[async_trait::async_trait]
impl Embedder for GateEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        pass_gate(&self.single).await;
        Ok(vector(0))
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        pass_gate(&self.batch).await;
        match self.outcome {
            Outcome::Answer => Ok((0..texts.len()).map(vector).collect()),
            Outcome::Fail => anyhow::bail!("injected embed failure (#14094)"),
            Outcome::Panic => panic!("injected embed panic (#14094)"),
        }
    }
    fn dimension(&self) -> usize {
        DIM
    }
}

/// A gate and the two ends the test keeps: `(park, reached, release)`.
fn gate() -> (Park, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (reached_tx, reached_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    ((reached_tx, release_rx), reached_rx, release_tx)
}

async fn bounded<T>(what: &str, fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, fut)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

fn progress() -> Arc<ReindexProgress> {
    Arc::new(ReindexProgress::new())
}

/// An `indexes.toml` row 12 h past its last query, rooted where the handle
/// is, with its embed pass still owed.
fn idle_entry(id: &str, root: &Path) -> PersistedIndex {
    PersistedIndex {
        root_path: root.to_path_buf(),
        deferred_embed_pending: true,
        ..entry(id, Some(QUERIED_AT), None)
    }
}

/// One idle/budget tick at the moment the index is 12 h idle.
async fn tick(state: &Arc<SearchAppState>) {
    bounded(
        "the idle tick",
        run_idle_budget_tick_at(state, QUERIED_AT + H12, H12),
    )
    .await;
}

/// The premise of every case below: nothing but the job kept `id` resident.
async fn assert_next_tick_unloads(state: &Arc<SearchAppState>, id: &str) {
    assert!(resident(state, id), "still resident when its job ended");
    tick(state).await;
    assert!(
        !resident(state, id),
        "with no live job '{id}' unloads at the next tick"
    );
}

fn pending_marker(id: &str) -> bool {
    crate::service::persistence::load_index_registry()
        .expect("indexes.toml")
        .into_iter()
        .find(|e| e.id == id)
        .expect("row")
        .deferred_embed_pending
}

/// A resident index of `n` unembedded chunks over `embedder`, 12 h idle.
async fn embedding_state(
    id: &str,
    n: usize,
    embedder: GateEmbedder,
) -> (
    Arc<SearchAppState>,
    Arc<IndexHandle>,
    [tempfile::TempDir; 2],
) {
    let (handle, _store, root) = unembedded_handle(id, n, Arc::new(embedder)).await;
    let data = isolate(&[idle_entry(id, root.path())]);
    let state = state_with(&[]);
    state.registry.restore(Arc::clone(&handle));
    (state, handle, [root, data])
}

/// Brief test 1: a tick during a running pass keeps the index, the pass then
/// ends durable, and the next tick unloads the index.
///
/// Fails before the fix: the tick unloaded the index mid-pass.
#[tokio::test]
#[serial_test::serial]
async fn a_running_embed_pass_is_never_unloaded_and_ends_durable() {
    clear_env();
    let id = "hold-running-14094";
    let (park, reached, release) = gate();
    let embedder = GateEmbedder {
        batch: Mutex::new(Some(park)),
        ..Default::default()
    };
    let (state, handle, dirs) = embedding_state(id, 5, embedder).await;
    spawn_deferred_embed_pass(Arc::clone(&handle), progress(), 5);
    bounded("the pass reaches the embedder", reached)
        .await
        .expect("the parked call signals");

    tick(&state).await;
    assert!(
        resident(&state, id),
        "an index with a running embed pass must not be unloaded"
    );

    let _ = release.send(());
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(!pending_marker(id), "a durable pass clears the marker");
    let path = StorageLayout::default()
        .file(id, dirs[0].path(), HNSW_FILE)
        .expect("snapshot path");
    let on_disk = UsearchStore::load_from(&path)
        .await
        .expect("load the snapshot")
        .expect("the pass wrote a snapshot");
    assert_eq!(
        on_disk.len().await.expect("len"),
        5,
        "a fresh open finds every vector"
    );
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 2: a job waiting for its turn holds its index.
///
/// Fails before the fix: only a running reindex or a query held it.
#[tokio::test]
#[serial_test::serial]
async fn a_queued_embed_job_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-queued-14094";
    let entries = [entry(id, Some(QUERIED_AT), None)];
    let _data = isolate(&entries);
    let state = state_with(&entries);
    let handle = state.registry.get(&IndexId::new(id)).expect("resident");
    let job = push_job(handle, progress(), 1);

    tick(&state).await;
    let kept = resident(&state, id);
    // Settle before asserting, so a failure leaves no job on the global heap.
    drop(job);
    assert!(
        kept,
        "an index with a queued embed job must not be unloaded"
    );
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// A job parked on an operator pause has left the heap and holds no permit.
/// It still owes its work, so it still holds its index.
///
/// Fails before the fix: neither the queue nor the permit showed it.
#[tokio::test]
#[serial_test::serial]
async fn a_paused_embed_job_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-paused-14094";
    let entries = [entry(id, Some(QUERIED_AT), None)];
    let _data = isolate(&entries);
    let state = state_with(&entries);
    let handle = state.registry.get(&IndexId::new(id)).expect("resident");
    handle.embedding_pause.pause();
    let task = tokio::spawn(wait_for_turn(push_job(Arc::clone(&handle), progress(), 1)));
    // Current-thread runtime: the task claims its job and parks on the pause
    // in its first poll.
    tokio::task::yield_now().await;

    tick(&state).await;
    let kept = resident(&state, id);
    handle.embedding_pause.resume();
    let ended = bounded("the resumed job ends", task).await;
    assert!(ended.expect("job task").is_ok());
    assert!(
        kept,
        "an index with a paused embed job must not be unloaded"
    );
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// A pause during a pass ends that job and queues another; the index stays
/// held across the hand-over.
///
/// Fails before the fix: the re-queued job held nothing.
#[tokio::test]
#[serial_test::serial]
async fn a_pass_requeued_by_a_pause_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-requeued-14094";
    // Two waves, so the pause lands on a wave boundary with work left.
    let n = crate::core::indexer::resolve_embed_inflight() * 512 + 1;
    let (park, reached, release) = gate();
    let embedder = GateEmbedder {
        batch: Mutex::new(Some(park)),
        ..Default::default()
    };
    let (state, handle, _dirs) = embedding_state(id, n, embedder).await;
    let task = tokio::spawn(wait_for_turn(push_job(Arc::clone(&handle), progress(), n)));
    bounded("wave 1 starts", reached).await.expect("signal");
    handle.embedding_pause.pause();
    let _ = release.send(());
    let ended = bounded("the paused pass ends", task).await;
    assert!(ended.expect("job task").is_ok());

    tick(&state).await;
    let kept = resident(&state, id);
    handle.embedding_pause.resume();
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(kept, "an index with a re-queued pass must not be unloaded");
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 3, failed pass: `Failed` with its marker kept is not a live
/// job, so the index unloads. Holds before the fix too: it pins that the
/// protection ends.
#[tokio::test]
#[serial_test::serial]
async fn protection_ends_when_a_pass_fails() {
    clear_env();
    let id = "hold-failed-14094";
    let embedder = GateEmbedder {
        outcome: Outcome::Fail,
        ..Default::default()
    };
    let (state, handle, _dirs) = embedding_state(id, 3, embedder).await;
    spawn_deferred_embed_pass(Arc::clone(&handle), progress(), 3);
    wait_for_stage(&handle, StageStatus::Failed).await;
    assert!(pending_marker(id), "a failed pass keeps the marker");
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 3, dropped task: a job task aborted mid-embed releases the
/// index, though its stage never settles. Holds before the fix too.
#[tokio::test]
#[serial_test::serial]
async fn protection_ends_when_a_pass_task_is_dropped() {
    clear_env();
    let id = "hold-aborted-14094";
    let (park, reached, _release) = gate();
    let embedder = GateEmbedder {
        batch: Mutex::new(Some(park)),
        ..Default::default()
    };
    let (state, handle, _dirs) = embedding_state(id, 3, embedder).await;
    let task = tokio::spawn(wait_for_turn(push_job(handle, progress(), 3)));
    bounded("the pass reaches the embedder", reached)
        .await
        .expect("signal");
    task.abort();
    let ended = bounded("the aborted task ends", task).await;
    assert!(ended.expect_err("aborted").is_cancelled());
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 3, panic: an embedder that panics unwinds the job, and the
/// index is released. Holds before the fix too.
#[tokio::test]
#[serial_test::serial]
async fn protection_ends_when_a_pass_panics() {
    clear_env();
    let id = "hold-panicked-14094";
    let embedder = GateEmbedder {
        outcome: Outcome::Panic,
        ..Default::default()
    };
    let (state, handle, _dirs) = embedding_state(id, 3, embedder).await;
    let task = tokio::spawn(wait_for_turn(push_job(handle, progress(), 3)));
    let ended = bounded("the panicking task ends", task).await;
    assert!(ended.expect_err("panicked").is_panic());
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 5: between a reindex publishing `Complete` and queueing its
/// embed pass, the index is still held.
///
/// What: the root has a `Cargo.toml`, so `finish_reindex` embeds a context
/// summary in that gap; the embedder parks that one call.
/// Fails before the fix: the progress read `Complete` and nothing was queued.
#[tokio::test]
#[serial_test::serial]
async fn an_index_is_held_between_reindex_complete_and_its_queued_pass() {
    clear_env();
    let id = "hold-finish-gap-14094";
    let root = tempfile::tempdir().expect("root");
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"gap\"\ndescription = \"finish gap\"\n",
    )
    .expect("manifest");
    std::fs::write(root.path().join("lib.rs"), "pub fn gap() -> u32 { 1 }\n").expect("source");
    let (park, reached, release) = gate();
    let embedder: Arc<dyn Embedder> = Arc::new(GateEmbedder {
        single: Mutex::new(Some(park)),
        ..Default::default()
    });
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let indexer = CodeIndexer::new(id, root.path()).with_components(embedder, store);
    let _data = isolate(&[idle_entry(id, root.path())]);
    let state = state_with(&[]);
    let handle = state.registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        root.path().to_path_buf(),
    ));
    let run = progress();
    state
        .reindex_progress
        .insert(IndexId::new(id), Arc::clone(&run));
    let reindex = spawn_reindex_awaitable(Arc::clone(&handle), Arc::clone(&run), false);
    bounded("the context embed starts", reached)
        .await
        .expect("signal");
    assert_eq!(
        run.status.load(),
        ReindexStatus::Complete,
        "premise: the reindex already reports Complete"
    );

    tick(&state).await;
    let kept = resident(&state, id);
    let _ = release.send(());
    bounded("the reindex task ends", reindex)
        .await
        .expect("reindex task");
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(kept, "no gap between Complete and the queued pass");
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// Brief test 9: a reindex with no `reindex_progress` entry (the boot
/// reconcile) shows only as the per-index permit. A component catch-up shows
/// the same way.
///
/// Fails before the fix: every unload path read the progress map alone.
#[tokio::test]
#[serial_test::serial]
async fn an_unregistered_reindex_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-permit-14094";
    let entries = [entry(id, Some(QUERIED_AT), None)];
    let _data = isolate(&entries);
    let state = state_with(&entries);
    let permit = index_semaphore(&IndexId::new(id))
        .acquire_owned()
        .await
        .expect("the per-index semaphore is never closed");
    assert!(state.reindex_progress.is_empty(), "premise: not registered");

    tick(&state).await;
    assert!(
        resident(&state, id),
        "an index whose permit is held must not be unloaded"
    );
    drop(permit);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// A reindex waiting for its permits holds only its claim.
///
/// Fails before the fix: a claimed, not yet running reindex showed nowhere.
#[tokio::test]
#[serial_test::serial]
async fn a_claimed_reindex_waiting_for_its_permit_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-claim-14094";
    let entries = [entry(id, Some(QUERIED_AT), None)];
    let _data = isolate(&entries);
    let state = state_with(&entries);
    let claim = crate::service::reindex::try_claim_reindex(&IndexId::new(id), "test", false)
        .expect("unclaimed index");

    tick(&state).await;
    assert!(resident(&state, id), "a claimed reindex holds its index");
    drop(claim);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}

/// `PATCH {"vector": true}` re-arm: the handler drops its permit before the
/// pass is queued, and the queueing waits on the indexer lock. The index is
/// held across that wait.
///
/// Fails before the fix: the tick went on to the pre-park save, which waits
/// on the same lock, so it times out here.
#[tokio::test]
#[serial_test::serial]
async fn a_semantic_rearm_waiting_to_queue_blocks_query_idle_eviction() {
    clear_env();
    let id = "hold-rearm-14094";
    let entries = [entry(id, Some(QUERIED_AT), None)];
    let _data = isolate(&entries);
    let state = state_with(&entries);
    let handle = state.registry.get(&IndexId::new(id)).expect("resident");
    let writer = handle.indexer.write().await;
    let rearm = tokio::spawn(super::components::spawn_semantic_rearm(Arc::clone(&handle)));
    // Current-thread runtime: one yield runs the re-arm up to the lock.
    tokio::task::yield_now().await;

    tick(&state).await;
    assert!(resident(&state, id), "a re-arm in progress holds its index");
    drop(writer);
    bounded("the re-arm queues its pass", rearm)
        .await
        .expect("re-arm task");
    wait_for_stage(&handle, StageStatus::Ready).await;
    drop(handle);
    assert_next_tick_unloads(&state, id).await;
    clear_env();
}
