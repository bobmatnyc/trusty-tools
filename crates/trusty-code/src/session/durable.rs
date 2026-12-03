//! Durable session state in trusty-memory slot drawers (#12518, S2a).
//!
//! Why: a tm-managed tcode session must survive a daemon restart, and
//! trusty-memory is the only durable store tcode may use. Design:
//! `docs/design/tc-durable-session-design.md`, sections 2 and 3.
//! What: [`DurableStore`] owns the slot writes. A registry hook stages the
//! latest JSON for one aspect of one session ([`SlotAspect`]); staging is
//! sync and cheap, writes are coalesced per slot and land on an explicit
//! `DurableStore::flush` (mint, run start, run end) or after
//! [`COALESCE_WINDOW`] on a background drain. Each write is
//! `memory_remember` with an ADR-0028 Tier C `fact_key`
//! (`tc-session:<id>/<aspect>`), so it replaces the slot's previous drawer,
//! and a [`RETENTION_DAYS`]-day `expires_at` refreshed on every write (owner
//! decision Dyd). A failed write is logged, counted
//! ([`DurableStore::failed_writes`]) and kept pending; the drain retries it
//! on its own after `RETRY_BASE`, doubling to `RETRY_CAP`, until nothing
//! is pending. `DurableStore::shutdown_flush` makes one time-boxed attempt
//! at graceful shutdown.
//! Only sessions minted or restored under a managed id are tracked; other
//! sessions write nothing. The read side is `session::durable_restore`.
//! Test: `session::durable_tests::*`, `task::protocol::durable_tests::*`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::warn;

use crate::memory_envelope::call_tool_wrapped;
use crate::session::memory_sink::PalaceCreation;
use crate::session::model::SessionStatus;

/// Rolling retention of every state slot, refreshed per write (Dyd).
pub const RETENTION_DAYS: i64 = 30;

/// How long staged changes wait for siblings before the drain writes them.
pub const COALESCE_WINDOW: Duration = Duration::from_millis(1500);

/// First delay before the drain retries a failed write (#12518).
pub const RETRY_BASE: Duration = Duration::from_secs(1);

/// Longest delay between two retries of a failed write (#12518).
pub const RETRY_CAP: Duration = Duration::from_secs(60);

/// The ADR-0028 `<domain>` of every tcode session slot key.
const SLOT_DOMAIN: &str = "tc-session";

/// One (prompt, reply) text turn of a restored session.
pub(crate) type HistoryPair = (String, String);

/// The aspects S2a persists, one slot each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotAspect {
    /// The `Session` (task, binding, status, result, mode, workstream) plus
    /// `runs_completed`.
    Record,
    /// The current or last run: `run_id`, state, task, timestamps.
    Job,
}

impl SlotAspect {
    /// The `<aspect>` segment of the slot key and of the `tcstate:` tag.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Job => "job",
        }
    }
}

/// The slot key of `aspect` for session `id`: `tc-session:<id>/<aspect>`.
pub fn slot_key(id: &str, aspect: SlotAspect) -> String {
    format!("{SLOT_DOMAIN}:{id}/{}", aspect.as_str())
}

/// The tag every slot of session `id` carries; restore lists by it. Not
/// `session:<id>`, so `recall_session` never surfaces state drawers.
pub fn session_tag(id: &str) -> String {
    format!("tcsess:{id}")
}

/// The tag naming a slot's aspect.
pub fn aspect_tag(aspect: SlotAspect) -> String {
    format!("tcstate:{}", aspect.as_str())
}

/// Why a durable read or write did not complete.
#[derive(Debug, thiserror::Error)]
pub enum DurableError {
    /// trusty-memory did not answer, or answered with something unreadable.
    #[error("trusty-memory is unavailable: {0}")]
    Unavailable(String),
    /// trusty-memory answered but did not store the write as a slot.
    #[error("trusty-memory did not store the `{aspect}` slot: {reason}")]
    WriteRefused {
        /// The slot aspect.
        aspect: &'static str,
        /// What the daemon reported.
        reason: String,
    },
    /// A durable record exists but cannot be decoded.
    #[error("the durable record of session `{id}` is unreadable: {reason}")]
    Corrupt {
        /// The session id.
        id: String,
        /// The decode failure.
        reason: String,
    },
}

/// Where one session's slots live.
#[derive(Debug, Clone)]
pub(crate) struct DurableTarget {
    /// The project palace the turn recorder also writes into.
    pub palace: String,
    /// Whether a missing palace may be created (never for a temp root).
    pub creation: PalaceCreation,
    /// The palace is known to exist.
    pub ready: bool,
}

/// The run a session is executing, for the `/job` slot.
#[derive(Debug, Clone)]
struct JobState {
    run_id: String,
    task: String,
    started_at: DateTime<Utc>,
}

/// Per-session write state.
#[derive(Debug)]
struct Tracked {
    target: DurableTarget,
    runs_completed: u64,
    pending: BTreeMap<SlotAspect, String>,
    /// #12518: the value a running flush is writing, per slot.
    in_flight: HashMap<SlotAspect, String>,
    written: HashMap<SlotAspect, String>,
    history: Option<Vec<HistoryPair>>,
    job: Option<JobState>,
}

/// The durable slot writer a daemon's `SessionRegistry` holds.
///
/// Why: see the module docs.
/// What: thread-safe; staging takes a short std mutex, writes serialize on
/// one async lock so a coalesced older value can never land after a newer one.
/// Test: `session::durable_tests::slot_writes_are_coalesced_and_idempotent`,
/// `session::durable_tests::a_failed_slot_write_is_counted_and_kept_pending`.
#[derive(Debug)]
pub struct DurableStore {
    socket: PathBuf,
    tracked: Mutex<HashMap<String, Tracked>>,
    write_lock: tokio::sync::Mutex<()>,
    wake: Arc<Notify>,
    drain_spawned: AtomicBool,
    /// #12518: set by `shutdown_flush`; the drain stops retrying.
    closed: AtomicBool,
    failed_writes: AtomicU64,
}

impl DurableStore {
    /// A store writing to the trusty-memory daemon at `socket`.
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            tracked: Mutex::new(HashMap::new()),
            write_lock: tokio::sync::Mutex::new(()),
            wake: Arc::new(Notify::new()),
            drain_spawned: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            failed_writes: AtomicU64::new(0),
        }
    }

    /// A store on the socket the turn recorder resolves (never the live
    /// daemon from a test process, #9139).
    pub fn resolve() -> Self {
        Self::new(crate::session::memory_sink::resolve_recorder_socket())
    }

    /// TEST-COMMIT STUB (#12518 S2b): the binding a plain `session_id` is
    /// restored from. Does nothing yet; the implementation commit wires it.
    pub fn with_boot_binding(self, _binding: crate::binding::ProjectBinding) -> Self {
        self
    }

    /// The trusty-memory socket this store dials.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// How many slot writes have failed since this store was built.
    pub fn failed_writes(&self) -> u64 {
        self.failed_writes.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Tracked>> {
        self.tracked.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start writing slots for `id` (a minted or restored managed session).
    pub(crate) fn track(
        &self,
        id: &str,
        target: DurableTarget,
        runs_completed: u64,
        history: Option<Vec<HistoryPair>>,
    ) {
        self.lock().insert(
            id.to_string(),
            Tracked {
                target,
                runs_completed,
                pending: BTreeMap::new(),
                in_flight: HashMap::new(),
                written: HashMap::new(),
                history,
                job: None,
            },
        );
    }

    /// Whether `id`'s state is written to trusty-memory.
    pub(crate) fn is_tracked(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// Completed runs recorded for `id` (0 when untracked).
    pub(crate) fn runs_completed(&self, id: &str) -> u64 {
        self.lock().get(id).map_or(0, |t| t.runs_completed)
    }

    /// Take the restored text history of `id`, once.
    pub(crate) fn take_history(&self, id: &str) -> Option<Vec<HistoryPair>> {
        self.lock().get_mut(id).and_then(|t| t.history.take())
    }

    /// Stage `value` as the latest state of `aspect` for a tracked `id`.
    ///
    /// Why: registry hooks run under no async context and must not block.
    /// What: no-op for an untracked id or a value equal to what the slot
    /// will hold once any in-flight write settles (that write's value, else the
    /// last write); otherwise replaces any pending value and wakes the drain.
    /// Test: `session::durable_tests::slot_writes_are_coalesced_and_idempotent`,
    /// `session::durable_tests::a_value_restaged_while_another_is_in_flight_is_not_lost`.
    pub(crate) fn stage(self: &Arc<Self>, id: &str, aspect: SlotAspect, value: &Value) {
        let text = value.to_string();
        {
            let mut tracked = self.lock();
            let Some(t) = tracked.get_mut(id) else {
                return;
            };
            // #12518: A -> B (in flight) -> A must not be dropped as "written".
            let settled = t.in_flight.get(&aspect).or_else(|| t.written.get(&aspect));
            if settled == Some(&text) {
                t.pending.remove(&aspect);
                return;
            }
            t.pending.insert(aspect, text);
        }
        self.ensure_drain();
        self.wake.notify_one();
    }

    /// Record the start of a run on a tracked `id`; returns the `/job` JSON.
    pub(crate) fn begin_job(&self, id: &str, task: &str) -> Option<Value> {
        let mut tracked = self.lock();
        let t = tracked.get_mut(id)?;
        let job = JobState {
            run_id: uuid::Uuid::new_v4().to_string(),
            task: task.to_string(),
            started_at: Utc::now(),
        };
        let value = job_json(&job, "running", None);
        t.job = Some(job);
        Some(value)
    }

    /// Record the end of the current run on a tracked `id`: counts it and
    /// returns the `/job` JSON.
    pub(crate) fn end_job(&self, id: &str, status: SessionStatus) -> Option<Value> {
        let mut tracked = self.lock();
        let t = tracked.get_mut(id)?;
        t.runs_completed += 1;
        let job = t.job.take()?;
        Some(job_json(&job, status.as_str(), Some(Utc::now())))
    }

    /// Write every pending slot of `id` now.
    ///
    /// Why: mint, run start and run end must be durable before the caller
    /// moves on (an ephemeral `run-task` child exits right after the run).
    /// What: under the write lock, takes the pending slots, ensures the palace
    /// once, and writes each. A failed slot is counted, logged and put back
    /// unless a newer value was staged meanwhile; the first error is returned.
    /// Test: `session::durable_tests::a_failed_slot_write_is_counted_and_kept_pending`.
    pub(crate) async fn flush(&self, id: &str) -> Result<usize, DurableError> {
        let _serial = self.write_lock.lock().await;
        let (target, slots) = {
            let mut tracked = self.lock();
            let Some(t) = tracked.get_mut(id) else {
                return Ok(0);
            };
            let slots = std::mem::take(&mut t.pending);
            t.in_flight = slots.clone().into_iter().collect();
            (t.target.clone(), slots)
        };
        if slots.is_empty() {
            return Ok(0);
        }
        if !target.ready {
            if !crate::session::memory_sink::ensure_palace(
                &self.socket,
                &target.palace,
                target.creation,
            )
            .await
            {
                let err = DurableError::Unavailable("palace ensure failed".to_string());
                for (aspect, text) in slots {
                    self.settle(id, aspect, text, false);
                }
                return Err(err);
            }
            if let Some(t) = self.lock().get_mut(id) {
                t.target.ready = true;
            }
        }
        let mut first_err = None;
        let mut written = 0;
        for (aspect, text) in slots {
            match write_slot(&self.socket, &target.palace, id, aspect, &text).await {
                Ok(()) => {
                    written += 1;
                    self.settle(id, aspect, text, true);
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                    self.settle(id, aspect, text, false);
                }
            }
        }
        first_err.map_or(Ok(written), Err)
    }

    /// Book one slot's outcome: a success becomes the last-written value; a
    /// failure is counted, re-queued unless a newer value is pending, and
    /// wakes the drain so it is retried even if the session stays idle.
    fn settle(&self, id: &str, aspect: SlotAspect, text: String, ok: bool) {
        if !ok {
            self.failed_writes.fetch_add(1, Ordering::Relaxed);
            warn!(
                session_id = %id,
                aspect = aspect.as_str(),
                "durable session: slot write failed; kept pending and retried with backoff (#12518)"
            );
            // #12518: an explicit flush can fail while the drain is idle.
            self.wake.notify_one();
        }
        let mut tracked = self.lock();
        let Some(t) = tracked.get_mut(id) else {
            return;
        };
        t.in_flight.remove(&aspect);
        if ok {
            t.written.insert(aspect, text);
        } else {
            t.pending.entry(aspect).or_insert(text);
        }
    }

    /// Flush every tracked session with pending slots (the drain's pass).
    async fn flush_all(&self) {
        let ids: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, t)| !t.pending.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            // Failures are already counted and logged by `settle`.
            let _ = self.flush(&id).await;
        }
    }

    /// Whether any tracked session has a slot waiting to be written.
    fn has_pending(&self) -> bool {
        self.lock().values().any(|t| !t.pending.is_empty())
    }

    /// Write every pending slot once, within `bound`, at graceful shutdown.
    ///
    /// Why: a change staged inside the coalesce window, or a write still
    /// waiting on its retry, is lost when the daemon exits (#12518).
    /// What: stops the drain's retries, then runs one pass over every session
    /// with pending slots; gives up after `bound` so a hung trusty-memory
    /// never holds shutdown. Returns whether the pass finished in time.
    /// Test: `session::durable_tests::shutdown_flushes_pending_slots_within_a_bound`.
    pub async fn shutdown_flush(&self, bound: Duration) -> bool {
        self.closed.store(true, Ordering::Release);
        let finished = tokio::time::timeout(bound, self.flush_all()).await.is_ok();
        if !finished {
            warn!(
                bound_ms = bound.as_millis() as u64,
                "durable session: shutdown flush timed out; pending slots not written (#12518)"
            );
        }
        finished
    }

    /// Spawn the coalescing drain once, when a tokio runtime is present.
    ///
    /// Why: a failed write must reach memory once it recovers, even when the
    /// session never stages again (#12518).
    /// What: one task per store. Idle, it waits for a wake and the coalesce
    /// window; while slots stay pending after a pass it sleeps
    /// `next_retry_delay` instead (no wake can shorten it). It holds only a
    /// weak reference and ends when the store is dropped or shut down.
    /// Test: `session::durable_tests::a_failed_write_is_retried_with_backoff_after_the_session_goes_idle`.
    fn ensure_drain(self: &Arc<Self>) {
        if self.drain_spawned.load(Ordering::Acquire) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.drain_spawned.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        handle.spawn(async move {
            let mut retry: Option<Duration> = None;
            loop {
                match retry {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => {
                        wake.notified().await;
                        tokio::time::sleep(COALESCE_WINDOW).await;
                    }
                }
                let Some(store) = weak.upgrade() else {
                    break;
                };
                if store.closed.load(Ordering::Acquire) {
                    break;
                }
                store.flush_all().await;
                // #12518: retry on a bounded backoff while anything is pending.
                retry = next_drain_delay(retry, false, store.has_pending());
            }
        });
    }

    /// Track `id` against a ready test palace.
    #[cfg(test)]
    pub(crate) fn track_for_test(&self, id: &str) {
        let target = DurableTarget {
            palace: "test-palace".to_string(),
            creation: PalaceCreation::Forbidden,
            ready: true,
        };
        self.track(id, target, 0, None);
    }

    /// Number of slots staged and not yet written for `id`.
    #[cfg(test)]
    pub(crate) fn pending_slots(&self, id: &str) -> usize {
        self.lock().get(id).map_or(0, |t| t.pending.len())
    }
}

/// The next retry delay: `RETRY_BASE` first, then doubled up to `RETRY_CAP`.
fn next_retry_delay(previous: Option<Duration>) -> Duration {
    previous.map_or(RETRY_BASE, |d| d.saturating_mul(2).min(RETRY_CAP))
}

/// TEST-COMMIT STUB (#12518 S2b): the drain's next delay, extracted from
/// the loop unchanged — it grows whenever anything is pending.
pub(crate) fn next_drain_delay(
    previous: Option<Duration>,
    _pass_failed: bool,
    pending: bool,
) -> Option<Duration> {
    pending.then(|| next_retry_delay(previous))
}

fn job_json(job: &JobState, state: &str, ended_at: Option<DateTime<Utc>>) -> Value {
    json!({
        "run_id": job.run_id,
        "state": state,
        "task": job.task,
        "started_at": job.started_at,
        "ended_at": ended_at,
    })
}

/// One `memory_remember` slot write; `Ok` only for a Tier C admission.
async fn write_slot(
    socket: &Path,
    palace: &str,
    id: &str,
    aspect: SlotAspect,
    text: &str,
) -> Result<(), DurableError> {
    let expires_at = Utc::now() + chrono::Duration::days(RETENTION_DAYS);
    let args = json!({
        "palace": palace,
        "text": text,
        "fact_key": slot_key(id, aspect),
        "expires_at": expires_at.to_rfc3339(),
        "tags": [session_tag(id), aspect_tag(aspect)],
        "force": true,
    });
    let reply = call_tool_wrapped(socket, "memory_remember", args)
        .await
        .map_err(|e| DurableError::Unavailable(e.to_string()))?;
    // A refused key is stored as an ordinary drawer (`tier: "E"`), which no
    // restore reads: that is a failed write, not a persisted one.
    match reply.get("tier").and_then(Value::as_str) {
        Some("C") => Ok(()),
        other => Err(DurableError::WriteRefused {
            aspect: aspect.as_str(),
            reason: format!("tier {}", other.unwrap_or("missing")),
        }),
    }
}

/// The session ids the workstream boot pass must keep (#12518).
///
/// Why: the registry is empty at boot, so pruning against it alone drops the
/// workstream link of every session a later adopt would restore.
/// What: `None` when trusty-memory could not say which sessions are durable
/// (prune nothing); otherwise the live ids plus the durable ones.
/// Test: `workstreams::store::store_tests::reconcile_keeps_durable_session_ids`.
pub fn boot_keep_set(
    live: &HashSet<String>,
    durable: Option<HashSet<String>>,
) -> Option<HashSet<String>> {
    durable.map(|mut ids| {
        ids.extend(live.iter().cloned());
        ids
    })
}
