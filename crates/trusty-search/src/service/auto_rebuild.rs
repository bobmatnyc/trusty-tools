//! The daemon-wide automatic rebuild of embedder-mismatched indexes (#10664 D3b).
//!
//! Why: owner ruling D3b — "Stop vector search, rebuild automatically." An
//! index whose stamp names another model or dimension is vector-blocked at
//! load (`CodeIndexer::vector_gate`) and its rebuild starts by itself.
//! What: one [`AutoRebuildQueue`], deduplicated by index id, drained by one
//! worker, so at most one automatic rebuild runs. An entry waits while another
//! reindex of the index holds its claim or its permit, and while the index is
//! evicted; a parked index is dropped (its next load queues it again). The
//! worker starts after warm boot ([`spawn_worker`]). Each attempt runs the
//! forced reindex through `reindex::auto_launch`; the lane re-enables only when
//! the run completed, the stamp matches, and the running embedder still equals
//! the one captured at the attempt's start. Three failed attempts, with
//! backoff, leave the index text-only as `rebuild_failed`.
//! Test: `core::indexer::tests::auto_rebuild_10664`.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::core::embedder_identity::{EmbedderIdentity, IdentityCheck};
use crate::core::indexer::vector_gate::RebuildState;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::reindex::auto_launch::{run_force_rebuild, LaunchMaps, LaunchOutcome};
use crate::service::reindex::ReindexStatus;
use crate::service::SearchAppState;

/// A boxed, sendable future, the return type of [`RebuildHost::launch`].
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What the worker needs from the daemon: find a resident index, run a rebuild.
///
/// Why: the daemon answers from its registry and progress maps; a test answers
/// from its own handles and can count or fail launches.
pub trait RebuildHost: Send + Sync + 'static {
    /// The resident handle for `id`; `None` when parked, unloaded or not yet registered.
    fn resolve(&self, id: &IndexId) -> Option<Arc<IndexHandle>>;
    /// Run one forced rebuild of `handle` to its end.
    fn launch(&self, handle: Arc<IndexHandle>) -> BoxFuture<LaunchOutcome>;
}

/// Attempt and wait bounds.
#[derive(Debug, Clone, Copy)]
pub struct RebuildConfig {
    /// Attempts before `rebuild_failed`.
    pub max_attempts: u32,
    /// Backoff after attempt `n` is `backoff_base * 2^(n-1)`.
    pub backoff_base: Duration,
    /// Re-check interval while every queued entry is waiting.
    pub poll: Duration,
    /// How long an entry may stay unresolvable before it is dropped.
    pub missing_grace: Duration,
}

impl Default for RebuildConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            backoff_base: Duration::from_secs(60),
            poll: Duration::from_secs(5),
            missing_grace: Duration::from_secs(120),
        }
    }
}

struct Pending {
    id: IndexId,
    missing_since: Option<Instant>,
    resume: Option<Resume>,
}

/// A retry after a failed attempt (#10664).
///
/// What: the next attempt number and the handle the failed attempt ran on. The
/// `Weak` keeps a deleted index's memory free while the entry waits.
struct Resume {
    attempt: u32,
    handle: Weak<IndexHandle>,
}

impl Pending {
    fn fresh(id: IndexId) -> Self {
        Self {
            id,
            missing_since: None,
            resume: None,
        }
    }
}

#[derive(Default)]
struct QueueState {
    pending: VecDeque<Pending>,
    running: Option<IndexId>,
}

/// The queue and its single worker's state.
pub struct AutoRebuildQueue {
    cfg: RebuildConfig,
    state: Mutex<QueueState>,
    wake: Notify,
    worker_started: AtomicBool,
}

enum Readiness {
    Ready(Arc<IndexHandle>),
    Wait,
    Missing,
    Drop,
}

impl AutoRebuildQueue {
    /// An empty queue with `cfg`.
    pub fn new(cfg: RebuildConfig) -> Self {
        Self {
            cfg,
            state: Mutex::new(QueueState::default()),
            wake: Notify::new(),
            worker_started: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queue `id`; `false` when it is already queued or rebuilding.
    pub fn enqueue(&self, id: IndexId) -> bool {
        let mut st = self.lock();
        if st.running.as_ref() == Some(&id) || st.pending.iter().any(|p| p.id == id) {
            return false;
        }
        st.pending.push_back(Pending::fresh(id));
        drop(st);
        self.wake.notify_one();
        true
    }

    /// Whether `id` is queued (not running).
    pub fn is_queued(&self, id: &IndexId) -> bool {
        self.lock().pending.iter().any(|p| &p.id == id)
    }

    /// The index the worker is rebuilding now, if any.
    pub fn running(&self) -> Option<IndexId> {
        self.lock().running.clone()
    }

    /// Drain the queue forever, one rebuild at a time.
    ///
    /// Test: `two_mismatched_indexes_rebuild_one_at_a_time_and_a_repeat_is_deduplicated`.
    pub async fn run(self: Arc<Self>, host: Arc<dyn RebuildHost>) {
        loop {
            let (id, handle, attempt) = self.next_ready(&*host).await;
            self.rebuild(&*host, &id, handle, attempt).await;
            let mut st = self.lock();
            if st.running.as_ref() == Some(&id) {
                st.running = None;
            }
        }
    }

    /// The next entry that can run now, its handle and its attempt number.
    ///
    /// What: a retry runs the same readiness as attempt 1 (#10664). A retry
    /// whose index now resolves to another handle (a reload) drops its
    /// attempt count and starts at 1 on the new handle, which is the entry the
    /// reload's own enqueue would have made; a deleted or parked index leaves
    /// the queue after `missing_grace`.
    /// Test: `a_retry_does_not_run_after_the_index_is_deleted_during_backoff`,
    /// `a_retry_after_a_reload_starts_over_on_the_new_handle`.
    async fn next_ready(&self, host: &dyn RebuildHost) -> (IndexId, Arc<IndexHandle>, u32) {
        loop {
            let notified = self.wake.notified();
            let ids: Vec<IndexId> = self.lock().pending.iter().map(|p| p.id.clone()).collect();
            for id in ids {
                let readiness = readiness(host, &id).await;
                let mut st = self.lock();
                let Some(pos) = st.pending.iter().position(|p| p.id == id) else {
                    continue;
                };
                match readiness {
                    Readiness::Ready(handle) => {
                        let resume = st.pending.remove(pos).and_then(|p| p.resume);
                        // #10664: a retry continues only on the handle it failed on.
                        let attempt = match resume {
                            Some(r) if same_handle(&r.handle, &handle) => r.attempt,
                            _ => 1,
                        };
                        st.running = Some(id.clone());
                        return (id, handle, attempt);
                    }
                    Readiness::Drop => {
                        st.pending.remove(pos);
                    }
                    Readiness::Wait => st.pending[pos].missing_since = None,
                    Readiness::Missing => {
                        let since = *st.pending[pos]
                            .missing_since
                            .get_or_insert_with(Instant::now);
                        // #10664: a parked index is never woken to rebuild; its next load requeues it.
                        if since.elapsed() >= self.cfg.missing_grace {
                            st.pending.remove(pos);
                        }
                    }
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(self.cfg.poll) => {}
            }
        }
    }

    /// Run attempt `attempt` on `handle`; a failure before the last attempt
    /// backs off and requeues the retry at the front.
    async fn rebuild(
        &self,
        host: &dyn RebuildHost,
        id: &IndexId,
        handle: Arc<IndexHandle>,
        attempt: u32,
    ) {
        let gate = Arc::clone(&handle.indexer.read().await.vector_gate);
        gate.set_state(RebuildState::Running { attempt });
        // #10664: captured at the start, checked at the finish.
        let start = handle.indexer.read().await.active_embedder_identity();
        let reason = match host.launch(Arc::clone(&handle)).await {
            LaunchOutcome::Busy => {
                // A user or hook run took the index first; wait for it again.
                gate.set_state(RebuildState::WaitingForIndex);
                let mut st = self.lock();
                st.running = None;
                st.pending.push_back(Pending::fresh(id.clone()));
                return;
            }
            LaunchOutcome::Finished(ReindexStatus::Complete) => {
                match verify(&handle, start.as_ref()).await {
                    Ok(()) => {
                        gate.unblock();
                        tracing::info!(index_id = %id.0, "auto-rebuild: vector lane re-enabled (#10664)");
                        return;
                    }
                    Err(reason) => reason,
                }
            }
            LaunchOutcome::Finished(status) => format!("the rebuild ended {status:?}"),
            LaunchOutcome::Refused(reason) => reason,
        };
        tracing::warn!(index_id = %id.0, attempt, "auto-rebuild: attempt failed: {reason} (#10664)");
        if attempt < self.cfg.max_attempts {
            gate.set_state(RebuildState::Backoff { attempt });
            tokio::time::sleep(self.cfg.backoff_base * 2u32.saturating_pow(attempt - 1)).await;
            // #10664: the index can be deleted, parked, evicted or reloaded during
            // the backoff, so the retry re-resolves the id and re-runs readiness.
            self.lock().pending.push_front(Pending {
                id: id.clone(),
                missing_since: None,
                resume: Some(Resume {
                    attempt: attempt + 1,
                    handle: Arc::downgrade(&handle),
                }),
            });
            return;
        }
        gate.set_state(RebuildState::Failed {
            attempts: self.cfg.max_attempts,
        });
        tracing::error!(
            index_id = %id.0,
            "auto-rebuild: {} attempts failed; the index stays text-only (rebuild_failed, #10664)",
            self.cfg.max_attempts
        );
    }
}

/// Whether the queued `id` can rebuild now, must wait, or leaves the queue.
async fn readiness(host: &dyn RebuildHost, id: &IndexId) -> Readiness {
    let Some(handle) = host.resolve(id) else {
        return Readiness::Missing;
    };
    let indexer = handle.indexer.read().await;
    let gate = Arc::clone(&indexer.vector_gate);
    let failed = matches!(
        gate.snapshot().map(|b| b.state),
        Some(RebuildState::Failed { .. })
    );
    if !gate.is_blocked() || failed {
        return Readiness::Drop;
    }
    // #10664: never pre-empt a running or leased reindex of this index.
    if reindex_claimed(id) || crate::service::reindex::index_task_in_flight(id) {
        gate.set_state(RebuildState::WaitingForIndex);
        return Readiness::Wait;
    }
    // #10664: an evicted index is not woken to rebuild; a query wakes it.
    if indexer.corpus_evicted() {
        gate.set_state(RebuildState::WaitingForWake);
        return Readiness::Wait;
    }
    drop(indexer);
    Readiness::Ready(handle)
}

/// `true` when `now` is the live handle the retry's attempt failed on.
fn same_handle(then: &Weak<IndexHandle>, now: &Arc<IndexHandle>) -> bool {
    then.upgrade().is_some_and(|then| Arc::ptr_eq(&then, now))
}

/// `true` while another reindex holds `id`'s claim; a poisoned slot is busy.
fn reindex_claimed(id: &IndexId) -> bool {
    crate::service::reindex::claim_slot(id)
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(true)
}

/// A completed run re-enables the lane only on a stamp equal to the identity
/// captured at its start and to the embedder running now.
async fn verify(handle: &IndexHandle, start: Option<&EmbedderIdentity>) -> Result<(), String> {
    let indexer = handle.indexer.read().await;
    let check = indexer.embedder_identity_check().await;
    let now = indexer.active_embedder_identity();
    match (&check, start) {
        (IdentityCheck::Match(stamped), Some(start))
            if stamped == start && now.as_ref() == Some(start) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "after the rebuild the stamp check is '{}' (start {start:?}, now {now:?})",
            check.status()
        )),
    }
}

/// The daemon's one queue.
pub fn global() -> &'static Arc<AutoRebuildQueue> {
    static GLOBAL: OnceLock<Arc<AutoRebuildQueue>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(AutoRebuildQueue::new(RebuildConfig::default())))
}

/// Queue `id` on the daemon's queue (called by the loader on a blocking mismatch).
pub fn enqueue(id: &IndexId) {
    if global().enqueue(id.clone()) {
        tracing::info!(index_id = %id.0, "auto-rebuild: queued (#10664)");
    }
}

struct StateHost(SearchAppState);

impl RebuildHost for StateHost {
    fn resolve(&self, id: &IndexId) -> Option<Arc<IndexHandle>> {
        self.0.registry.get(id)
    }

    fn launch(&self, handle: Arc<IndexHandle>) -> BoxFuture<LaunchOutcome> {
        let maps = LaunchMaps {
            progress: Some(Arc::clone(&self.0.reindex_progress)),
            aborted: Some(Arc::clone(&self.0.last_reindex_aborted_at)),
            embedderd_pid: Some(Arc::clone(&self.0.embedderd_pid_slot)),
        };
        Box::pin(run_force_rebuild(handle, maps))
    }
}

/// Start the daemon's one worker; called once warm boot has finished.
///
/// What: a second call is a no-op, so there is never a second worker.
pub fn spawn_worker(state: SearchAppState) {
    let queue = Arc::clone(global());
    if queue.worker_started.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(queue.run(Arc::new(StateHost(state))));
}
