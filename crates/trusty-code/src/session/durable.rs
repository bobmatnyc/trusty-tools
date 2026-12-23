//! Durable session state in trusty-memory slot drawers (#12518, S2a, S2b).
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
//! ([`DurableStore::failed_writes`]) and kept pending; the drain
//! (`durable_drain.rs`) retries it on its own after `RETRY_BASE`, doubling to
//! `RETRY_CAP`, until nothing is pending. `DurableStore::shutdown_flush`
//! makes one time-boxed attempt at graceful shutdown. The S2b slots' shapes
//! and the approval log live in `durable_slots.rs`.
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

use crate::binding::ProjectBinding;
use crate::memory_envelope::call_tool_wrapped;
use crate::session::memory_sink::PalaceCreation;
use crate::session::model::SessionStatus;
use crate::session::transcript::GoalSlotRecord;

// #12518 (S2b): the drain loop and shutdown flush, split for the SLOC cap.
#[path = "durable_drain.rs"]
mod drain;
// #12518 (S2b): the goals/todos/approvals/budget slot shapes.
#[path = "durable_slots.rs"]
mod slots;
#[cfg(test)]
pub(crate) use drain::next_drain_delay;
pub(crate) use slots::{ApprovalLog, EXPIRED_DECISION, PendingApproval, RestoredSlots, TodoRow};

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

/// The aspects a managed session persists, one slot each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotAspect {
    /// The `Session` (task, binding, status, result, mode, workstream) plus
    /// `runs_completed`.
    Record,
    /// The current or last run: `run_id`, state, task, timestamps.
    Job,
    /// #12518 (S2b): the occupied goal slots.
    Goals,
    /// #12518 (S2b): each agent's checklist, in roster order.
    Todos,
    /// #12518 (S2b): pending approvals plus a resolved audit tail.
    Approvals,
    /// #12518 (S2b): the last context-budget snapshot with its floor.
    Budget,
}

impl SlotAspect {
    /// The `<aspect>` segment of the slot key and of the `tcstate:` tag.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Job => "job",
            Self::Goals => "goals",
            Self::Todos => "todos",
            Self::Approvals => "approvals",
            Self::Budget => "budget",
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

/// The tag naming one slot of session `id`: `tcslot:<id>/<aspect>`.
///
/// Why (#12518, S2b): the session listing can be incomplete; a restore then
/// reads a missing slot through this narrower tag.
/// Test: `session::durable_s2b_tests::a_goals_slot_past_an_incomplete_listing_is_never_overwritten`.
pub fn slot_tag(id: &str, aspect: SlotAspect) -> String {
    format!("tcslot:{id}/{}", aspect.as_str())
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
    /// #12518 (S2b): pending approvals and the decision audit tail.
    approvals: ApprovalLog,
    /// #12518 (S2b): restored goals waiting for the session's transcript.
    restored_goals: Option<Vec<GoalSlotRecord>>,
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
    /// #12518 (S2b): where a plain `session_id` is restored from.
    boot_binding: Option<ProjectBinding>,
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
            boot_binding: None,
        }
    }

    /// A store on the socket the turn recorder resolves (never the live
    /// daemon from a test process, #9139).
    pub fn resolve() -> Self {
        Self::new(crate::session::memory_sink::resolve_recorder_socket())
    }

    /// Restore a plain `session_id` from `binding`'s palace (#12518, S2b).
    ///
    /// Why: `session.*` calls carry no project, so the strict `session_id`
    /// arm needs the daemon's own binding to find a durable record.
    /// What: builder; `tcode serve` passes its boot binding.
    /// Test: `session::durable_s2b_tests::strict_session_id_restores_a_durable_session_on_get_goals`.
    pub fn with_boot_binding(mut self, binding: ProjectBinding) -> Self {
        self.boot_binding = Some(binding);
        self
    }

    /// The binding a plain `session_id` is restored from, when set.
    pub fn boot_binding(&self) -> Option<&ProjectBinding> {
        self.boot_binding.as_ref()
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
                approvals: ApprovalLog::default(),
                restored_goals: None,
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
        // #12518 (S2b): `slot_tag` lets a restore read this slot alone.
        "tags": [session_tag(id), aspect_tag(aspect), slot_tag(id, aspect)],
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
