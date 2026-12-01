//! #9487 AC4: a time budget and a fail-closed breaker on HNSW operations.
//!
//! Why: a stuck HNSW operation — a graph lock never released, an insert that
//! never returns — blocked its caller forever, and every caller queued behind
//! it. #9487's deadlock is fixed; AC4 asks that the next such defect cost one
//! palace's vector store a typed error instead of wedging the palace for good.
//! What: `upsert` and `search` take the insert gate and the graph lock through
//! `HnswStore::bounded_gate` / `HnswStore::bounded_graph`, each bounded by
//! the store's budget (`TRUSTY_HNSW_OP_BUDGET_SECS`, default twice the redb
//! write-transaction deadline). The vector layer runs its blocking work
//! through [`HnswStore::run_bounded`], whose spawned watcher runs the budget
//! clock even after the caller is dropped, trips the store's [`OpBreaker`],
//! and counts each overrun once. #9728: an operation that reports progress
//! through [`OpProgress`] (a group write, one tick per indexed point) is
//! abandoned only after a whole budget passes with no tick, so a long legal
//! group completes while a stall still trips within one budget.
//! From then on every bounded operation returns [`OpBudgetError::Wedged`]
//! without spawning a thread or waiting on a lock. The breaker never resets:
//! it lives on the `HnswStore`, so it clears only when the palace is reopened
//! (a new store) or the process restarts. [`abandoned_ops_in_flight`] counts,
//! process-wide, abandoned operations still running, so health can see them
//! after their palace is evicted.
//! Test: `an_upsert_behind_a_parked_graph_lock_exceeds_its_budget`,
//! `a_tripped_store_refuses_the_next_call_without_spawning`,
//! `a_dropped_caller_still_trips_the_breaker_at_the_budget`,
//! `a_legal_group_slower_than_the_budget_completes_without_tripping`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hnsw_rs::prelude::{DistCosine, Hnsw};
use parking_lot::{MutexGuard, RwLockReadGuard, RwLockWriteGuard};
use thiserror::Error;
use tokio::sync::oneshot;

use super::{HnswStore, HnswStoreError, Result};
use crate::engine::timeouts::write_txn_deadline;

/// Environment variable overriding [`default_op_budget`], in whole seconds.
pub(crate) const OP_BUDGET_ENV: &str = "TRUSTY_HNSW_OP_BUDGET_SECS";

/// The default budget is this many redb write-transaction deadlines (#9487).
///
/// Why: an upsert's `begin_write` can legitimately wait out one deadlined
/// transaction (an unalias, a compaction) before its own runs; a budget equal
/// to that deadline would trip the sticky breaker on a healthy store.
pub(crate) const OP_BUDGET_TXN_DEADLINES: u32 = 2;

/// Why an HNSW operation was refused (#9487).
///
/// Why: a caller has to tell "this palace's vector store is stuck" apart from
/// an ordinary redb or encoding failure, so a remember can fail closed and the
/// health surface can name the palace.
/// What: carried by [`HnswStoreError::OpBudget`]; recover it from any error
/// chain with [`op_budget_error`].
/// Test: `an_upsert_behind_a_parked_graph_lock_exceeds_its_budget`,
/// `a_tripped_store_refuses_the_next_call_without_spawning`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum OpBudgetError {
    /// The operation did not finish inside its budget; the breaker is now tripped.
    #[error(
        "hnsw {op} on palace '{palace}' exceeded its {budget:?} budget \
         (TRUSTY_HNSW_OP_BUDGET_SECS); this vector store now refuses every \
         operation until the palace is reopened or the daemon restarts"
    )]
    #[non_exhaustive]
    BudgetExceeded {
        op: &'static str,
        palace: String,
        budget: Duration,
    },
    /// The breaker was already tripped; the operation was not attempted.
    #[error(
        "hnsw vector store for palace '{palace}' is wedged: an earlier operation \
         exceeded its budget; reopen the palace or restart the daemon"
    )]
    #[non_exhaustive]
    Wedged { palace: String },
}

/// Find the [`OpBudgetError`] inside an error chain, if one caused it.
///
/// Why: the vector layer and the remember pipeline wrap store errors in
/// context, so callers need one place that sees through it.
/// What: walks `err` and its sources, and returns the first `OpBudget`
/// payload of a [`HnswStoreError`] or a bare [`OpBudgetError`]. #9278 T2:
/// the API no longer names `anyhow`; pass an `anyhow::Error` as `&*err`.
/// #9278 T3c-1: also inside an `EngineError::Hnsw`.
/// Test: `a_remember_whose_vector_step_exceeds_its_budget_commits_nothing`,
/// `a_hung_closure_exceeds_the_join_budget_without_any_lock`.
pub fn op_budget_error<'a>(
    err: &'a (dyn std::error::Error + 'static),
) -> Option<&'a OpBudgetError> {
    use crate::engine::EngineError;
    std::iter::successors(Some(err), |e| e.source()).find_map(|e| {
        let hnsw = match e.downcast_ref::<EngineError>() {
            Some(EngineError::Hnsw(h)) => Some(h),
            _ => e.downcast_ref::<HnswStoreError>(),
        };
        match hnsw {
            Some(HnswStoreError::OpBudget(b)) => Some(b),
            Some(_) => None,
            None => e.downcast_ref::<OpBudgetError>(),
        }
    })
}

/// The default budget for a given redb write-transaction deadline (#9487).
/// Test: `the_default_budget_outlasts_the_write_txn_deadline`.
pub(crate) fn op_budget_for_txn_deadline(txn_deadline: Duration) -> Duration {
    txn_deadline.saturating_mul(OP_BUDGET_TXN_DEADLINES)
}

/// Budget for one HNSW operation when [`OP_BUDGET_ENV`] is unset or malformed:
/// [`OP_BUDGET_TXN_DEADLINES`] times the live `write_txn_deadline` (#9487).
pub(crate) fn default_op_budget() -> Duration {
    op_budget_for_txn_deadline(write_txn_deadline())
}

/// Parse a raw [`OP_BUDGET_ENV`] value; a malformed or zero value warns and
/// yields `default`.
/// Test: `a_malformed_budget_falls_back_to_the_default`.
pub(super) fn budget_from(raw: Option<&str>, default: Duration) -> Duration {
    let Some(raw) = raw else {
        return default;
    };
    match raw.trim().parse::<u64>() {
        Ok(secs) if secs > 0 => Duration::from_secs(secs),
        _ => {
            tracing::warn!(
                value = raw,
                default_secs = default.as_secs(),
                "#9487: {OP_BUDGET_ENV} is not a positive whole number of seconds; \
                 using the default"
            );
            default
        }
    }
}

/// The process-wide budget, read from the environment once.
fn configured_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        budget_from(
            std::env::var(OP_BUDGET_ENV).ok().as_deref(),
            default_op_budget(),
        )
    })
}

/// Abandoned HNSW operations whose blocking task has not finished yet.
static ABANDONED_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

/// Abandoned HNSW operations still running, across every store in the process.
///
/// Why (#9487): a detached operation holds an `Arc<HnswStore>`, not the
/// palace handle, so idle eviction can drop a tripped palace from the cache
/// while its stuck operation still holds a thread and a lock.
/// What: rises when the watcher abandons an operation at its budget, and
/// falls when that operation's blocking task finally returns.
/// Test: `a_dropped_caller_still_trips_the_breaker_at_the_budget`;
/// trusty-memory's `health_stays_not_ok_after_a_palace_with_an_abandoned_op_is_evicted`.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) fn abandoned_ops_in_flight() -> u64 {
    ABANDONED_IN_FLIGHT.load(Ordering::Acquire)
}

/// The task is still running.
const RUNNING: u8 = 0;
/// The task returned before the watcher gave up on it.
const DONE: u8 = 1;
/// The watcher gave up on the task at the budget.
const ABANDONED: u8 = 2;

/// One bounded operation, shared by its blocking task and its watcher.
///
/// Why (#9487 F2): the join bound and an inner lock bound can both fire for
/// one operation; the breaker must count it once and the gauge must fall
/// exactly when the task ends.
/// What: `state` leaves `RUNNING` once: to `DONE` when the task returns
/// first, to `ABANDONED` when the watcher's budget fires first. Whoever moves
/// it counts an overrun — the watcher for a hung task, the task for an inner
/// lock bound's `BudgetExceeded` — so each overrun counts once. The inner
/// bounds themselves never count.
/// #9728: `progress_ms` is the time of the last progress tick, in ms since
/// `started`; the watcher's deadline is that tick plus one budget.
struct OpSlot {
    state: AtomicU8,
    breaker: Arc<OpBreaker>,
    palace: Arc<str>,
    op: &'static str,
    // #10335: tokio's clock, the one the watcher's timer runs on. It is the
    // system clock unless a test pauses it, so the progress tests can step time.
    started: tokio::time::Instant,
    progress_ms: AtomicU64,
}

/// A bounded operation's progress signal to its watcher (#9728).
///
/// Why: a group write indexes thousands of points one after another; a wall
/// clock over the whole call trips the sticky breaker on legal slow work.
/// What: [`OpProgress::advance`] records "now" on the operation's slot, which
/// pushes the watcher's deadline to one budget past it. The default handle
/// is attached to no slot and does nothing, for callers with no watcher.
/// Test: `a_legal_group_slower_than_the_budget_completes_without_tripping`,
/// `a_stall_inside_a_large_group_trips_one_budget_after_the_stall`.
#[derive(Clone, Default)]
pub(crate) struct OpProgress(Option<Arc<OpSlot>>);

impl OpProgress {
    /// Record that the operation finished one unit of work just now.
    pub(crate) fn advance(&self) {
        if let Some(slot) = &self.0 {
            let ms = u64::try_from(slot.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            slot.progress_ms.store(ms, Ordering::Release);
        }
    }
}

/// Settles the slot when the task ends, even by panic, then wakes the
/// watcher by dropping `_ended` (fields drop after `drop` runs).
struct TaskEnd {
    slot: Arc<OpSlot>,
    overrun: bool,
    _ended: oneshot::Sender<()>,
}

impl Drop for TaskEnd {
    fn drop(&mut self) {
        match self.slot.state.swap(DONE, Ordering::AcqRel) {
            ABANDONED => {
                ABANDONED_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
            }
            RUNNING if self.overrun => {
                self.slot.breaker.abandon(self.slot.op, &self.slot.palace);
            }
            _ => {}
        }
    }
}

/// Own one bounded operation's budget clock (#9487 F1, F2, F5; #9728).
///
/// Why: a clock inside the caller's future stops when that future is
/// dropped, so a stuck task was detached uncounted and health stayed ok.
/// #9728: a wall clock over a whole group write tripped on legal slow work,
/// so the clock measures time since the last progress tick instead.
/// What: waits for the task to end until one budget past the slot's last
/// progress tick (its start, for an operation that never ticks). A tick in
/// the meantime moves the deadline and the wait resumes. A deadline reached
/// with no new tick is a stall: it raises the gauge, then abandons the task
/// by compare-and-swap; on a win it trips, counts and logs once, and sends
/// the caller its verdict. The gauge rises before the swap, so the task's
/// decrement never runs ahead of it.
/// Test: `a_dropped_caller_still_trips_the_breaker_at_the_budget`,
/// `a_hung_closure_exceeds_the_join_budget_without_any_lock`,
/// `a_legal_group_slower_than_the_budget_completes_without_tripping`,
/// `a_stall_inside_a_large_group_trips_one_budget_after_the_stall`,
/// `a_dropped_caller_of_a_slow_group_leaves_every_chunk_indexed`.
async fn watch_op(
    slot: Arc<OpSlot>,
    budget: Duration,
    mut task_end: oneshot::Receiver<()>,
    verdict: oneshot::Sender<OpBudgetError>,
) {
    // #9728: trip only after a whole budget with no progress tick.
    loop {
        let last = slot.progress_ms.load(Ordering::Acquire);
        let Some(deadline) = slot
            .started
            .checked_add(Duration::from_millis(last))
            .and_then(|t| t.checked_add(budget))
        else {
            // A budget past the clock's range never fires (as `timeout` did).
            let _ = task_end.await;
            return;
        };
        if tokio::time::timeout_at(deadline, &mut task_end)
            .await
            .is_ok()
        {
            return;
        }
        if slot.progress_ms.load(Ordering::Acquire) == last {
            break;
        }
    }
    ABANDONED_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let won = slot
        .state
        .compare_exchange(RUNNING, ABANDONED, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    if won {
        let _ = verdict.send(slot.breaker.abandon(slot.op, &slot.palace));
    } else {
        // The task ended as the budget fired; it settled the count.
        ABANDONED_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Per-store budget, breaker and counters (#9487).
///
/// Why: one wedged store must not hold threads or locks for every later call,
/// and an operator needs to see that it happened and how much work it left
/// half-done.
/// What: `tripped` is sticky; an inner lock bound or the watcher sets it.
/// `abandoned_ops` counts operations given up on at the budget, once each;
/// only the [`HnswStore::run_bounded`] machinery counts, when it settles an
/// operation, never an inner bound. A vector one of them writes later is an orphan left for
/// `compact_orphans`. `spawned_ops`
/// counts blocking tasks started by `run_bounded`, so a test can prove a
/// refused call spawned none.
/// Test: `a_tripped_store_refuses_the_next_call_without_spawning`,
/// `a_hung_closure_exceeds_the_join_budget_without_any_lock`.
#[derive(Debug)]
pub struct OpBreaker {
    budget_ms: AtomicU64,
    tripped: AtomicBool,
    abandoned: AtomicU64,
    spawned: AtomicU64,
}

impl OpBreaker {
    /// A closed breaker with the process-wide budget.
    pub(super) fn from_env() -> Self {
        let budget_ms = u64::try_from(configured_budget().as_millis()).unwrap_or(u64::MAX);
        Self {
            budget_ms: AtomicU64::new(budget_ms),
            tripped: AtomicBool::new(false),
            abandoned: AtomicU64::new(0),
            spawned: AtomicU64::new(0),
        }
    }

    /// The budget each bounded operation on this store gets.
    pub(crate) fn budget(&self) -> Duration {
        Duration::from_millis(self.budget_ms.load(Ordering::Relaxed))
    }

    /// True once any operation on this store exceeded its budget.
    pub(crate) fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }

    /// Operations abandoned at the budget since this store opened.
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(crate) fn abandoned_ops(&self) -> u64 {
        self.abandoned.load(Ordering::Relaxed)
    }

    /// Blocking tasks [`HnswStore::run_bounded`] has spawned on this store.
    #[cfg(test)]
    pub(crate) fn spawned_ops(&self) -> u64 {
        self.spawned.load(Ordering::Relaxed)
    }

    /// Shrink the budget so a test can reach it in milliseconds.
    #[cfg(any(test, feature = "embedder-test-support"))]
    pub fn set_budget_for_test(&self, budget: Duration) {
        let ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX);
        self.budget_ms.store(ms, Ordering::Relaxed);
    }

    /// Trip the breaker without a stuck operation, for consumers' tests.
    #[cfg(any(test, feature = "embedder-test-support"))]
    pub fn trip_for_test(&self) {
        self.tripped.store(true, Ordering::Release);
    }

    /// Refuse with `Wedged` when tripped; never waits.
    fn check(&self, palace: &str) -> std::result::Result<(), OpBudgetError> {
        if self.is_tripped() {
            return Err(OpBudgetError::Wedged {
                palace: palace.to_string(),
            });
        }
        Ok(())
    }

    /// Trip the breaker and name the overrun; counts nothing (#9487 F2).
    fn exceeded(&self, op: &'static str, palace: &str) -> OpBudgetError {
        self.tripped.store(true, Ordering::Release);
        OpBudgetError::BudgetExceeded {
            op,
            palace: palace.to_string(),
            budget: self.budget(),
        }
    }

    /// Count the abandoned operation, trip, and log it. Called only by the
    /// party that settles an `OpSlot` as overrun, so once per operation.
    ///
    /// Why (#10707): a reader that sees `is_tripped()` must also see the count.
    /// What: the count is sequenced before the Release store of `tripped`, so
    /// an Acquire load that reads `true` happens-after the increment, and any
    /// later `abandoned_ops()` load reads at least that value.
    /// Test: `a_reader_that_sees_the_breaker_tripped_also_sees_the_abandoned_count`,
    /// `a_dropped_caller_still_trips_the_breaker_at_the_budget`.
    fn abandon(&self, op: &'static str, palace: &str) -> OpBudgetError {
        // #10707: count before tripping; the reverse order let a waiter on
        // `is_tripped()` read `abandoned_ops() == 0`.
        let abandoned = self.abandoned.fetch_add(1, Ordering::Relaxed) + 1;
        #[cfg(test)]
        tests::record_abandon_midpoint(self);
        let err = self.exceeded(op, palace);
        tracing::error!(
            palace,
            op,
            budget_ms = self.budget().as_millis(),
            abandoned_ops = abandoned,
            "#9487: hnsw operation exceeded its budget; the vector store is now \
             wedged and refuses every operation until the palace is reopened"
        );
        err
    }
}

impl HnswStore {
    /// This store's budget, breaker and counters (#9487).
    pub(crate) fn op_breaker(&self) -> &OpBreaker {
        &self.breaker
    }

    /// `Wedged` once the breaker has tripped (#9728).
    ///
    /// Why: a tripped group's rows are committed but its tail never reached
    /// the graph, so a read of the redb rows alone would call it complete.
    /// Test: `a_stalled_group_trips_for_good_and_is_never_counted_complete`.
    pub(crate) fn refuse_if_tripped(&self) -> Result<()> {
        self.breaker
            .check(&self.palace)
            .map_err(HnswStoreError::from)
    }

    /// Take the insert gate within the budget, or trip the breaker (#9487).
    pub(super) fn bounded_gate(&self, op: &'static str) -> Result<MutexGuard<'_, ()>> {
        self.breaker.check(&self.palace)?;
        self.insert_gate
            .try_lock_for(self.breaker.budget())
            .ok_or_else(|| self.breaker.exceeded(op, &self.palace).into())
    }

    /// Take a shared graph guard within the budget, or trip the breaker (#9487).
    pub(super) fn bounded_graph(
        &self,
        op: &'static str,
    ) -> Result<RwLockReadGuard<'_, Hnsw<'static, f32, DistCosine>>> {
        self.breaker.check(&self.palace)?;
        self.index
            .try_read_for(self.breaker.budget())
            .ok_or_else(|| self.breaker.exceeded(op, &self.palace).into())
    }

    /// Take the exclusive graph guard within the budget, or trip the breaker.
    ///
    /// Why (#12271): the identity rebuild swaps the whole graph; an unbounded
    /// write lock behind a wedged reader held the rebuild permit forever.
    /// Test: `a_rebuild_behind_a_parked_insert_gate_fails_within_the_budget`.
    pub(super) fn bounded_graph_mut(
        &self,
        op: &'static str,
    ) -> Result<RwLockWriteGuard<'_, Hnsw<'static, f32, DistCosine>>> {
        self.breaker.check(&self.palace)?;
        self.index
            .try_write_for(self.breaker.budget())
            .ok_or_else(|| self.breaker.exceeded(op, &self.palace).into())
    }

    /// Run `work` on the blocking pool, bounded by the budget (#9487).
    ///
    /// [`Self::run_bounded_progress`] with a closure that never reports
    /// progress, so the whole call must finish within one budget.
    /// Test: `an_upsert_behind_a_parked_graph_lock_exceeds_its_budget`,
    /// `a_tripped_store_refuses_the_next_call_without_spawning`,
    /// `a_dropped_caller_still_trips_the_breaker_at_the_budget`,
    /// `a_hung_closure_exceeds_the_join_budget_without_any_lock`.
    pub async fn run_bounded<T, F>(&self, op: &'static str, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        // #9278 T2: typed at the public edge; the internal runner stays anyhow.
        self.run_bounded_progress(op, move |_| Ok(work()?))
            .await
            .map_err(HnswStoreError::from_internal)
    }

    /// Run `work` on the blocking pool under a stall watchdog (#9487, #9728).
    ///
    /// Why: a `spawn_blocking` task cannot be cancelled, so an unbounded join
    /// hands a stuck operation's wait to every async caller. The budget clock
    /// must outlive the caller: an HTTP client that disconnects, or the
    /// remember pipeline ceiling, drops the caller's future early.
    /// What: a tripped store returns `Wedged` before spawning anything.
    /// Otherwise counts the spawn, runs `work`, and spawns `watch_op`, which
    /// owns the budget clock and the count whether or not the caller still
    /// waits. The task replies to the caller directly (no scheduler hop, so a
    /// `block_on` caller on a current-thread runtime still completes); the
    /// caller returns that reply or the watcher's `BudgetExceeded` verdict.
    /// #9728: `work` gets an [`OpProgress`] for the slot; each
    /// [`OpProgress::advance`] restarts the budget, so the watcher abandons
    /// the task only after one budget with no progress.
    /// Test: `a_legal_group_slower_than_the_budget_completes_without_tripping`,
    /// `a_stall_inside_a_large_group_trips_one_budget_after_the_stall`,
    /// `a_dropped_caller_of_a_slow_group_leaves_every_chunk_indexed`.
    pub(crate) async fn run_bounded_progress<T, F>(
        &self,
        op: &'static str,
        work: F,
    ) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(OpProgress) -> anyhow::Result<T> + Send + 'static,
    {
        self.breaker
            .check(&self.palace)
            .map_err(HnswStoreError::from)?;
        self.breaker.spawned.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(OpSlot {
            state: AtomicU8::new(RUNNING),
            breaker: Arc::clone(&self.breaker),
            palace: Arc::clone(&self.palace),
            op,
            started: tokio::time::Instant::now(),
            progress_ms: AtomicU64::new(0),
        });
        let progress = OpProgress(Some(Arc::clone(&slot)));
        let (reply, mut outcome) = oneshot::channel();
        let (ended, task_end) = oneshot::channel();
        let (verdict_tx, verdict) = oneshot::channel();
        let mut end = TaskEnd {
            slot: Arc::clone(&slot),
            overrun: false,
            _ended: ended,
        };
        let _detached = tokio::task::spawn_blocking(move || {
            let result = work(progress);
            end.overrun = matches!(
                result.as_ref().map_err(|e| op_budget_error(&**e)),
                Err(Some(OpBudgetError::BudgetExceeded { .. }))
            );
            // Settle (and count an inner overrun) before the caller sees it.
            drop(end);
            let _ = reply.send(result);
        });
        // #9487 F1: the watcher, not the caller, owns the budget clock.
        tokio::spawn(watch_op(slot, self.breaker.budget(), task_end, verdict_tx));
        let panicked = || anyhow::anyhow!("hnsw {op} task panicked");
        tokio::select! {
            biased;
            replied = &mut outcome => replied.unwrap_or_else(|_| Err(panicked())),
            judged = verdict => match judged {
                Ok(err) => Err(HnswStoreError::from(err).into()),
                // The watcher saw the task end; its reply is already sent.
                Err(_) => outcome.await.unwrap_or_else(|_| Err(panicked())),
            },
        }
    }
}

/// Test seams that park the locks a bounded operation waits on.
#[cfg(test)]
impl HnswStore {
    /// Hold the graph lock exclusively, so every bounded graph read waits.
    pub(crate) fn park_graph_for_test(
        &self,
    ) -> parking_lot::RwLockWriteGuard<'_, Hnsw<'static, f32, DistCosine>> {
        self.index.write()
    }

    /// Hold the insert gate, so every bounded upsert waits on it.
    pub(crate) fn park_insert_gate_for_test(&self) -> MutexGuard<'_, ()> {
        self.insert_gate.lock()
    }
}

#[cfg(test)]
#[path = "op_budget_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "op_budget_progress_tests.rs"]
mod progress_tests;
