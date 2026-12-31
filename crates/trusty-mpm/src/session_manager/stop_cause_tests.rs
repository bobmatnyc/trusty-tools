//! A stop somebody asked for is not undone by an automatic resume (#6194).
//!
//! Why: `Stopped` says the runtime is not running and nothing else, so both
//! automatic relaunch paths — the supervisor sweep and boot reconciliation —
//! treated an operator's `tmux kill-session` and `tm session stop` as sessions
//! to revive. Two leaked sessions killed at the tmux level came back within
//! seconds on 2026-08-23, and only `tm session decommission` (a terminal,
//! workspace-deleting state) made them stay down. These tests pin both
//! directions of the distinction the fix introduces.
//! What: the [`SessionRecord::is_auto_resumable`] matrix and its serde
//! back-compat, the three transitions that write a [`StopCause`]
//! (`stop`, `mark_runtime_exited_stopped`, `resume`), and the boot-reconcile
//! half of the auto-resume gate. Two siblings hold the rest, each where its
//! harness already lives: `supervisor::tests` covers the sweep
//! (`tick_never_resumes_a_deliberately_stopped_session`,
//! `tick_still_resumes_a_session_whose_runtime_exited`), and
//! `daemon::state::tests` covers the tmux-gone reaper's two cases
//! (`reap_marks_a_targeted_kill_deliberate`,
//! `reap_leaves_a_whole_server_loss_auto_resumable`).
//! Test: this file IS the test module; run `cargo test -p trusty-mpm`.

use std::sync::Arc;

use chrono::Utc;
use tempfile::TempDir;

use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord, StopCause};
use super::tests::FakeTmuxDriver;
use crate::runtime::RuntimeKind;
use crate::session_manager::SessionManager;
use crate::test_support::hermetic_temp_dir;

/// Build a record in a given state/cause, rooted at a real directory.
///
/// Why: `resume` existence-checks the workdir before it will respawn anything,
/// so a test that wants to observe a respawn must hand it a directory that is
/// genuinely on disk. A single builder keeps the 24-field literal out of every
/// test.
/// Test: used by every test in this module.
fn record_at(
    tmux_name: &str,
    workspace: &TempDir,
    state: ManagedSessionState,
    stop_cause: Option<StopCause>,
) -> SessionRecord {
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: tmux_name.into(),
        cwd: workspace.path().to_path_buf(),
        task: "stop-cause fixture".into(),
        state,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: Some(workspace.path().to_path_buf()),
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    }
}

/// Build a manager over a fake tmux with `record` already in its store.
///
/// `data_dir` is the store's own directory and must outlive the manager, so
/// the caller owns it.
async fn manager_with(
    data_dir: &TempDir,
    record: SessionRecord,
) -> (SessionManager, Arc<FakeTmuxDriver>) {
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(data_dir.path(), fake.clone())
        .await
        .expect("manager");
    mgr.store.write().await.upsert(record).await.expect("seed");
    (mgr, fake)
}

// ── The predicate ────────────────────────────────────────────────────────────

/// Only a `Stopped` record whose stop nobody asked for may be auto-resumed.
///
/// Why: this predicate is the single question both automatic relaunch paths
/// ask, so the whole state × cause matrix is pinned here rather than inferred
/// from the two call sites. The `Deliberate` rows are the defect: before #6194
/// they read `true` and the session came back.
/// Test: this function IS the test.
#[test]
fn only_a_stop_nobody_asked_for_is_auto_resumable() {
    let ws = hermetic_temp_dir();
    let cases = [
        (ManagedSessionState::Stopped, None, true),
        (
            ManagedSessionState::Stopped,
            Some(StopCause::Unexpected),
            true,
        ),
        (
            ManagedSessionState::Stopped,
            Some(StopCause::Deliberate),
            false,
        ),
        (ManagedSessionState::Active, None, false),
        (ManagedSessionState::Provisioning, None, false),
        (ManagedSessionState::Errored, None, false),
        (ManagedSessionState::Decommissioned, None, false),
        (
            ManagedSessionState::Deleted,
            Some(StopCause::Unexpected),
            false,
        ),
    ];
    for (state, cause, expected) in cases {
        let record = record_at("tm-matrix", &ws, state.clone(), cause);
        assert_eq!(
            record.is_auto_resumable(),
            expected,
            "state {state:?} with cause {cause:?} must read auto-resumable = {expected}"
        );
    }
}

/// A stopped session may be auto-resumed on every runtime but `tcode-micro`
/// (#13775).
///
/// Why: a micro run ends when its task ends, so relaunching it pays for the
/// same task again. Plain `tcode` must behave as it did before micro existed.
/// Test: this function IS the test.
#[test]
fn every_runtime_but_tcode_micro_is_auto_resumable() {
    let ws = hermetic_temp_dir();
    for (runtime, expected) in [
        (RuntimeKind::ClaudeCode, true),
        (RuntimeKind::Tcode, true),
        (RuntimeKind::TcodeMicro, false),
    ] {
        for cause in [None, Some(StopCause::Unexpected)] {
            let mut record = record_at("tm-runtime", &ws, ManagedSessionState::Stopped, cause);
            record.runtime = runtime;
            assert_eq!(
                record.is_auto_resumable(),
                expected,
                "{runtime:?} stopped with cause {cause:?}"
            );
        }
    }
}

/// A record persisted before this field existed keeps its old behavior.
///
/// Why: the store is a live file full of pre-#6194 rows. They must load — the
/// daemon reads the whole store on boot and a deserialize failure loses the
/// fleet — and they must load as auto-resumable, because that is what those
/// records did before the field existed. Silently flipping them to "left down"
/// would strand every stopped session on the first daemon boot after upgrade.
/// Test: this function IS the test.
#[test]
fn legacy_record_without_stop_cause_deserializes_as_auto_resumable() {
    let ws = hermetic_temp_dir();
    let mut record = record_at("tm-legacy", &ws, ManagedSessionState::Stopped, None);
    record.stop_cause = Some(StopCause::Deliberate);

    let mut json: serde_json::Value = serde_json::to_value(&record).expect("serialize");
    assert!(
        json.get("stop_cause").is_some(),
        "the field must round-trip when it is set"
    );
    json.as_object_mut()
        .expect("object")
        .remove("stop_cause")
        .expect("field present before removal");

    let legacy: SessionRecord = serde_json::from_value(json).expect(
        "a record written before stop_cause existed must still deserialize — the daemon reads \
         the whole store on boot",
    );
    assert_eq!(legacy.stop_cause, None);
    assert!(
        legacy.is_auto_resumable(),
        "a legacy stopped record must keep the auto-resume behavior it already had"
    );
}

// ── The transitions that write a cause ───────────────────────────────────────

/// `stop` records that the stop was asked for.
///
/// Why: `stop` is the one path every "end this session" request reaches — `tm
/// session stop`, the HTTP and MCP stop routes, the idle auto-stop, and the
/// reaper that finds a record's tmux target gone while the daemon watched. One
/// write here covers all of them.
/// Test: this function IS the test.
#[tokio::test]
async fn stop_records_deliberate_cause() {
    let ws = hermetic_temp_dir();
    let record = record_at("tm-stopped", &ws, ManagedSessionState::Active, None);
    let id = record.id;
    let data = hermetic_temp_dir();
    let (mgr, _fake) = manager_with(&data, record).await;

    let stopped = mgr.stop(&id).await.expect("stop");
    assert_eq!(stopped.state, ManagedSessionState::Stopped);
    assert_eq!(stopped.stop_cause, Some(StopCause::Deliberate));
    assert!(
        !stopped.is_auto_resumable(),
        "an explicit stop that an automatic resume can undo is the #6194 defect"
    );
    // Persisted, not just returned — the supervisor and the boot reconcile both
    // read the store, never this return value.
    assert_eq!(
        mgr.get(&id).await.expect("reload").stop_cause,
        Some(StopCause::Deliberate)
    );
}

/// A runtime that exited on its own records an unrequested stop.
///
/// Why: this is the case auto-resume exists for, and the fix must not disable
/// it. The pane is still alive and nothing asked for the stop, so the session
/// stays a relaunch candidate.
/// Test: this function IS the test.
#[tokio::test]
async fn runtime_exit_records_unexpected_cause() {
    let ws = hermetic_temp_dir();
    let record = record_at("tm-exited", &ws, ManagedSessionState::Active, None);
    let id = record.id;
    let data = hermetic_temp_dir();
    let (mgr, _fake) = manager_with(&data, record).await;

    let stopped = mgr
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("runtime-exit reconcile");
    assert_eq!(stopped.state, ManagedSessionState::Stopped);
    assert_eq!(stopped.stop_cause, Some(StopCause::Unexpected));
    assert!(stopped.is_auto_resumable());
}

/// Resuming a deliberately stopped session clears the cause.
///
/// Why: two things at once. An operator's own `tm session resume` must still
/// revive a session they stopped — the gate is on AUTOMATIC resume, not on
/// resume — and once it is running again the reason it last stopped no longer
/// describes it, so a later crash is auto-resumable as usual.
/// Test: this function IS the test.
#[tokio::test]
async fn resume_clears_the_stop_cause() {
    let ws = hermetic_temp_dir();
    let record = record_at(
        "tm-resumed",
        &ws,
        ManagedSessionState::Stopped,
        Some(StopCause::Deliberate),
    );
    let id = record.id;
    let data = hermetic_temp_dir();
    let (mgr, _fake) = manager_with(&data, record).await;

    let resumed = mgr.resume(&id).await.expect(
        "an explicit resume must still revive a deliberately stopped session — only the \
         automatic paths are gated",
    );
    assert_eq!(resumed.state, ManagedSessionState::Active);
    assert_eq!(resumed.stop_cause, None);
}

// ── The boot-reconcile half of the gate ──────────────────────────────────────

/// A deliberate stop survives a daemon restart.
///
/// Why: the supervisor gate alone would leave the defect reachable one boot
/// later. Boot reconciliation visits `Stopped` records too, and its gone arm
/// re-queued every one of them for auto-resume — so a session the operator
/// killed came back the next time the daemon started. `create_cwd_calls` is the
/// load-bearing assertion: against the pre-fix code the record reads `Active`
/// at the end anyway, because auto-resume respawned it.
/// Test: this function IS the test.
#[tokio::test]
async fn boot_reconcile_never_requeues_a_deliberately_stopped_session() {
    let ws = hermetic_temp_dir();
    let record = record_at(
        "tm-killed",
        &ws,
        ManagedSessionState::Stopped,
        Some(StopCause::Deliberate),
    );
    let id = record.id;
    let data = hermetic_temp_dir();
    let (mgr, fake) = manager_with(&data, record).await;

    // No live tmux session by this name — the operator killed it.
    mgr.reconcile_on_boot(true).await.expect("reconcile");

    let created = fake.create_cwd_calls.lock().unwrap().clone();
    assert!(
        created.is_empty(),
        "boot reconciliation respawned a session the operator had killed: {created:?}"
    );
    let after = mgr.get(&id).await.expect("reload");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(
        after.stop_cause,
        Some(StopCause::Deliberate),
        "the gone arm must keep a cause an earlier stop already recorded, not overwrite it"
    );
}

/// A session lost while the daemon was down is still restored, END TO END.
///
/// Why: the other direction. After a reboot every session's tmux target is
/// gone and nothing recorded a cause, which is precisely what `auto_resume`
/// was built to restore. The fix must not turn that into a fleet that stays
/// down.
///
/// #8233: boot reconcile no longer resumes inline — it runs INSIDE the
/// daemon's `session_manager()` initialisation, before a runtime relauncher can
/// be installed, so resuming there would mark the record `Active` behind a pane
/// with nothing in it. It marks the session `Stopped` and the supervisor's very
/// next sweep does the real resume. That hand-off is what has to work, so this
/// drives BOTH halves and asserts the session ends up relaunched through the
/// runtime adapter, not merely deferred.
/// Test: this function IS the test.
#[tokio::test]
async fn boot_reconcile_still_auto_resumes_a_session_lost_with_the_daemon() {
    let ws = hermetic_temp_dir();
    let record = record_at("tm-rebooted", &ws, ManagedSessionState::Active, None);
    let id = record.id;
    let data = hermetic_temp_dir();
    let (mgr, fake) = manager_with(&data, record).await;
    let mgr = Arc::new(mgr);

    // Half one: boot reconcile sees the tmux target gone and stops the record
    // without attributing a cause, which is what makes it auto-resumable.
    let report = mgr.reconcile_on_boot(true).await.expect("reconcile");
    assert_eq!(report.stopped, vec![id.to_string()]);
    assert_eq!(
        mgr.get(&id).await.expect("reload").state,
        ManagedSessionState::Stopped,
        "the record is handed to the auto-resume sweep as Stopped, never left Active"
    );

    // Half two: the daemon's auto-resume sweep (#10356), with the runtime
    // relauncher the daemon installs, actually brings it back.
    let relauncher = Arc::new(CountingRelauncher::default());
    assert!(mgr.install_relauncher(relauncher.clone()));
    let cfg = crate::supervisor::SupervisorConfig {
        auto_resume: true,
        classify_idle: false,
        ..Default::default()
    };
    let tick = crate::supervisor::resume_sweep(&mgr, &cfg).await;

    assert_eq!(
        tick.resumed,
        vec![id.to_string()],
        "the daemon's sweep must pick up what boot reconcile deferred to it"
    );
    assert_eq!(
        relauncher.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "and the restore must go through the runtime adapter, not just recreate a pane"
    );
    let created = fake.create_cwd_calls.lock().unwrap().clone();
    assert_eq!(
        created.len(),
        1,
        "an unattributed disappearance is the post-reboot restore auto-resume exists for: \
         {created:?}"
    );
    assert_eq!(created[0].1, ws.path().to_string_lossy());
    let after = mgr.get(&id).await.expect("reload");
    assert_eq!(after.state, ManagedSessionState::Active);
    assert_eq!(
        after.stop_cause, None,
        "a resumed session carries no stop cause"
    );
}

/// Boot reconciliation relaunches a lost Claude Code or `tcode` session and
/// never a lost `tcode-micro` one (#13775).
///
/// Why: with a relauncher installed, boot reconcile resumes inline instead of
/// handing over to the sweep, so it needs its own proof.
/// Test: this function IS the test.
#[tokio::test]
async fn boot_reconcile_relaunches_tcode_but_never_tcode_micro() {
    for (runtime, relaunches) in [
        (RuntimeKind::ClaudeCode, 1),
        (RuntimeKind::Tcode, 1),
        (RuntimeKind::TcodeMicro, 0),
    ] {
        let ws = hermetic_temp_dir();
        let mut record = record_at("tm-lost", &ws, ManagedSessionState::Active, None);
        record.runtime = runtime;
        let id = record.id;
        let data = hermetic_temp_dir();
        let (mgr, fake) = manager_with(&data, record).await;
        let relauncher = Arc::new(CountingRelauncher::default());
        assert!(mgr.install_relauncher(relauncher.clone()));

        mgr.reconcile_on_boot(true).await.expect("reconcile");

        let calls = relauncher.calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(calls, relaunches, "{runtime:?}");
        let created = fake.create_cwd_calls.lock().unwrap().len();
        assert_eq!(created, relaunches, "{runtime:?}: panes created");
        let expected = if relaunches == 1 {
            ManagedSessionState::Active
        } else {
            ManagedSessionState::Stopped
        };
        assert_eq!(mgr.get(&id).await.expect("reload").state, expected);
    }
}

/// A relauncher that succeeds and counts, standing in for the daemon's.
/// #9017: shared with `architect_tests.rs`'s restart tests.
#[derive(Default)]
pub(super) struct CountingRelauncher {
    pub(super) calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::session_manager::relaunch::RuntimeRelauncher for CountingRelauncher {
    async fn relaunch(&self, _record: &SessionRecord) -> Result<(), String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

// ── #13833: a finished one-shot run ──────────────────────────────────────────

/// Boot reconcile never runs a finished `tcode` run again, on either arm.
///
/// Why: with a relauncher installed boot reconcile resumes inline, and before
/// #13833 only the false `errored` launch mark kept a finished run out of it.
/// What: a record carrying `Completed` whose tmux session is gone is stopped and
/// left down; one already `Stopped`, whose session is live, keeps `Completed`
/// while it is re-adopted, so the reaper's later stop keeps it too. The live
/// record is not seeded `Active`: the store keeps the cause of an unchanged
/// state by itself, and would hide a reconcile that clears it.
/// Test: this function IS the test.
#[tokio::test]
async fn boot_reconcile_never_reruns_a_finished_tcode_run() {
    for live in [false, true] {
        let ws = hermetic_temp_dir();
        let completed = Some(StopCause::Completed);
        // #13833: `Stopped`, so that only reconcile's own guard keeps the cause.
        let before = if live {
            ManagedSessionState::Stopped
        } else {
            ManagedSessionState::Active
        };
        let mut record = record_at("tm-finished", &ws, before, completed);
        record.runtime = crate::runtime::RuntimeKind::Tcode;
        let id = record.id;
        let data = hermetic_temp_dir();
        let (mgr, fake) = manager_with(&data, record).await;
        if live {
            fake.seeded_names.lock().unwrap().push("tm-finished".into());
        }
        let relauncher = Arc::new(CountingRelauncher::default());
        assert!(mgr.install_relauncher(relauncher.clone()));

        mgr.reconcile_on_boot(true).await.expect("reconcile");

        let calls = relauncher.calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(calls, 0, "live: {live}");
        assert!(
            fake.create_cwd_calls.lock().unwrap().is_empty(),
            "live: {live}"
        );
        let after = mgr.get(&id).await.expect("reload");
        assert_eq!(after.stop_cause, completed, "live: {live}");
        let state = if live {
            ManagedSessionState::Active
        } else {
            ManagedSessionState::Stopped
        };
        assert_eq!(after.state, state, "live: {live}");
    }
}

/// A run cut off before it could report is still resumed, while the reaper's
/// stop of a finished run keeps `Completed` and the run stays down.
///
/// Why: the finish fact must tell a clean finish apart from a crash, a kill or
/// a reboot, never switch auto-resume off for `tcode`.
/// What: two Active `tcode` records go through the runtime-exit reaper; only
/// the one that reported `Completed` first keeps it, and the sweep relaunches
/// the other one alone. The boot-reconcile half of a crash is
/// `boot_reconcile_still_auto_resumes_a_session_lost_with_the_daemon`.
/// Test: this function IS the test.
#[tokio::test]
async fn a_run_cut_off_by_a_crash_is_still_resumed() {
    let ws = hermetic_temp_dir();
    let data = hermetic_temp_dir();
    let fake = FakeTmuxDriver::new();
    let mgr = Arc::new(
        SessionManager::new(data.path(), fake.clone())
            .await
            .expect("manager"),
    );
    let mut ids = Vec::new();
    for (name, cause) in [
        ("tm-crashed", None),
        ("tm-done", Some(StopCause::Completed)),
    ] {
        let mut record = record_at(name, &ws, ManagedSessionState::Active, cause);
        record.runtime = crate::runtime::RuntimeKind::Tcode;
        ids.push(record.id);
        mgr.store.write().await.upsert(record).await.expect("seed");
    }
    let (crashed, done) = (ids[0], ids[1]);

    let stopped = mgr
        .mark_runtime_exited_stopped(&crashed)
        .await
        .expect("reap");
    assert_eq!(stopped.stop_cause, Some(StopCause::Unexpected));
    let stopped = mgr.mark_runtime_exited_stopped(&done).await.expect("reap");
    assert_eq!(stopped.stop_cause, Some(StopCause::Completed));
    assert_eq!(stopped.state, ManagedSessionState::Stopped);

    let relauncher = Arc::new(CountingRelauncher::default());
    assert!(mgr.install_relauncher(relauncher.clone()));
    let cfg = crate::supervisor::SupervisorConfig {
        auto_resume: true,
        classify_idle: false,
        ..Default::default()
    };
    let tick = crate::supervisor::resume_sweep(&mgr, &cfg).await;

    assert_eq!(tick.resumed, vec![crashed.to_string()]);
    assert_eq!(
        relauncher.calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let after = mgr.get(&done).await.expect("reload");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.stop_cause, Some(StopCause::Completed));
}

/// Run one plain `tcode` record through its exit report, the runtime-exit
/// reaper, a sweep and boot reconcile; return it as the reaper left it and the
/// relaunches the sweep and the reconcile made (#13833).
///
/// What: `exit` is the status the pane reported, `None` when the pane died with
/// the run and reported nothing.
async fn reap_and_sweep(exit: Option<i32>) -> (SessionRecord, usize) {
    let ws = hermetic_temp_dir();
    let data = hermetic_temp_dir();
    let mut record = record_at("tm-run", &ws, ManagedSessionState::Active, None);
    record.runtime = RuntimeKind::Tcode;
    let id = record.id;
    let (mgr, _fake) = manager_with(&data, record).await;
    let mgr = Arc::new(mgr);
    if let Some(status) = exit {
        super::run_finished::record_run_finished(data.path(), &id.to_string(), status)
            .await
            .expect("the report runs");
    }
    let stopped = mgr.mark_runtime_exited_stopped(&id).await.expect("reap");
    let relauncher = Arc::new(CountingRelauncher::default());
    assert!(mgr.install_relauncher(relauncher.clone()));
    let cfg = crate::supervisor::SupervisorConfig {
        auto_resume: true,
        classify_idle: false,
        ..Default::default()
    };
    let calls = || relauncher.calls.load(std::sync::atomic::Ordering::SeqCst);

    let tick = crate::supervisor::resume_sweep(&mgr, &cfg).await;
    assert_eq!(tick.resumed.len(), calls(), "exit {exit:?}");
    if calls() == 0 {
        mgr.reconcile_on_boot(true).await.expect("reconcile");
    }
    (stopped, calls())
}

/// Assert that a run which ended by itself with `status` stays down and is not
/// recorded as a clean finish.
async fn assert_ended_in_error(status: i32) {
    let (stopped, relaunches) = reap_and_sweep(Some(status)).await;
    assert_eq!(relaunches, 0, "exit {status} was run again");
    assert_eq!(stopped.state, ManagedSessionState::Stopped);
    assert_ne!(stopped.stop_cause, Some(StopCause::Completed));
    assert!(!stopped.is_auto_resumable());
}

/// #13833: `tcode` exit status 3 is never started again automatically.
#[tokio::test]
async fn a_tcode_run_that_ended_with_a_provider_error_is_not_resumed() {
    assert_ended_in_error(3).await;
}

/// #13833: `tcode` exit status 5 is never started again automatically.
#[tokio::test]
async fn a_tcode_run_that_hit_its_deadline_is_not_resumed() {
    assert_ended_in_error(5).await;
}

/// #13833: `tcode` exit status 6 is never started again automatically.
#[tokio::test]
async fn a_tcode_run_that_hit_its_turn_cap_is_not_resumed() {
    assert_ended_in_error(6).await;
}

/// #13833: a run whose pane died with it, a killed `tcode` (137), and every
/// status that is no run end are resumed as before.
#[tokio::test]
async fn a_cut_off_tcode_run_is_still_resumed() {
    for exit in [None, Some(137), Some(1), Some(2), Some(4)] {
        let (stopped, relaunches) = reap_and_sweep(exit).await;
        assert_eq!(stopped.stop_cause, Some(StopCause::Unexpected), "{exit:?}");
        assert_eq!(relaunches, 1, "{exit:?}");
    }
}

/// #13833: `tm session ls` and `tm session status` mark a run that ended in
/// error, and show nothing on one that finished cleanly.
#[test]
fn summary_says_a_run_ended_in_error() {
    use crate::daemon::managed_routes::summary::record_to_summary;

    let ws = hermetic_temp_dir();
    for (cause, marked) in [
        (StopCause::Completed, false),
        (StopCause::EndedInError, true),
    ] {
        let record = record_at("tm-run", &ws, ManagedSessionState::Stopped, Some(cause));
        let note = record_to_summary(&record).auto_resume_parked;
        assert_eq!(note.is_some(), marked, "{cause:?}: {note:?}");
        assert_eq!(note.as_deref(), record.ended_in_error_reason());
        assert_eq!(record.auto_resume_park_reason(), None, "{cause:?}");
    }
}
