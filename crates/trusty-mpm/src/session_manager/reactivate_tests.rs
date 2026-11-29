//! Tests for `SessionManager::mark_reactivated` (#2023 component C).
//!
//! Why: `session_manager/tests.rs` is at the 1500-SLOC test cap; this
//! in-place-reactivation coverage lives here (mirroring `restart_tests.rs`)
//! so neither file grows past its limit.
//! What: proves `mark_reactivated` flips `Stopped`/`Decommissioned` (#2777) ->
//! `Active` WITHOUT ever calling `create_session`/`kill_session`, rejects a
//! non-reactivatable state, and (#2790) refuses the flip when the resolved
//! workspace no longer exists on disk (the real `decommission()` teardown
//! path, not just a harmless forced-state fixture).
//! Test: this file IS the test module; run with `cargo test -p trusty-mpm`.

use tempfile::TempDir;

use super::manager::ManagedError;
use super::record::{ManagedSessionId, ManagedSessionState};
use super::tests::make_manager;

/// `mark_reactivated` must flip a `Stopped` record back to `Active` WITHOUT
/// touching tmux at all (#2023 C) — the caller is about to `exec` `claude`
/// directly back into the SAME pane `mark_runtime_exited_stopped` (#2023 A)
/// left alive, so no `create_session`/`kill_session` call may occur.
///
/// Why: this is the daemon-side half of the bare-`tm` in-pane relaunch path;
/// unlike `resume` it must never recreate the tmux session.
/// What: creates a session, stops it (via `stop`, which DOES kill the pane —
/// irrelevant here, only the record's Stopped state matters), then calls
/// `mark_reactivated` and asserts the record is `Active` and that no
/// ADDITIONAL `create_session`/`kill_session` calls were made by
/// `mark_reactivated` itself.
/// Test: this function IS the test.
#[tokio::test]
async fn mark_reactivated_flips_stopped_to_active() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = TempDir::new().unwrap();
    let (mgr, fake) = make_manager(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(workspace_dir.path().to_owned()),
            None,
            Some(workspace_dir.path().to_owned()),
            None,
            None,
        )
        .await
        .expect("create");

    mgr.stop(&record.id).await.expect("stop");
    let kill_calls_before = fake.kill_calls.lock().unwrap().len();
    let create_calls_before = fake.create_cwd_calls.lock().unwrap().len();

    let reactivated = mgr.mark_reactivated(&record.id).await.expect("reactivate");
    assert_eq!(
        reactivated.state,
        ManagedSessionState::Active,
        "mark_reactivated must flip Stopped -> Active"
    );

    assert_eq!(
        fake.kill_calls.lock().unwrap().len(),
        kill_calls_before,
        "mark_reactivated must NEVER call kill_session (#2023 C)"
    );
    assert_eq!(
        fake.create_cwd_calls.lock().unwrap().len(),
        create_calls_before,
        "mark_reactivated must NEVER call create_session (#2023 C)"
    );

    let after = mgr.get(&record.id).await.unwrap();
    assert_eq!(after.state, ManagedSessionState::Active);
}

/// `mark_reactivated` must clear a lingering `claude_session_id` (#4337).
///
/// Why: a reactivation always precedes the client `exec`-ing a fresh `claude`
/// back into this SAME pane, so the id captured before the pane went idle is
/// guaranteed to belong to a conversation that already ended. Leaving it in
/// place would let the daemon's `SessionStart` correlation compare the
/// pane's brand-new top-level session against a dead id under the (narrower)
/// stale-transcript re-sync gate instead of taking the plain "no existing
/// id" path.
/// What: creates a session, stops it, sets `claude_session_id`, reactivates,
/// and asserts the reloaded record's id is `None`.
/// Test: this function IS the test.
#[tokio::test]
async fn mark_reactivated_clears_stale_claude_session_id() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(workspace_dir.path().to_owned()),
            None,
            Some(workspace_dir.path().to_owned()),
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_claude_session_id(&record.id, "uuid-pre-reactivate")
        .await
        .expect("set_claude_session_id");
    mgr.stop(&record.id).await.expect("stop");

    mgr.mark_reactivated(&record.id).await.expect("reactivate");

    let after = mgr.get(&record.id).await.unwrap();
    assert_eq!(
        after.claude_session_id, None,
        "mark_reactivated must clear claude_session_id (#4337)"
    );
}

/// `mark_reactivated` must also flip a `Decommissioned` record back to `Active`
/// IN PLACE, with no tmux mutation (#2777).
///
/// Why: after a session is decommissioned, its tmux pane can linger as a bare
/// shell printing "run `tm` to relaunch this session". When the operator does
/// exactly that from inside that pane, a switch-client reconnect to the session
/// they are already in is a no-op dead-end. Reviving the tombstone in place —
/// no `create_session`/`kill_session` — is the only non-destructive way to
/// honor that on-screen instruction (the pane survives to `exec` `claude`).
/// What: seeds a record, forces it `Decommissioned` via `set_workspace`, then
/// asserts `mark_reactivated` flips it to `Active` and calls neither
/// `create_session` nor `kill_session`.
/// Test: this function IS the test.
#[tokio::test]
async fn mark_reactivated_flips_decommissioned_to_active() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = TempDir::new().unwrap();
    let (mgr, fake) = make_manager(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(workspace_dir.path().to_owned()),
            None,
            Some(workspace_dir.path().to_owned()),
            None,
            None,
        )
        .await
        .expect("create");

    mgr.set_workspace(
        &record.id,
        workspace_dir.path().to_owned(),
        ManagedSessionState::Decommissioned,
    )
    .await
    .expect("force Decommissioned");

    let kill_calls_before = fake.kill_calls.lock().unwrap().len();
    let create_calls_before = fake.create_cwd_calls.lock().unwrap().len();

    let reactivated = mgr
        .mark_reactivated(&record.id)
        .await
        .expect("reactivate decommissioned");
    assert_eq!(
        reactivated.state,
        ManagedSessionState::Active,
        "mark_reactivated must flip Decommissioned -> Active (#2777)"
    );
    assert_eq!(
        fake.kill_calls.lock().unwrap().len(),
        kill_calls_before,
        "mark_reactivated must NEVER call kill_session"
    );
    assert_eq!(
        fake.create_cwd_calls.lock().unwrap().len(),
        create_calls_before,
        "mark_reactivated must NEVER call create_session"
    );
}

/// `mark_reactivated` must REFUSE to flip a `Decommissioned` record to
/// `Active` when the workspace it would resume into no longer exists on disk
/// (#2790 code-critic CRITICAL/MEDIUM) — proven through the REAL
/// `decommission_with_root` teardown path, not the harmless
/// `set_workspace`-forced fixture (which leaves `workspace_path` pointing at
/// an existing tempdir).
///
/// Why: `decommission()` unconditionally clears `workspace_path` to `None` on
/// tombstone, so `workspace_path` alone cannot tell the daemon whether the
/// directory was actually removed. The guard in `mark_reactivated` falls back
/// to the record's ORIGINAL spawn `cwd` — the same field the in-place-relaunch
/// CLI path resumes into — and must refuse the state flip when THAT directory
/// is gone, so a corrupted `Active` ghost record (workspace gone, state says
/// running) can never be committed to the store, regardless of caller.
/// What: creates an OWNED session whose `cwd`/`workspace_path` live inside a
/// managed root, decommissions it for REAL (the workspace is actually removed
/// from disk), then asserts `mark_reactivated` returns `InvalidState` and that
/// the persisted record is STILL `Decommissioned` (no state flip occurred).
/// Test: this function IS the test.
#[tokio::test]
async fn mark_reactivated_refuses_when_workspace_removed_by_decommission() {
    let dir = TempDir::new().unwrap();
    // #8935: the record's pane proves the live session is its own.
    let (mgr, _fake) = super::tests::make_manager_with_pane(&dir).await;

    // Workspace INSIDE a temp "managed root" so decommission's path-containment
    // guard (`is_safe_to_remove`) passes and the directory is actually deleted —
    // mirrors `manager_decommission_removes_workspace`'s setup.
    let managed_root = TempDir::new().unwrap();
    let workspace_path = managed_root.path().join("owner").join("repo").join("sess");
    std::fs::create_dir_all(&workspace_path).unwrap();

    let record = mgr
        .create_with_id(
            ManagedSessionId::new(),
            "task".into(),
            Some(workspace_path.clone()),
            None,
            Some(workspace_path.clone()),
            None,
            None,
            crate::runtime::RuntimeKind::default(),
            false,
            true, // owned: SM provisioned, so decommission actually removes it
        )
        .await
        .expect("create");

    let (tombstone, workspace_removed) = mgr
        .decommission_with_root(&record.id, managed_root.path(), None)
        .await
        .expect("decommission");
    assert!(
        workspace_removed,
        "precondition: the workspace must actually be removed from disk"
    );
    assert_eq!(tombstone.state, ManagedSessionState::Decommissioned);
    assert!(
        !workspace_path.exists(),
        "precondition: workspace directory must be gone from disk"
    );

    let err = mgr
        .mark_reactivated(&record.id)
        .await
        .expect_err("reactivating a session whose workspace is gone must fail");
    assert!(
        matches!(err, ManagedError::InvalidState(_, _)),
        "expected InvalidState, got {err:?}"
    );

    let after = mgr
        .get(&record.id)
        .await
        .expect("get after refused reactivate");
    assert_eq!(
        after.state,
        ManagedSessionState::Decommissioned,
        "the record must NOT be flipped to Active when its workspace is gone"
    );
}

/// `mark_reactivated` must reject any state other than `Stopped`/`Decommissioned`
/// — in particular it must not silently re-mark an already-`Active` session.
///
/// Why: this guards against a stray/duplicate reactivate call (e.g. two
/// bare-`tm` invocations racing in the same pane) silently succeeding twice.
/// What: creates and stops a session so it is `Stopped`, reactivates it once
/// (succeeds), then reactivates it AGAIN and asserts an `InvalidState` error.
/// Test: this function IS the test.
#[tokio::test]
async fn mark_reactivated_rejects_non_stopped() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(workspace_dir.path().to_owned()),
            None,
            Some(workspace_dir.path().to_owned()),
            None,
            None,
        )
        .await
        .expect("create");

    mgr.stop(&record.id).await.expect("stop");
    mgr.mark_reactivated(&record.id)
        .await
        .expect("first reactivate");

    let err = mgr
        .mark_reactivated(&record.id)
        .await
        .expect_err("reactivating an already-Active session must fail");
    assert!(
        matches!(err, ManagedError::InvalidState(_, _)),
        "expected InvalidState, got {err:?}"
    );
}

/// Why: `mark_reactivated` is the sole production `Decommissioned -> Active`
/// transition, so it is the only place a record can leave a terminal state
/// still carrying the `terminal_at` stamp the retention sweep reads. It used to
/// assign `record.state` directly, which left the stamp intact — inert while
/// the verdict short-circuits on `!is_terminal()`, but a documented invariant
/// that is false is how that becomes a live bug. This drives the REAL path, not
/// the setter in isolation.
/// What: decommissions a record through `decommission` (which stamps), asserts
/// the stamp is set, reactivates, and asserts it is cleared.
/// Test: this test.
#[tokio::test]
async fn mark_reactivated_clears_the_terminal_stamp() {
    let dir = TempDir::new().unwrap();
    let workspace_dir = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;

    let record = mgr
        .create(
            "task".into(),
            Some(workspace_dir.path().to_owned()),
            None,
            Some(workspace_dir.path().to_owned()),
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_workspace(
        &record.id,
        workspace_dir.path().to_owned(),
        ManagedSessionState::Decommissioned,
    )
    .await
    .expect("force Decommissioned");

    // Stamp it the way a real decommission does.
    let mut tombstoned = mgr.get(&record.id).await.expect("get");
    tombstoned.set_lifecycle_state(ManagedSessionState::Decommissioned, chrono::Utc::now());
    assert!(tombstoned.terminal_at.is_some(), "fixture is stamped");
    mgr.store
        .write()
        .await
        .upsert(tombstoned)
        .await
        .expect("persist stamp");

    let reactivated = mgr.mark_reactivated(&record.id).await.expect("reactivate");
    assert_eq!(reactivated.state, ManagedSessionState::Active);
    assert_eq!(
        reactivated.terminal_at, None,
        "a revived record must not keep its death time"
    );
    assert_eq!(
        mgr.get(&record.id).await.expect("get").terminal_at,
        None,
        "and the cleared stamp is what got persisted"
    );
}

/// A created session forced back to its front gate (`Provisioning`) in
/// `ws`, which tm does not own, so a decommission leaves it on disk.
async fn gated_session(mgr: &super::SessionManager, ws: &std::path::Path) -> ManagedSessionId {
    let record = mgr
        .create(
            "task".into(),
            Some(ws.to_owned()),
            None,
            Some(ws.to_owned()),
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_workspace(&record.id, ws.to_owned(), ManagedSessionState::Provisioning)
        .await
        .expect("force Provisioning");
    record.id
}

/// #9850: `mark_reactivated` refuses a record its front gate holds, and the
/// record keeps its state.
///
/// Why: the in-place relaunch (`bin/tm`) execs `claude` into the pane once
/// this returns, so a denied task revived here runs although nobody
/// approved it.
/// What: three holds, each built by production writers: a deny then the
/// deny route's own teardown (`Decommissioned`, what a successful deny
/// leaves), a deny then a stop (`Stopped`), and a decision still pending
/// then a stop (`Stopped`). Each reactivate is an `InvalidState` naming the
/// front gate.
/// Test: this test; the no-hold controls are
/// `mark_reactivated_still_revives_an_approved_front_gate_record`,
/// `mark_reactivated_flips_stopped_to_active` and
/// `mark_reactivated_flips_decommissioned_to_active`.
#[tokio::test]
async fn mark_reactivated_refuses_a_record_its_front_gate_holds() {
    use super::decision_tests::answer_front_gate;
    use super::record::StopCause;

    let dir = TempDir::new().unwrap();
    let ws: [TempDir; 3] = std::array::from_fn(|_| TempDir::new().unwrap());
    let (mgr, _fake) = super::tests::make_manager_with_pane(&dir).await;

    let decommissioned = gated_session(&mgr, ws[0].path()).await;
    answer_front_gate(&mgr, &decommissioned, true).await;
    mgr.decommission_denied_front_gate(&decommissioned)
        .await
        .expect("deny teardown");
    let stopped = gated_session(&mgr, ws[1].path()).await;
    answer_front_gate(&mgr, &stopped, true).await;
    mgr.stop_reporting(&stopped, StopCause::Deliberate)
        .await
        .expect("stop");
    let pending = gated_session(&mgr, ws[2].path()).await;
    mgr.set_pending_decision(&pending, "launch the task?", Some("yes"))
        .await
        .expect("ask");
    mgr.stop_reporting(&pending, StopCause::Deliberate)
        .await
        .expect("stop");
    assert!(ws[0].path().is_dir(), "the unowned workspace was removed");

    for (id, state) in [
        (decommissioned, ManagedSessionState::Decommissioned),
        (stopped, ManagedSessionState::Stopped),
        (pending, ManagedSessionState::Stopped),
    ] {
        assert_eq!(mgr.get(&id).await.expect("get").state, state);
        let refused = mgr.mark_reactivated(&id).await;
        assert!(
            matches!(&refused, Err(ManagedError::InvalidState(_, why)) if why.contains("front")),
            "{state:?}: a held record was reactivated: {refused:?}"
        );
        assert_eq!(mgr.get(&id).await.expect("get").state, state);
    }
}

/// #9850 (control): an approved front-gate answer is not a hold, so a
/// stopped record that carries one is still reactivated in place.
#[tokio::test]
async fn mark_reactivated_still_revives_an_approved_front_gate_record() {
    use super::decision_tests::answer_front_gate;
    use super::record::StopCause;

    let dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let (mgr, _fake) = super::tests::make_manager_with_pane(&dir).await;
    let id = gated_session(&mgr, ws.path()).await;
    answer_front_gate(&mgr, &id, false).await;
    mgr.stop_reporting(&id, StopCause::Deliberate)
        .await
        .expect("stop");

    let revived = mgr.mark_reactivated(&id).await.expect("reactivate");

    assert_eq!(revived.state, ManagedSessionState::Active);
}

/// A session with a conversation id, in `workspace`, for the #12012 rollback tests.
async fn session_with_conversation(
    mgr: &super::SessionManager,
    workspace: &std::path::Path,
) -> ManagedSessionId {
    let record = mgr
        .create(
            "task".into(),
            Some(workspace.to_owned()),
            None,
            Some(workspace.to_owned()),
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_claude_session_id(&record.id, "uuid-before")
        .await
        .expect("set_claude_session_id");
    record.id
}

/// #12012: rolling a reactivate back restores the Stopped record's
/// conversation id and stop cause, so the next relaunch resumes it.
/// Test: this function IS the test.
#[tokio::test]
async fn revert_reactivation_restores_the_conversation_and_stop_cause() {
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;
    let id = session_with_conversation(&mgr, workspace.path()).await;
    mgr.stop(&id).await.expect("stop");
    let prior = mgr.get(&id).await.expect("prior");
    assert!(prior.stop_cause.is_some(), "premise: stop records a cause");
    let marked = mgr.mark_reactivated(&id).await.expect("reactivate");

    let after = mgr
        .revert_reactivation(&prior, &marked)
        .await
        .expect("revert")
        .into_record();

    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.claude_session_id.as_deref(), Some("uuid-before"));
    assert_eq!(after.stop_cause, prior.stop_cause);
    let stored = mgr.get(&id).await.expect("stored");
    assert_eq!(stored.state, ManagedSessionState::Stopped, "persisted");
    assert_eq!(stored.claude_session_id.as_deref(), Some("uuid-before"));
}

/// #12012 (critic MEDIUM): an `Active` prior (the stale-Active reconcile
/// shape) rolls back to `Stopped` and still keeps the conversation id.
/// Test: this function IS the test. Fails if the id is restored only when
/// the target state equals `prior.state`.
#[tokio::test]
async fn revert_reactivation_from_an_active_prior_keeps_the_conversation() {
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;
    let id = session_with_conversation(&mgr, workspace.path()).await;
    mgr.set_workspace(
        &id,
        workspace.path().to_owned(),
        ManagedSessionState::Active,
    )
    .await
    .expect("set Active");
    let prior = mgr.get(&id).await.expect("prior");
    assert_eq!(prior.state, ManagedSessionState::Active, "premise");
    mgr.stop(&id).await.expect("stop");
    let marked = mgr.mark_reactivated(&id).await.expect("reactivate");

    let after = mgr
        .revert_reactivation(&prior, &marked)
        .await
        .expect("revert")
        .into_record();

    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.claude_session_id.as_deref(), Some("uuid-before"));
}

/// #12012: a record that already left `Active` (here, decommissioned) is
/// never overwritten by the rollback.
/// Test: this function IS the test.
#[tokio::test]
async fn revert_reactivation_leaves_a_record_that_left_active_alone() {
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;
    let id = session_with_conversation(&mgr, workspace.path()).await;
    mgr.stop(&id).await.expect("stop");
    let prior = mgr.get(&id).await.expect("prior");
    let marked = mgr.mark_reactivated(&id).await.expect("reactivate");
    mgr.set_workspace(
        &id,
        workspace.path().to_owned(),
        ManagedSessionState::Decommissioned,
    )
    .await
    .expect("decommission");

    let after = mgr
        .revert_reactivation(&prior, &marked)
        .await
        .expect("revert")
        .into_record();

    assert_eq!(after.state, ManagedSessionState::Decommissioned);
}

/// #12019 (critic HIGH 2): a rollback from an earlier attempt never undoes a
/// later reactivate of the same record.
/// Test: this function IS the test. Fails if the revert checks only that the
/// record reads `Active`.
#[tokio::test]
async fn revert_reactivation_never_undoes_a_later_reactivate_12019() {
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;
    let id = session_with_conversation(&mgr, workspace.path()).await;
    mgr.stop(&id).await.expect("stop");
    let prior = mgr.get(&id).await.expect("prior");
    let first = mgr.mark_reactivated(&id).await.expect("first reactivate");
    mgr.stop(&id).await.expect("stop again");
    mgr.mark_reactivated(&id).await.expect("second reactivate");

    let after = mgr
        .revert_reactivation(&prior, &first)
        .await
        .expect("revert")
        .into_record();

    assert_eq!(after.state, ManagedSessionState::Active);
    let stored = mgr.get(&id).await.expect("stored");
    assert_eq!(stored.state, ManagedSessionState::Active, "persisted");
}

/// #12019 (critic, fix bar): a decision that restamps `last_activity_at`
/// between the mark and the rollback does not end the attempt, so the
/// rollback still restores the prior state.
/// Test: this function IS the test. Fails if the revert keys its token on the
/// stored `last_activity_at`, where it returns the record `Active`.
#[tokio::test]
async fn revert_reactivation_rolls_back_after_a_pending_decision_restamp_12019() {
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let (mgr, _fake) = make_manager(&dir).await;
    let id = session_with_conversation(&mgr, workspace.path()).await;
    mgr.stop(&id).await.expect("stop");
    let prior = mgr.get(&id).await.expect("prior");
    let marked = mgr.mark_reactivated(&id).await.expect("reactivate");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    mgr.set_pending_decision(&id, "proceed?", None)
        .await
        .expect("decision");
    let restamped = mgr.get(&id).await.expect("restamped");
    assert_ne!(
        restamped.last_activity_at, marked.last_activity_at,
        "premise: the decision restamps the record"
    );

    let after = mgr
        .revert_reactivation(&prior, &marked)
        .await
        .expect("revert")
        .into_record();

    assert_eq!(after.state, ManagedSessionState::Stopped, "not rolled back");
    let stored = mgr.get(&id).await.expect("stored");
    assert_eq!(stored.state, ManagedSessionState::Stopped, "persisted");
    assert_eq!(stored.stop_cause, prior.stop_cause);
}
