//! The in-place reactivate reactivates the bound project and unparks its
//! index (#12012).
//!
//! Why: bare `tm` in a managed pane relaunches through
//! `POST .../{id}/reactivate`, not spawn or resume, so it owes the same two
//! project steps (#10988, #10989) and must never answer an error while the
//! record reads `Active`.
//! What: decommissions project `widget` against a stateful trusty-search
//! stand-in (the `resume_restore_tests` rig), then drives `reactivate_core`
//! and asserts on the project row, the park and the session record.
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use super::super::resume_restore_tests::{bound_session, decommission};
use super::{ReactivateQuery, reactivate_core};
use crate::daemon::rpc::managed::outcome::{RouteBody, RouteOutcome};
use crate::daemon::state::DaemonState;
use crate::project::Project;
use crate::session_manager::index_restore::METHOD_MAP;
use crate::session_manager::index_restore::METHOD_UNPARK;
use crate::session_manager::index_restore::tests::{Parked, row, stateful_search};
use crate::session_manager::index_shutdown::tests::{Answer, Rig, healthy_memory, rig};
use crate::session_manager::{ManagedSessionId, ManagedSessionState};
use crate::uds_mock::RpcError;

/// Run the in-place reactivate for `id` with no caller pane.
async fn reactivate(state: &Arc<DaemonState>, id: &ManagedSessionId) -> RouteOutcome {
    reactivate_core(state, &id.to_string(), &ReactivateQuery::default()).await
}

/// Whether project `name` reads decommissioned or archived.
async fn retired(state: &Arc<DaemonState>, name: &str) -> bool {
    let p = state
        .project_registry()
        .await
        .get(name)
        .await
        .expect("project row");
    p.is_decommissioned() || p.is_archived()
}

async fn session_state(state: &Arc<DaemonState>, id: &ManagedSessionId) -> ManagedSessionState {
    state
        .session_manager()
        .await
        .get(id)
        .await
        .expect("record")
        .state
}

/// #12012 AC1+AC2: a successful in-place reactivate of a session bound
/// to a decommissioned project clears the project's retired stamps and
/// unparks its index.
/// Test: this function IS the test. Fails if `reactivate_core` only flips the
/// record (the pre-#12012 behavior).
#[tokio::test]
async fn an_inplace_reactivate_reactivates_the_bound_project_and_unparks_its_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(rig.search_socket());
    assert!(retired(&state, "widget").await, "premise: decommissioned");

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 200, "{got:?}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Active
    );
    assert!(
        !retired(&state, "widget").await,
        "the bound project still reads decommissioned"
    );
    assert!(
        parked.lock().expect("parked").is_empty(),
        "the reactivate left the decommission park in place: {:?}",
        rig.methods()
    );
    assert!(rig.methods().contains(&format!("search:{METHOD_UNPARK}")));
}

/// #14511 criterion 3: an in-place relaunch of a session with no stored
/// conversation says so on the wire summary `tm session ls` reads.
/// Test: this function IS the test.
#[tokio::test]
async fn an_inplace_relaunch_without_a_stored_id_says_so_14511() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let mgr = state.session_manager().await;
    let _ = mgr.index_restore_socket.set(rig.search_socket());

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 200, "{got:?}");
    let record = mgr.get(&id).await.expect("record");
    let summary = super::super::record_to_summary(&record);
    let json = serde_json::to_value(summary).expect("summary json");
    let notice = json["conversation_lost"].as_str().unwrap_or_default();
    assert!(notice.contains("no conversation id was stored"), "{json}");
}

/// #12012 AC1: a decommissioned project the session does not bind
/// to stays decommissioned.
/// Test: this function IS the test. Fails if the reactivate clears every
/// decommissioned project rather than the bound one.
#[tokio::test]
async fn an_inplace_reactivate_leaves_an_unbound_decommissioned_project_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let registry = state.project_registry().await;
    registry
        .register(Project {
            name: "gadget".into(),
            repo_url: "https://github.com/acme/gadget".into(),
            default_branch: "main".into(),
            stack_hint: None,
            tags: vec![],
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: None,
            commit_email: None,
            worktree: None,
            project_key: Some("acme/gadget".into()),
            decommissioned_at: None,
            archived_at: None,
            registered_via: None,
        })
        .await
        .expect("register gadget");
    let gadget_rig = rig_for_unbound(&state).await;
    assert!(
        retired(&state, "gadget").await,
        "premise: gadget decommissioned"
    );
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(rig.search_socket());

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 200, "{got:?}");
    assert!(!retired(&state, "widget").await);
    assert!(
        retired(&state, "gadget").await,
        "an unbound decommissioned project was reactivated"
    );
    drop(gadget_rig);
}

/// Decommission `gadget`, which no session binds to.
async fn rig_for_unbound(state: &Arc<DaemonState>) -> Rig {
    let parked: Parked = Arc::default();
    let rig = rig(stateful_search(&parked), healthy_memory()).await;
    state
        .session_manager()
        .await
        .decommission_project_with(
            &*state.project_registry().await,
            "gadget",
            Ok(rig.capability()),
        )
        .await
        .expect("decommission gadget");
    rig
}

/// #12012 AC2 plus the rollback ruling (Fail-Open Check): an unpark the
/// search daemon refuses is the route's error, and the record is rolled back off `Active`
/// so the client never execs into a ghost.
/// Test: this function IS the test. Fails if the restore error is dropped, or
/// the route answers an error with the record still `Active`.
#[tokio::test]
async fn a_failed_unpark_rolls_the_reactivate_back_to_stopped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _decommission_rig = decommission(&state, &id, &parked).await;
    let refuse_unpark: Answer = Arc::new(|m: &str, _: &serde_json::Value| match m {
        METHOD_MAP => Ok(serde_json::json!({
            "parked": [row("widget-idx", "acme/widget", "decommissioned")]
        })),
        _ => Err(RpcError::new(-32603, "project map unwritable")),
    });
    let failing = rig(refuse_unpark, healthy_memory()).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(failing.search_socket());

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 500, "{got:?}");
    let body = format!("{:?}", got.body);
    assert!(
        body.contains("widget-idx") && body.contains("still parked"),
        "{body}"
    );
    assert!(body.contains("rolled back to stopped"), "{body}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Stopped,
        "an error return left the session record Active"
    );
}

/// #12012 AC2 plus the rollback ruling: a project-registry failure is the
/// route's error, the index step never runs, and the record is rolled back.
/// Test: this function IS the test. Fails if a registry failure is dropped or
/// leaves the record `Active`.
#[tokio::test]
async fn a_failed_project_reactivation_rolls_the_reactivate_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(rig.search_socket());
    let projects = crate::project::registry_data_dir_under(&dir.path().join("framework"))
        .join("projects.json");
    std::fs::write(&projects, "{ not json").expect("corrupt the registry");

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 500, "{got:?}");
    let body = format!("{:?}", got.body);
    assert!(body.contains("could not be reactivated"), "{body}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Stopped
    );
    assert!(
        !rig.methods().contains(&format!("search:{METHOD_UNPARK}")),
        "the index step ran after the project step failed"
    );
}

/// #12012 AC3: a refused reactivate (workspace gone) leaves the
/// project decommissioned and the index parked.
/// Test: this function IS the test. Fails if the project steps run before the
/// reactivate's own refusal.
#[tokio::test]
async fn a_refused_inplace_reactivate_leaves_the_project_and_index_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(rig.search_socket());
    std::fs::remove_dir_all(dir.path().join("ws")).expect("remove workspace");

    let got = reactivate(&state, &id).await;

    assert_eq!(got.status, 409, "{got:?}");
    assert!(
        retired(&state, "widget").await,
        "a refusal reactivated the project"
    );
    assert_eq!(
        parked.lock().expect("parked").len(),
        1,
        "a refusal unparked the index"
    );
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Stopped
    );

    let unknown = reactivate(&state, &ManagedSessionId::new()).await;
    assert_eq!(unknown.status, 404, "{unknown:?}");
    assert!(retired(&state, "widget").await);
}

/// How long the stub trusty-search takes to confirm an unpark: past the
/// pre-fix client budget (`bin/tm`'s 2 s `PROBE_TIMEOUT`).
const SLOW_UNPARK: Duration = Duration::from_secs(3);

/// A trusty-search whose map lists `widget-idx` as decommission-parked and
/// whose unpark answers only after [`SLOW_UNPARK`] (an index reload).
async fn slow_unpark_search() -> crate::uds_mock::MockUdsDaemon {
    unpark_search_after(SLOW_UNPARK, true).await
}

/// [`slow_unpark_search`] with its delay, and whether the unpark confirms.
async fn unpark_search_after(delay: Duration, confirms: bool) -> crate::uds_mock::MockUdsDaemon {
    crate::uds_mock::spawn(move |method, _params| {
        let method = method.to_string();
        Box::pin(async move {
            match method.as_str() {
                METHOD_MAP => Ok(serde_json::json!({
                    "parked": [row("widget-idx", "acme/widget", "decommissioned")]
                })),
                METHOD_UNPARK => {
                    tokio::time::sleep(delay).await;
                    Ok(serde_json::json!({ "unparked": confirms, "reindex_queued": confirms }))
                }
                _ => Ok(serde_json::json!({})),
            }
        })
    })
    .await
}

/// Wait up to `bound` for `id`'s record to leave `Active`; answers its state.
async fn state_after_settling(
    state: &Arc<DaemonState>,
    id: &ManagedSessionId,
    bound: Duration,
) -> ManagedSessionState {
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        let now = session_state(state, id).await;
        if now != ManagedSessionState::Active || tokio::time::Instant::now() >= deadline {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// #12012 (critic HIGH): a client that gives up on a slow unpark drops the
/// route mid-step. The record must still end up off `Active`, since that
/// client never execs.
/// Test: this function IS the test. Fails if the post-mark steps run inside
/// the route future, where the drop skips the rollback.
#[tokio::test]
async fn a_client_that_gives_up_on_a_slow_unpark_never_leaves_the_record_active() {
    abandon_a_slow_reactivate_and_expect_stopped().await;
}

/// #12046: the departed-client rollback must run when WARN is off. A
/// process-global registry (raised by `enable_event_capture` elsewhere in this
/// binary) admits WARN, so this test raises it too and then scopes a no-op
/// subscriber over the reactivate.
/// Test: this function IS the test. Fails if the rollback is a `tracing::warn!`
/// argument, which a disabled event never evaluates.
#[tokio::test]
async fn an_abandoned_reactivate_rolls_back_with_tracing_off() {
    crate::test_support::enable_event_capture();
    let _off = tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::default());
    assert!(
        !tracing::enabled!(tracing::Level::WARN),
        "premise: WARN is off on this thread"
    );
    abandon_a_slow_reactivate_and_expect_stopped().await;
}

/// Drop a reactivate whose unpark outlasts a 2 s client, then assert the
/// record settles on `Stopped`.
async fn abandon_a_slow_reactivate_and_expect_stopped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _decommission_rig = decommission(&state, &id, &parked).await;
    let search = slow_unpark_search().await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(search.socket().to_path_buf());

    let gave_up = tokio::time::timeout(Duration::from_secs(2), reactivate(&state, &id)).await;
    assert!(
        gave_up.is_err(),
        "premise: the 2 s client budget expires first"
    );

    assert_eq!(
        state_after_settling(&state, &id, SLOW_UNPARK * 4).await,
        ManagedSessionState::Stopped,
        "an abandoned reactivate left the session record Active"
    );
}

/// #12012 (critic HIGH): steps slower than the daemon's own budget fail the
/// route with a named timeout, and the record is rolled back.
/// Test: this function IS the test. Fails if the steps are unbounded or a
/// timeout leaves the record `Active`.
#[tokio::test]
async fn an_unpark_slower_than_the_daemon_budget_fails_and_rolls_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _decommission_rig = decommission(&state, &id, &parked).await;
    let search = slow_unpark_search().await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(search.socket().to_path_buf());

    let got = super::reactivate_core_within(
        &state,
        &id.to_string(),
        &ReactivateQuery::default(),
        Duration::from_millis(300),
    )
    .await;

    assert_eq!(got.status, 500, "{got:?}");
    let body = format!("{:?}", got.body);
    assert!(body.contains("did not come back within"), "{body}");
    assert!(body.contains("rolled back to stopped"), "{body}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Stopped
    );
}

/// #12019 AC1+AC2: a `tm` client that hangs up on the daemon SOCKET during a
/// slow unpark leaves the record rolled back off `Active` by the route itself,
/// with its prior stop cause kept (no runtime death recorded).
/// Test: this function IS the test. Drives the real `managed::register` router
/// through `handle_connection`; fails if `mpm.managed.reactivate` is not marked
/// `mark_cancel_on_hangup`, where the route runs on and answers 200 into the
/// dead socket.
#[tokio::test]
async fn a_socket_hangup_during_a_slow_unpark_rolls_the_reactivate_back_12019() {
    use tokio::io::AsyncWriteExt as _;
    use trusty_common::uds::server::{
        RpcRouter, RpcServeOptions, RpcServerError, handle_connection,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _decommission_rig = decommission(&state, &id, &parked).await;
    let search = slow_unpark_search().await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(search.socket().to_path_buf());
    let before = state
        .session_manager()
        .await
        .get(&id)
        .await
        .expect("record");
    assert_eq!(before.state, ManagedSessionState::Stopped, "premise");

    let router = Arc::new(crate::daemon::rpc::managed::register(
        RpcRouter::new(),
        &state,
    ));
    let (server, mut client) = tokio::net::UnixStream::pair().expect("socket pair");
    let served = tokio::spawn(handle_connection(
        server,
        router,
        RpcServeOptions::default(),
    ));
    let mut frame = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "mpm.managed.reactivate",
        "params": { "id": id.to_string() }
    }))
    .expect("serialize frame");
    frame.push(b'\n');
    client.write_all(&frame).await.expect("write frame");
    client.shutdown().await.expect("half-close");

    // Hang up once the record is marked Active, while the unpark still waits.
    let deadline = tokio::time::Instant::now() + SLOW_UNPARK;
    while session_state(&state, &id).await != ManagedSessionState::Active {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never marked Active"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(client);

    let after = state_after_settling(&state, &id, SLOW_UNPARK * 4).await;
    assert_eq!(
        after,
        ManagedSessionState::Stopped,
        "a socket hang-up left the session record Active"
    );
    let record = state
        .session_manager()
        .await
        .get(&id)
        .await
        .expect("record");
    assert_eq!(record.stop_cause, before.stop_cause, "a death was recorded");
    let served = tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("handle_connection returned")
        .expect("connection task did not panic");
    assert!(
        matches!(&served, Err(RpcServerError::ClientGone { method })
            if method == "mpm.managed.reactivate"),
        "expected ClientGone, got {served:?}"
    );
}

/// The rig every #12019 route test starts from: a Stopped session bound to a
/// decommissioned project, with `search` as its trusty-search.
async fn hangup_rig(
    dir: &std::path::Path,
    search: &crate::uds_mock::MockUdsDaemon,
) -> (Arc<DaemonState>, ManagedSessionId, Rig) {
    let (state, id) = bound_session(dir).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(search.socket().to_path_buf());
    (state, id, rig)
}

/// #12019 (critic HIGH 1): a hang-up early in a long unpark rolls the record
/// back at once, long before the unpark ends, so the runtime reaper never
/// finds an `Active` record with an idle pane and records no death.
/// Test: this function IS the test. Fails if the rollback waits for the
/// steps to finish or for the daemon budget.
#[tokio::test]
async fn an_early_socket_hangup_rolls_back_before_the_unpark_ends_12019() {
    let dir = tempfile::tempdir().expect("tempdir");
    let search = unpark_search_after(Duration::from_secs(30), true).await;
    let (state, id, _rig) = hangup_rig(dir.path(), &search).await;
    let before = state
        .session_manager()
        .await
        .get(&id)
        .await
        .expect("record");

    let route = tokio::spawn({
        let state = Arc::clone(&state);
        async move { reactivate(&state, &id).await }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while session_state(&state, &id).await != ManagedSessionState::Active {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never marked Active"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    route.abort(); // the route future is dropped, as on a socket hang-up

    assert_eq!(
        state_after_settling(&state, &id, Duration::from_secs(2)).await,
        ManagedSessionState::Stopped,
        "the record stayed Active after the hang-up, waiting on the unpark"
    );
    let record = state
        .session_manager()
        .await
        .get(&id)
        .await
        .expect("record");
    assert_eq!(record.stop_cause, before.stop_cause, "a death was recorded");
}

/// #12019 (critic HIGH 2): attempt 1's late rollback never undoes a later
/// reactivate of the same record.
/// Test: this function IS the test. Fails if the rollback checks only that
/// the record reads `Active`.
#[tokio::test]
async fn a_late_rollback_never_undoes_a_later_reactivate_12019() {
    let dir = tempfile::tempdir().expect("tempdir");
    let search = unpark_search_after(Duration::from_secs(2), false).await;
    let (state, id, _rig) = hangup_rig(dir.path(), &search).await;

    let first = tokio::spawn({
        let state = Arc::clone(&state);
        async move { reactivate(&state, &id).await }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while session_state(&state, &id).await != ManagedSessionState::Active {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never marked Active"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A second attempt lands while the first still waits on its unpark.
    let mgr = state.session_manager().await;
    mgr.stop(&id).await.expect("stop");
    mgr.mark_reactivated(&id).await.expect("second reactivate");

    let got = first.await.expect("first route");
    assert_eq!(got.status, 500, "premise: attempt 1 fails late: {got:?}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Active,
        "attempt 1's rollback undid attempt 2"
    );
    // #12019: the answer never claims a rollback the guard declined.
    let text = format!("{got:?}");
    assert!(text.contains("was not rolled back"), "{text}");
    assert!(!text.contains("rolled back to Active"), "{text}");
}

/// An `io::Write` over a shared buffer, handed to `tracing_subscriber::fmt`.
#[derive(Clone, Default)]
struct CaptureWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Mark `id` Active, detach its steps (with `prior`) against a 30 s unpark,
/// hang up at once, and answer the warn/error log once it names `needle`.
async fn hangup_log(
    state: &Arc<DaemonState>,
    id: &ManagedSessionId,
    prior: Option<crate::session_manager::SessionRecord>,
    before_hangup: impl std::future::Future<Output = ()>,
    needle: &str,
) -> String {
    let logs = CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish();
    // Current-thread runtime: the spawned steps task logs on this thread.
    let _guard = tracing::subscriber::set_default(subscriber);
    let mgr = state.session_manager().await;
    let marked = mgr.mark_reactivated(id).await.expect("mark");
    before_hangup.await;
    let detached = super::steps::detach(
        Arc::clone(state),
        mgr,
        marked,
        prior,
        Duration::from_secs(60),
    );
    drop(detached); // the route is gone, as on a socket hang-up
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let text =
            String::from_utf8(logs.0.lock().expect("capture lock").clone()).expect("utf-8 log");
        if text.contains(needle) || tokio::time::Instant::now() >= deadline {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// #12019 (Fail-Open Check): a hang-up with no prior snapshot names the
/// rollback it could not make and leaves the record as it is.
/// Test: this function IS the test. Fails if the hang-up arm reports a
/// rollback, or reports nothing, when `prior` is `None`.
#[tokio::test]
async fn a_socket_hangup_with_no_prior_record_names_the_missed_rollback_12019() {
    let dir = tempfile::tempdir().expect("tempdir");
    let search = unpark_search_after(Duration::from_secs(30), true).await;
    let (state, id, _rig) = hangup_rig(dir.path(), &search).await;

    let needle = "could not be rolled back (no prior record)";
    let logs = hangup_log(&state, &id, None, async {}, needle).await;

    assert!(logs.contains(needle), "{logs}");
    assert!(!logs.contains("was rolled back to"), "{logs}");
    assert_eq!(
        session_state(&state, &id).await,
        ManagedSessionState::Active
    );
}

/// #12019 (Fail-Open Check): a hang-up whose `revert_reactivation` errors (the
/// record is gone from the store) names the failed rollback.
/// Test: this function IS the test. Fails if the hang-up arm drops the error
/// or reports a rollback.
#[tokio::test]
async fn a_socket_hangup_whose_rollback_fails_names_the_failure_12019() {
    let dir = tempfile::tempdir().expect("tempdir");
    let search = unpark_search_after(Duration::from_secs(30), true).await;
    let (state, id, _rig) = hangup_rig(dir.path(), &search).await;
    let mgr = state.session_manager().await;
    let prior = mgr.get(&id).await.expect("prior");

    let needle = "rolling the session record back also failed";
    let remove = async {
        mgr.store.write().await.remove(&id).await.expect("remove");
    };
    let logs = hangup_log(&state, &id, Some(prior), remove, needle).await;

    assert!(logs.contains(needle), "{logs}");
    assert!(!logs.contains("was rolled back to"), "{logs}");
}

/// The `search_index_warning` of a JSON `outcome`.
fn index_warning(outcome: &RouteOutcome) -> Option<String> {
    let RouteBody::Json(body) = &outcome.body else {
        panic!("not a JSON answer: {outcome:?}");
    };
    body["search_index_warning"].as_str().map(str::to_string)
}

/// Why: #14185 — the client must be able to show that the index is not
/// refreshed yet; a daemon log line reaches nobody.
/// What: every arm keeps the reactivate. The field is set for a promised
/// reindex and a serve-only index, and absent when a reindex runs or was
/// queued.
/// Test: this function IS the test.
#[tokio::test]
async fn a_reactivate_answers_why_the_index_is_not_refreshed_14185() {
    let queued: Answer = Arc::new(|m: &str, _: &serde_json::Value| match m {
        METHOD_MAP => Ok(serde_json::json!({ "parked": [
            row("widget-idx", "acme/widget", "decommissioned"),
        ] })),
        _ => Ok(serde_json::json!({ "unparked": true, "reindex_queued": true })),
    });
    let mut arms = crate::session_manager::index_restore::tests::tolerated_unparks();
    arms.push(("queued", queued));
    for (arm, answer) in arms {
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, id) = bound_session(dir.path()).await;
        let parked: Parked = Arc::default();
        let _decommission_rig = decommission(&state, &id, &parked).await;
        let search = rig(answer, healthy_memory()).await;
        let mgr = state.session_manager().await;
        let _ = mgr.index_restore_socket.set(search.search_socket());

        let got = reactivate(&state, &id).await;

        assert_eq!(got.status, 200, "{arm}: {got:?}");
        let now = session_state(&state, &id).await;
        assert_eq!(now, ManagedSessionState::Active, "{arm}");
        let warned = matches!(arm, "promised" | "serve-only");
        let warning = index_warning(&got);
        assert_eq!(warning.is_some(), warned, "{arm}: {warning:?}");
        assert!(warning.is_none_or(|w| w.contains("widget-idx")), "{arm}");
    }
}

/// Why: #14185 — kept warnings must not grow with every session ever started.
/// Test: this function IS the test.
#[tokio::test]
async fn kept_index_warnings_are_bounded_14185() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _decommission_rig = decommission(&state, &id, &parked).await;
    let (_, promised) = crate::session_manager::index_restore::tests::tolerated_unparks().remove(0);
    let search = rig(promised, healthy_memory()).await;
    let mgr = state.session_manager().await;
    let _ = mgr.index_restore_socket.set(search.search_socket());
    mgr.index_warnings
        .lock()
        .expect("warnings")
        .extend((0..256).map(|_| (ManagedSessionId::new(), "old".to_string())));

    let got = reactivate(&state, &id).await;

    assert!(index_warning(&got).is_some(), "{got:?}");
    assert_eq!(mgr.index_warnings.lock().expect("warnings").len(), 1);
}
