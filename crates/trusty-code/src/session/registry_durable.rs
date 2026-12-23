//! `SessionRegistry`'s durable-state hooks (#12518, S2a, S2b). A child module of
//! `registry`, so it reaches the private `lock` helper and `SessionEntry`.
//!
//! Why: every state change of a managed session must reach trusty-memory,
//! and an adopt after a restart must rebuild the session before the call
//! proceeds (design `docs/design/tc-durable-session-design.md`, sections 2
//! and 3). `registry.rs` is near its SLOC cap, so the hooks live here.
//! What: [`SessionRegistry::with_durable_store`] wires a
//! [`DurableStore`]; `SessionRegistry::lookup_managed` is the adopt-arm
//! tri-state; (S2b) `SessionRegistry::restore_strict` and
//! `SessionRegistry::restore_for_session_call` give the strict `session_id`
//! arm the same lookup; the `stage_*`/`durable_*` methods stage and flush
//! slots (the S2b slots' hooks are in `registry_durable_slots.rs`).
//! Test: `task::protocol::durable_tests::*`, `session::durable_tests::*`.

use serde_json::Value;
use tracing::warn;

use crate::session::durable::{DurableStore, DurableTarget, SlotAspect};
use crate::session::durable_restore::{Lookup, RECORD_VERSION, Restored, restored_transcript};

use super::*;

/// What the adopt arm of a managed id found.
#[derive(Debug)]
pub(crate) enum AdoptLookup {
    /// The session is live (already registered, or just restored).
    Known(Box<Session>),
    /// No durable record: mint under the id, then track with this target.
    Mint(Option<DurableTarget>),
}

impl SessionRegistry {
    /// Persist managed sessions through `store` (#12518).
    ///
    /// Why: a daemon (`tcode serve`) must survive a restart; library users
    /// (ta, GUI, TUI, tm) that build `SessionRegistry::new()` keep today's
    /// in-memory behaviour unless they opt in here.
    /// What: builder; sets the store every durable hook uses, and makes the
    /// turn recorder dial the same socket.
    /// Test: `task::protocol::durable_tests::task_run_restores_a_managed_session_after_a_registry_restart`.
    pub fn with_durable_store(mut self, store: Arc<DurableStore>) -> Self {
        self.durable = Some(store);
        self
    }

    /// The durable store, when one is wired.
    pub fn durable_store(&self) -> Option<&Arc<DurableStore>> {
        self.durable.as_ref()
    }

    /// Resolve a managed id for an adopt-or-mint call bound to `binding`.
    ///
    /// Why: the design's tri-state (section 3). Minting an empty session under
    /// an id whose record could not be read would let its first slot write
    /// retire the real record, so an unreadable memory fails closed.
    /// What: a registered id is `Known`. Without a durable store, `Mint(None)`.
    /// Otherwise `DurableStore::lookup`: a record is restored into the
    /// registry and `Known`; no record is `Mint(target)`; a failed read is
    /// `-32011 session_restore_unavailable` (retryable) and registers nothing.
    /// Test: `task::protocol::durable_tests::task_run_fails_closed_when_memory_is_down_on_adopt`,
    /// `session::durable_tests::session_create_fails_closed_when_memory_is_down_on_adopt`.
    pub(crate) async fn lookup_managed(
        &self,
        id: &str,
        binding: &ProjectBinding,
    ) -> Result<AdoptLookup, RpcError> {
        if let Ok(session) = self.status(id) {
            return Ok(AdoptLookup::Known(Box::new(session)));
        }
        let Some(store) = self.durable.clone() else {
            return Ok(AdoptLookup::Mint(None));
        };
        match store.lookup(id, binding).await {
            Ok(Lookup::NotFound(target)) => Ok(AdoptLookup::Mint(target)),
            Ok(Lookup::Found(restored)) => Ok(AdoptLookup::Known(Box::new(
                self.insert_restored(&store, *restored),
            ))),
            Err(e) => {
                warn!(session_id = %id, error = %e, "durable session: restore unavailable (#12518)");
                Err(RpcError::session_restore_unavailable(format!(
                    "session `{id}` could not be restored: {e}; retry when trusty-memory answers"
                )))
            }
        }
    }

    /// Resolve a plain (strict) `session_id` for a call bound to `binding`.
    ///
    /// Why: ta, the GUI and the TUI send `session_id`, not
    /// `managed_session_id`; after a restart that id must restore too, with
    /// no wire change (#12518, S2b).
    /// What: a registered id is its session. An id that is not a managed id
    /// (not a canonical UUID), or a registry with no durable store, is
    /// `session_not_found` with no memory call. Otherwise
    /// `Self::lookup_managed`: a durable record is restored; no record is
    /// `session_not_found` and mints nothing; an unreadable memory is the
    /// retryable `-32011` and registers nothing.
    /// Test: `task::protocol::durable_tests::task_run_with_a_plain_session_id_restores_after_a_restart`,
    /// `task::protocol::durable_tests::task_run_with_a_plain_session_id_fails_closed_when_memory_is_down`.
    pub(crate) async fn restore_strict(
        &self,
        id: &str,
        binding: &ProjectBinding,
    ) -> Result<Session, RpcError> {
        if let Ok(session) = self.status(id) {
            return Ok(session);
        }
        let managed = crate::session::managed_id::parse_managed_session_id(id).ok();
        if self.durable.is_none() || managed.as_deref() != Some(id) {
            return Err(RpcError::session_not_found(id));
        }
        match self.lookup_managed(id, binding).await? {
            AdoptLookup::Known(session) => Ok(*session),
            AdoptLookup::Mint(_) => Err(RpcError::session_not_found(id)),
        }
    }

    /// Restore the `session_id` of a `session.*` call before its handler runs.
    ///
    /// Why: `session.*` handlers read the registry synchronously; a durable
    /// session the restarted daemon has not seen yet must be in it first.
    /// What: no-op without a string `session_id`, without a durable store
    /// boot binding, or for a registered id. Otherwise `Self::restore_strict`
    /// against the boot binding: `session_not_found` is left for the handler
    /// to report; only an unreadable memory fails the call (`-32011`).
    /// Test: `session::durable_s2b_tests::strict_session_id_restores_a_durable_session_on_get_goals`,
    /// `session::durable_s2b_tests::strict_session_id_fails_closed_when_memory_is_down`.
    pub(crate) async fn restore_for_session_call(&self, params: &Value) -> Result<(), RpcError> {
        let Some(id) = params.get("session_id").and_then(Value::as_str) else {
            return Ok(());
        };
        let Some(binding) = self.durable.as_ref().and_then(|d| d.boot_binding()) else {
            return Ok(());
        };
        match self.restore_strict(id, binding).await {
            Err(e) if e.code == RpcError::session_not_found(id).code => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// Register a restored session; a concurrent restore that won keeps its
    /// entry. A non-terminal status had no live process: it becomes `Failed`.
    /// (S2b) Its todo rows, budget, goals and approvals come back too.
    fn insert_restored(&self, store: &Arc<DurableStore>, restored: Restored) -> Session {
        let Restored {
            mut session,
            runs_completed,
            history,
            partial,
            slots,
            target,
            state,
        } = restored;
        let unfinished = !session.status.is_terminal();
        if unfinished {
            session.status = SessionStatus::Failed;
        }
        let id = session.id.clone();
        let turns = history.len();
        {
            let mut sessions = self.lock();
            if let Some(existing) = sessions.get(&id) {
                return existing.session.clone();
            }
            let mut entry = SessionEntry::fresh(session.clone());
            // #12707: only a managed session has a durable record.
            entry.managed = true;
            Self::apply_restored_rows(&mut entry, &state);
            sessions.insert(id.clone(), entry);
            store.track(&id, target, runs_completed, Some(history));
        }
        let expired = self.finish_restored_state(store, &id, state);
        let mut message =
            format!("session restored from memory: {turns} turns, {slots} slots (#12518)");
        if partial {
            message.push_str("; earlier history or state is incomplete");
        }
        if expired > 0 {
            message.push_str(&format!("; {expired} pending approval(s) expired"));
        }
        if unfinished {
            message.push_str("; the previous run did not finish");
        }
        let _ = self.record_log(&id, "info", &message);
        session
    }

    /// Start persisting a just-minted managed session (`target: None` is a
    /// session with no durability, a no-op).
    pub(crate) fn track_durable(&self, id: &str, target: Option<DurableTarget>) {
        let (Some(store), Some(target)) = (&self.durable, target) else {
            return;
        };
        store.track(id, target, 0, None);
        self.stage_durable_record(id);
    }

    /// Stage `id`'s `/record` slot from its current state (no-op untracked).
    pub(crate) fn stage_durable_record(&self, id: &str) {
        self.stage_record_with(id, None);
    }

    fn stage_record_with(&self, id: &str, status: Option<SessionStatus>) {
        let Some(store) = &self.durable else {
            return;
        };
        if !store.is_tracked(id) {
            return;
        }
        let Ok(mut session) = self.status(id) else {
            return;
        };
        if let Some(status) = status {
            session.status = status;
        }
        let value = json!({
            "v": RECORD_VERSION,
            "session": session,
            "runs_completed": store.runs_completed(id),
        });
        store.stage(id, SlotAspect::Record, &value);
    }

    /// A run starts on `id`: stage `/job` running plus `/record`, and flush.
    pub(crate) async fn durable_begin_run(&self, id: &str, task: &str) {
        let Some(store) = &self.durable else {
            return;
        };
        if let Some(job) = store.begin_job(id, task) {
            store.stage(id, SlotAspect::Job, &job);
            self.stage_durable_record(id);
            self.flush_durable(id).await;
        }
    }

    /// A run on `id` ends with `status`: count it, stage `/job` and the
    /// terminal `/record`, and flush before the caller publishes
    /// `SessionDone` (an ephemeral child exits right after it).
    pub(crate) async fn durable_end_run(&self, id: &str, status: SessionStatus) {
        let Some(store) = &self.durable else {
            return;
        };
        if let Some(job) = store.end_job(id, status) {
            store.stage(id, SlotAspect::Job, &job);
            self.stage_record_with(id, Some(status));
            self.flush_durable(id).await;
        }
    }

    /// Write `id`'s pending slots now; a failure is logged, counted by the
    /// store, kept pending, and reported on the session's event stream.
    pub(crate) async fn flush_durable(&self, id: &str) {
        let Some(store) = &self.durable else {
            return;
        };
        if let Err(e) = store.flush(id).await {
            warn!(session_id = %id, error = %e, "durable session: flush failed (#12518)");
            let _ = self.record_log(
                id,
                "warn",
                "durable session state was not written to trusty-memory; it is retried with \
                 backoff (#12518)",
            );
        }
    }

    /// Write every pending durable slot once, within `bound`, at shutdown.
    ///
    /// Why: the daemon's graceful exit must not drop staged or requeued
    /// session state (#12518).
    /// What: no-op without a durable store; otherwise
    /// `DurableStore::shutdown_flush`. Call after executions are shut down,
    /// so their final state is staged.
    /// Test: `session::durable_tests::shutdown_flushes_pending_slots_within_a_bound`.
    pub async fn shutdown_durable(&self, bound: std::time::Duration) {
        if let Some(store) = &self.durable {
            store.shutdown_flush(bound).await;
        }
    }

    /// Seed a PM transcript, from the restored text history when there is
    /// one, and (S2b) with the restored goals.
    pub(super) fn seed_pm_transcript(&self, id: &str, system: &str, task: &str) -> Transcript {
        let transcript = match self.durable.as_ref().and_then(|d| d.take_history(id)) {
            Some(history) => restored_transcript(system, &history, task),
            None => Transcript::seed(system, task),
        };
        self.apply_restored_goals(id, &transcript);
        transcript
    }
}
