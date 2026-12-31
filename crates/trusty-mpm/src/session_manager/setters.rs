//! Post-creation field setters for [`SessionManager`] records (#7087).
//!
//! Why: extracted from `manager.rs` when residency-generation tracking (#7087
//! slice 1b) needed room under that file's 500-SLOC production cap. This
//! follows the precedent `stop.rs` / `create.rs` / `reactivate.rs` /
//! `reconcile.rs` already set for this file: a cohesive group of methods moves
//! to its own sibling module rather than the cap being gamed or raised. The
//! group is cohesive because every method here is the same shape — a plain
//! read-modify-write against one existing record, called AFTER the session
//! already exists (`create`/`stop`/`resume` cover the state-machine
//! transitions; these cover incidental fields set alongside or after them).
//! What: [`SessionManager::mark_errored`], [`SessionManager::set_workspace`],
//! [`SessionManager::set_pending_decision`],
//! [`SessionManager::set_source_id`], [`SessionManager::set_deliverable_id`]
//! and [`SessionManager::set_parent_session_id`] (#10476).
//! #9841 removed `clear_pending_decision`: an answer now clears the decision
//! by claiming it (`decision.rs`).
//! Test: covered by handler_spawn_wires_provision_and_spawn (`mark_errored`,
//! `set_workspace`), `front_gate_escalation_sets_pending_decision` in
//! tests/session_manager_mvp.rs and
//! `set_pending_decision_mints_a_new_id_each_time` (`set_pending_decision`),
//! `set_source_id_succeeds_first_try` /
//! `set_source_id_returns_err_after_retries_for_missing_session` in
//! `tests.rs` (`set_source_id`), `set_deliverable_id_persists` /
//! `set_deliverable_id_missing_session_errors` in
//! `set_deliverable_id_tests.rs` (`set_deliverable_id`),
//! `set_parent_session_id_persists` in `parent_session_tests.rs`.

use chrono::Utc;
use tracing::{error, warn};

use super::decision::{DecisionId, locked_get};
use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, ManagedSessionState};

/// A refused spawn: the original error plus a note about the pane (#12077).
///
/// Why: a pane tm could not prove its own stays up after the refusal. Folding
/// that into the error would change the [`ManagedError`] variant callers
/// match, so the note rides beside it.
/// What: `source` is the untouched error; `note` is `Some("pane left
/// running ...")` only when the pane was not killed. `Display` is the source
/// text, then `; <note>` when there is one.
/// Test: `an_unproven_refused_pane_still_leaves_an_unadoptable_record_12077`.
#[derive(Debug)]
pub struct RefusedSpawn {
    /// The original refusal, unchanged.
    pub source: ManagedError,
    /// Set when a pane was left running.
    pub note: Option<String>,
}

impl std::fmt::Display for RefusedSpawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.source)?;
        if let Some(note) = &self.note {
            write!(f, "; {note}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RefusedSpawn {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl SessionManager {
    /// Mark a session as errored with a message.
    ///
    /// Why: when provisioning or spawning fails the session must not remain in
    /// `Provisioning`; marking it errored surfaces the failure to `tm session ls`.
    /// What: transitions the record to `ManagedSessionState::Errored` and appends
    /// the error message to the task field for observability, then persists.
    /// Test: covered by handler_spawn_wires_provision_and_spawn error path;
    /// the #7087 residency bump by `generation_increments_across_mark_errored`
    /// in `daemon::managed_routes::residency`'s route tests.
    pub async fn mark_errored(
        &self,
        id: &ManagedSessionId,
        error_msg: &str,
    ) -> Result<(), ManagedError> {
        let mut record = self.get(id).await?;
        record.state = ManagedSessionState::Errored;
        record.task = format!("{} [error: {}]", record.task, error_msg);
        self.store.write().await.upsert(record).await?;
        // #7087: `Errored` is not `Active`/`Provisioning`, so a failed spawn,
        // a failed resume or a parked auto-resume drops the session out of the
        // set `mpm.residency.active` serves.
        self.bump_residency_generation();
        Ok(())
    }

    /// Record why a worker launch of `id` runs without an enforced sandbox,
    /// or clear it with `None` (#14843).
    ///
    /// Why: the worker sandbox fails permissive; the record and `tm session
    /// ls` must say so.
    /// What: writes `SessionRecord::sandbox_not_enforcing` when it changes.
    /// Test: `a_worker_launch_with_no_sandbox_backend_is_reported_14843`.
    pub async fn set_sandbox_not_enforcing(
        &self,
        id: &ManagedSessionId,
        why: Option<String>,
    ) -> Result<(), ManagedError> {
        let mut record = self.get(id).await?;
        if record.sandbox_not_enforcing == why {
            return Ok(());
        }
        record.sandbox_not_enforcing = why;
        self.store.write().await.upsert(record).await?;
        Ok(())
    }

    /// Strip the `[error: …]` notes [`SessionManager::mark_errored`] appended.
    ///
    /// Why (#8233 acceptance item 3): `mark_errored` APPENDS its message to
    /// `task`, and nothing ever removed it. A session that failed to launch
    /// three times and then came up healthy showed three stale failures in
    /// `tm ls` forever, which is how `tm-crm` sat `active` behind a live
    /// `claude` still advertising "resume relaunch did not take". A verified
    /// Running verdict is the moment those notes stop describing the session.
    /// What: rewrites `task` with every `[error: …]` suffix removed, and
    /// persists ONLY when something changed — a no-op costs no store write. The
    /// state is not touched: this clears the note, never the verdict.
    /// Test: `clear_error_note_strips_every_appended_error`,
    /// `clear_error_note_leaves_a_clean_task_alone`.
    pub async fn clear_error_note(&self, id: &ManagedSessionId) -> Result<(), ManagedError> {
        let mut record = self.get(id).await?;
        let cleaned = strip_error_notes(&record.task);
        if cleaned == record.task {
            return Ok(());
        }
        record.task = cleaned;
        self.store.write().await.upsert(record).await?;
        Ok(())
    }

    /// Update a session's workspace path and transition to a new state.
    ///
    /// Why: after the workspace path is resolved
    /// must be persisted so `tm session ls` shows it and `activity` can infer
    /// context.
    /// What: looks up the record, sets `workspace_path` and `state`, and persists.
    ///
    /// #7087: `new_state` is arbitrary, and this method does NOT bump the
    /// residency generation. Every caller today passes `Active` onto a
    /// `Provisioning` record, which stays inside the set
    /// `mpm.residency.active` serves, so no bump is owed. A caller that passes
    /// a state OUTSIDE `Active`/`Provisioning` crosses that boundary and must
    /// call [`SessionManager::bump_residency_generation`] itself — or route
    /// through the verb that owns that transition (`stop`, `mark_errored`,
    /// `decommission`, `delete_record`), which is the better answer.
    /// Test: covered by handler_spawn_wires_provision_and_spawn.
    pub async fn set_workspace(
        &self,
        id: &ManagedSessionId,
        workspace_path: std::path::PathBuf,
        new_state: ManagedSessionState,
    ) -> Result<(), ManagedError> {
        let mut record = self.get(id).await?;
        record.workspace_path = Some(workspace_path);
        record.state = new_state;
        self.store.write().await.upsert(record).await?;
        Ok(())
    }

    /// Record a pending decision (an escalation) on a session, awaiting a human.
    ///
    /// Why: the intent-conformance FRONT gate (#1360) escalates *before* the
    /// runtime is spawned. It must surface the divergence reason + the conformant
    /// default through the SAME channel the harness uses (`pending_decision` /
    /// `proposed_default`), so it appears in `GET …/activity`, MCP
    /// `session_status`, the supervisor, and the `tm` CLI with zero new UI. The
    /// session is left NOT `Active` (the runtime never started) so it reads as
    /// awaiting approval until a human resolves it via `POST …/answer`.
    /// What: looks up the record, sets `pending_decision`/`proposed_default`
    /// and (#9841) a freshly minted `pending_decision_id`, leaves the
    /// lifecycle state untouched (it stays `Provisioning` — the runtime was
    /// withheld), and persists, all under one held store guard so a racing
    /// claim is never overwritten. No tmux input is sent (unlike
    /// `answer_decision`): the pane has no running harness to receive it yet.
    /// Test: `front_gate_escalation_sets_pending_decision` in
    /// tests/session_manager_mvp.rs;
    /// `set_pending_decision_mints_a_new_id_each_time`.
    pub async fn set_pending_decision(
        &self,
        id: &ManagedSessionId,
        decision: &str,
        proposed_default: Option<&str>,
    ) -> Result<(), ManagedError> {
        let mut store = self.store.write().await;
        let mut record = locked_get(&mut store, id).await?;
        record.pending_decision = Some(decision.to_string());
        record.proposed_default = proposed_default.map(str::to_string);
        record.pending_decision_id = Some(DecisionId::new()); // See #9841
        record.last_activity_at = Some(Utc::now());
        // #9841: a decision writer; `upsert` would keep the old decision.
        store.upsert_decision(record).await?;
        Ok(())
    }

    /// Record the spawn request's sandbox opt-in on a new session (#12077).
    ///
    /// Why: a resume or relaunch of the session must honour the choice made at
    /// spawn; [`crate::runtime::build_record_adapter`] reads it off the record.
    /// What: `on == false` (the default) changes and writes nothing. `true`
    /// sets `claude_sandbox` on a fresh read of the stored record and upserts
    /// it. FAIL-CLOSED: a failed write marks the record errored (best-effort)
    /// and is the caller's error, which refuses the spawn — a record that says
    /// off must never sit behind a session that ran sandboxed.
    ///
    /// # Errors
    ///
    /// The [`ManagedError`] of the read or the write.
    ///
    /// #12077: the refusal also tears the session down (kills its tmux
    /// session, removes a worktree the spawn reserved), so nothing runs behind
    /// the refused spawn.
    ///
    /// Test: `set_claude_sandbox_persists_only_an_opt_in_12077`,
    /// `an_unpersisted_opt_in_refuses_the_spawn_12077`,
    /// `a_refused_opt_in_removes_the_worktree_the_spawn_reserved_12077`,
    /// `a_refused_opt_in_session_is_neither_adopted_nor_resumable_12077`,
    /// `an_unproven_refused_pane_still_leaves_an_unadoptable_record_12077`.
    pub async fn set_claude_sandbox(
        &self,
        record: super::record::SessionRecord,
        on: bool,
    ) -> Result<super::record::SessionRecord, ManagedError> {
        self.set_claude_sandbox_noted(record, on)
            .await
            .map_err(|refused| refused.source)
    }

    /// [`Self::set_claude_sandbox`], with a `pane left running` note kept
    /// beside the refusal rather than inside it (#12077).
    ///
    /// Why: a pane tm could not prove its own stays up after the refusal and
    /// the operator must be told; rewrapping the error would change the
    /// variant callers match.
    /// What: the same write and teardown; the error is a [`RefusedSpawn`]
    /// whose `source` is the original [`ManagedError`], untouched.
    /// Test: `an_unproven_refused_pane_still_leaves_an_unadoptable_record_12077`,
    /// `a_failed_teardown_still_returns_the_original_refusal_12077`.
    pub async fn set_claude_sandbox_noted(
        &self,
        mut record: super::record::SessionRecord,
        on: bool,
    ) -> Result<super::record::SessionRecord, RefusedSpawn> {
        if !on {
            return Ok(record);
        }
        record.claude_sandbox = true;
        let persisted: Result<(), ManagedError> = async {
            let mut fresh = self.get(&record.id).await?;
            fresh.claude_sandbox = true;
            self.store.write().await.upsert(fresh).await?;
            Ok(())
        }
        .await;
        if let Err(e) = persisted {
            let why = format!(
                "the TM_CLAUDE_SANDBOX=1 opt-in could not be stored on the record, so a \
                 resume would run unsandboxed; refusing the spawn (#12077): {e}"
            );
            error!(id = %record.id, "set_claude_sandbox: {why}");
            // #12077: Errored surfaces the refusal; it is not a hold, since
            // reconcile re-adopts a live Errored record, so the reap below
            // must also tombstone it.
            let _ = self.mark_errored(&record.id, &why).await;
            // #12077: the tmux session `create_with_reserved_name` made would
            // otherwise stay up as a bare shell, and reconcile re-adopts a live
            // session as Active. A teardown failure is logged; the refusal is
            // still the original error.
            let note = self.reap_refused_spawn(&record.id).await;
            // #12077: the note rides beside the original error, never in it.
            return Err(RefusedSpawn { source: e, note });
        }
        Ok(record)
    }

    /// Tear down the session of a spawn refused after its tmux session exists.
    ///
    /// Why: see [`Self::set_claude_sandbox`] (#12077). The runtime never ran,
    /// the same case as a denied front gate.
    /// What: the [`Self::decommission_denied_front_gate`] teardown — kills the
    /// proven pane, removes an in-project session worktree holding only tm's
    /// provisioning files (never the operator's main checkout), tombstones the
    /// record. When that teardown fails, a fallback with no workspace guards
    /// kills the proven pane ([`Self::terminate_proven_runtime`]) and
    /// tombstones the record only ([`Self::decommission_record_only`]), which
    /// removes nothing. Reconcile never adopts a terminal record, so the
    /// tombstone holds even when the pane is unproven and stays up. Every
    /// failure is logged, never returned. Returns a `pane left running` note
    /// (#12077) when the pane was not killed, `None` when it was killed or
    /// absent; the caller appends it to the refusal.
    /// Test: `a_refused_opt_in_reaps_the_session_and_keeps_the_main_checkout_12077`,
    /// `a_failed_teardown_still_returns_the_original_refusal_12077`,
    /// `an_unproven_refused_pane_still_leaves_an_unadoptable_record_12077`.
    async fn reap_refused_spawn(&self, id: &ManagedSessionId) -> Option<String> {
        // #12077: reuse the front-gate deny teardown; do not hand-roll a kill.
        let Err(e) = self.decommission_denied_front_gate(id).await else {
            return None;
        };
        let mut left_running = None;
        error!(id = %id, "refused spawn: teardown failed, falling back to kill and tombstone: {e}");
        // #12077: the teardown can fail before its kill; kill the proven pane
        // with no workspace guards, and never remove a workspace here.
        match self.get(id).await {
            Ok(record) => match self
                .terminate_proven_runtime(&record, "refused spawn")
                .await
            {
                Ok(teardown) => {
                    if let Some(note) = teardown.left_running() {
                        error!(id = %id, "refused spawn: {note}");
                        left_running = Some(format!(
                            "pane left running (tmux session '{}'): {note}",
                            record.tmux_name
                        ));
                    }
                }
                Err(e) => {
                    error!(id = %id, "refused spawn: the pane was not killed: {e}");
                    left_running = Some(format!(
                        "pane left running (tmux session '{}'): not killed: {e}",
                        record.tmux_name
                    ));
                }
            },
            Err(e) => {
                error!(id = %id, "refused spawn: no record to kill the pane of: {e}");
                left_running = Some(format!("pane left running (no record to prove it by): {e}"));
            }
        }
        // #12077: a terminal record is never adopted or resumed, so tombstone
        // it even when the pane could not be killed.
        if let Err(e) = self.decommission_record_only(id).await {
            error!(id = %id, "refused spawn: the record was not tombstoned, a restart may adopt it: {e}");
        }
        left_running
    }

    /// Record a source project identity on a session, with a bounded retry
    /// (#2157 item 5, the #2154 remedy).
    ///
    /// Why: the in-project spawn path (#1706) associates a session with a
    /// specific `owner/repo` so callers can later filter sessions by project
    /// and reconnect instead of spawning duplicates. Setting it post-creation
    /// (rather than via `create_with_id`) keeps the manager's SINGLE generic
    /// create path clean of in-project concerns. Previously a single transient
    /// `get`/`upsert` failure here was `warn!`-and-continue at the call site —
    /// leaving `source_id: None` on the record PERMANENTLY, which makes the
    /// session invisible to every `?source_id=` filtered listing (the guided
    /// picker, `tm session ls --project`) forever, since nothing else ever
    /// retries the write.
    /// What: retries the read-modify-write up to `MAX_SET_SOURCE_ID_ATTEMPTS`
    /// times with a short linear backoff between attempts, returning `Ok(())`
    /// on the first success. If every attempt fails, logs a `tracing::error!`
    /// (loud, not `warn!`) carrying `id` and `source_id` so a future
    /// reconcile/doctor pass can self-heal a `source_id: None` record from its
    /// `repo_url`/`workspace_path`, then returns the last error.
    /// Test: `set_source_id_succeeds_first_try`,
    /// `set_source_id_returns_err_after_retries_for_missing_session` in
    /// `tests.rs`.
    pub async fn set_source_id(
        &self,
        id: &ManagedSessionId,
        source_id: &str,
    ) -> Result<(), ManagedError> {
        const MAX_SET_SOURCE_ID_ATTEMPTS: u8 = 3;
        let mut last_err: Option<ManagedError> = None;
        for attempt in 1..=MAX_SET_SOURCE_ID_ATTEMPTS {
            let result: Result<(), ManagedError> = async {
                let mut record = self.get(id).await?;
                record.source_id = Some(source_id.to_string());
                self.store.write().await.upsert(record).await?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => return Ok(()),
                Err(e) => {
                    warn!(
                        id = %id,
                        attempt,
                        max_attempts = MAX_SET_SOURCE_ID_ATTEMPTS,
                        "set_source_id: attempt failed: {e}"
                    );
                    last_err = Some(e);
                    if attempt < MAX_SET_SOURCE_ID_ATTEMPTS {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            50 * u64::from(attempt),
                        ))
                        .await;
                    }
                }
            }
        }
        error!(
            id = %id,
            source_id = %source_id,
            attempts = MAX_SET_SOURCE_ID_ATTEMPTS,
            "set_source_id: exhausted all attempts — session will be invisible to \
             project-filtered listing (source_id: None) until a reconcile/doctor pass \
             repairs it from repo_url/workspace_path"
        );
        Err(last_err.unwrap_or_else(|| ManagedError::SessionNotFound(id.to_string())))
    }

    /// Record which Deliverable a session is working on (DOC-35 §10.6, #2379).
    ///
    /// Why: `tm sessions new --deliverable <id>` binds a fresh session to a
    /// Deliverable AFTER the session record already exists (mirroring
    /// [`Self::set_source_id`]'s post-creation setter shape, which keeps
    /// [`Self::create_with_id`]'s already-long parameter list from growing
    /// further). The caller (the daemon spawn path,
    /// `daemon::managed_routes::lifecycle`) validates the Deliverable exists
    /// and belongs to the session's project via `DeliverableManager` BEFORE
    /// calling this — this setter trusts that validation and does no lookup of
    /// its own. Per §11, this is a PURE POINTER write: it never mutates the
    /// Deliverable record itself (no auto-transition of its status).
    /// What: a plain read-modify-write — look up the record, set
    /// `deliverable_id`, persist. No retry loop (unlike `set_source_id`):
    /// losing this link on a rare transient store error is a stale pointer,
    /// not a session made invisible to a whole filtered listing, so the
    /// simpler shape matches `set_workspace`/`set_pending_decision`.
    /// Test: `set_deliverable_id_persists`,
    /// `set_deliverable_id_missing_session_errors` in `set_deliverable_id_tests.rs`.
    pub async fn set_deliverable_id(
        &self,
        id: &ManagedSessionId,
        deliverable_id: crate::deliverable::DeliverableId,
    ) -> Result<(), ManagedError> {
        let mut record = self.get(id).await?;
        record.deliverable_id = Some(deliverable_id);
        self.store.write().await.upsert(record).await?;
        Ok(())
    }

    /// Record the session that spawned `id` through the MCP bridge (#10476).
    ///
    /// Why: the bridge-stamped caller is known only after `spawn_managed`
    /// returns the new record; a post-creation setter keeps `SpawnParams` and
    /// `create_with_id` unchanged, as [`Self::set_deliverable_id`] does.
    /// What: read-modify-write of `parent_session_id` under one store guard,
    /// so the turnkey injection task writing `injection_status` at the same
    /// moment cannot drop the link. The caller
    /// (`daemon::mcp_session::link_parent`) validates the parent; this does
    /// no lookup of it.
    /// Test: `set_parent_session_id_persists`,
    /// `set_parent_session_id_missing_session_errors` in
    /// `parent_session_tests.rs`.
    pub async fn set_parent_session_id(
        &self,
        id: &ManagedSessionId,
        parent: ManagedSessionId,
    ) -> Result<(), ManagedError> {
        let mut store = self.store.write().await;
        let mut record = locked_get(&mut store, id).await?;
        record.parent_session_id = Some(parent);
        store.upsert(record).await?;
        Ok(())
    }
}

/// Remove every ` [error: …]` note from a task string.
///
/// Why: see [`SessionManager::clear_error_note`]. Pure, so the parsing of the
/// shape `mark_errored` writes can be tested without a store.
/// What: scans for the literal ` [error: ` opener and drops through the note's
/// closing `]`. That close is the LAST `]` before the next opener (or before the
/// end), not the first one after the opener — #8233 round 3, finding 8: a
/// message containing its own `]` (`[error: launch spec [tm-x] unreadable]`)
/// closed the note early and left the tail behind, which is precisely the stale
/// text acceptance item 3 exists to remove. Nesting is impossible — the notes
/// are appended, never wrapped — so a single forward scan is still exact. Text
/// with no note is returned unchanged.
/// Test: `strip_error_notes_removes_one`, `strip_error_notes_removes_several`,
/// `strip_error_notes_leaves_unrelated_brackets_alone`,
/// `strip_error_notes_removes_a_note_whose_message_contains_a_bracket`.
pub(crate) fn strip_error_notes(task: &str) -> String {
    const OPEN: &str = " [error: ";
    let mut out = String::with_capacity(task.len());
    let mut rest = task;
    while let Some(at) = rest.find(OPEN) {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let body = &tail[OPEN.len()..];
        let limit = body.find(OPEN).unwrap_or(body.len());
        match body[..limit].rfind(']') {
            Some(end) => rest = &body[end + 1..],
            // An unterminated note is the whole remainder; drop it.
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod strip_tests {
    use super::strip_error_notes;

    #[test]
    fn strip_error_notes_removes_one() {
        assert_eq!(
            strip_error_notes("do the thing [error: boom]"),
            "do the thing"
        );
    }

    #[test]
    fn strip_error_notes_removes_several() {
        assert_eq!(strip_error_notes("task [error: one] [error: two]"), "task");
    }

    /// #8233 round 3, finding 8: the note's own message can contain `]` — the
    /// launch failures this issue produces name specs and panes in brackets.
    /// Closing on the FIRST `]` left the rest of the message on the task
    /// forever, which is the stale text acceptance item 3 removes.
    /// Fails on e1ee6cf52 with `"do the thing unreadable]"`.
    #[test]
    fn strip_error_notes_removes_a_note_whose_message_contains_a_bracket() {
        assert_eq!(
            strip_error_notes("do the thing [error: launch spec [tm-x] unreadable]"),
            "do the thing"
        );
        assert_eq!(
            strip_error_notes("t [error: a [b] c] [error: d [e] f]"),
            "t"
        );
    }

    #[test]
    fn strip_error_notes_leaves_unrelated_brackets_alone() {
        assert_eq!(strip_error_notes("fix [#8233] now"), "fix [#8233] now");
    }
}

/// Tests for the record-level clear, as opposed to the string helper above.
///
/// Why: `strip_tests` proves the substring rule; these prove the method applies
/// it to a persisted record and leaves a clean one untouched, which is the
/// #8233 acceptance-item-3 behaviour the caller depends on.
#[cfg(test)]
mod clear_error_note_tests {
    use std::sync::Arc;

    use crate::session_manager::{FakeNoopTmuxDriver, SessionManager};

    /// A hermetic manager plus one session whose `task` the caller chooses.
    async fn manager_with_task(
        dir: &tempfile::TempDir,
        task: &str,
    ) -> (Arc<SessionManager>, crate::session_manager::SessionRecord) {
        let mgr = Arc::new(
            SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
                .await
                .expect("session manager"),
        );
        let mut record = mgr
            .create(
                "clear-note".into(),
                Some(dir.path().to_path_buf()),
                None,
                None,
                None,
                None,
            )
            .await
            .expect("create");
        record.task = task.to_owned();
        mgr.store
            .write()
            .await
            .upsert(record.clone())
            .await
            .expect("seed the task");
        (mgr, record)
    }

    #[tokio::test]
    async fn clear_error_note_strips_every_appended_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mgr, record) = manager_with_task(
            &dir,
            "run the fleet [error: resume relaunch did not take] [error: no runtime came up]",
        )
        .await;

        mgr.clear_error_note(&record.id).await.expect("clear");

        let cleaned = mgr.get(&record.id).await.expect("record");
        assert_eq!(
            cleaned.task, "run the fleet",
            "a Running verdict must leave no stale failure in `tm ls`"
        );
        assert_eq!(
            cleaned.state, record.state,
            "clearing the note must not touch the verdict"
        );
    }

    #[tokio::test]
    async fn clear_error_note_leaves_a_clean_task_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mgr, record) = manager_with_task(&dir, "fix [#8233] now").await;

        mgr.clear_error_note(&record.id).await.expect("clear");

        assert_eq!(
            mgr.get(&record.id).await.expect("record").task,
            "fix [#8233] now",
            "a task carrying no error note must survive byte-for-byte"
        );
    }
}
