//! #13708: an `Active` record whose tmux session was killed from outside is
//! settled when a launch or a stop meets it, not at the next reap tick.
//!
//! Why: until the 60 s reap pass the dead record held its name, so `tm fleet
//! relaunch` and plain `tm` refused, and a stop of the Architect's answered 409.
//! What: the real daemon router and [`DaemonClient`] over the recording
//! [`FakeTmuxDriver`]; no tmux server, daemon or home directory is reached.
//! Test: this file IS the test.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;

use super::tests::{FAKE_TMUX_SERVER, FakeTmuxDriver, seed_record};
use super::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionKind,
    SessionManager, StopCause,
};
use crate::client::DaemonClient;
use crate::client::http_client::launch_claim::LaunchClaim;
use crate::core::session::{ControlModel, Session, SessionId, SessionStatus};
use crate::daemon::state::DaemonState;
use crate::test_support::{dead_tmux_server, live_tmux_server};

/// A served daemon over a fake tmux, holding one record.
struct Rig {
    _dir: tempfile::TempDir,
    fake: Arc<FakeTmuxDriver>,
    mgr: Arc<SessionManager>,
    state: Arc<DaemonState>,
    client: DaemonClient,
    id: ManagedSessionId,
    name: String,
    ws: PathBuf,
}

/// Seed one record of `kind` in `state` (its tmux session live when running)
/// beside another live session, and serve the daemon's real router.
async fn rig(kind: SessionKind, state: ManagedSessionState) -> Rig {
    let dir = crate::test_support::hermetic_temp_dir();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone())
        .await
        .expect("manager");
    let mgr = Arc::new(mgr);
    let id = ManagedSessionId::new();
    let ws = seed_record(&mgr, &dir, id, state, false).await;
    let mut record = mgr.get(&id).await.expect("seeded");
    record.kind = kind;
    let name = record.tmux_name.clone();
    mgr.store.write().await.upsert(record).await.expect("kind");
    fake.seeded_names.lock().unwrap().push("tm-other".into());
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let router = crate::daemon::api::router(Arc::clone(&state)).layer(MockConnectInfo(peer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });
    Rig {
        _dir: dir,
        fake,
        mgr,
        state,
        client: DaemonClient::new(format!("http://{addr}")),
        id,
        name,
        ws,
    }
}

impl Rig {
    /// Every session is gone from the listing, and the record names `server`.
    async fn empty_listing(&self, server: Option<String>) {
        self.kill_outside();
        self.fake.seeded_names.lock().unwrap().clear();
        assert_eq!(self.fake.list_sessions().expect("list"), [""; 0]);
        let mut record = self.mgr.get(&self.id).await.expect("record");
        record.tmux_server = server;
        self.mgr
            .store
            .write()
            .await
            .upsert(record)
            .await
            .expect("server");
    }

    /// Kill the record's tmux session behind tm's back.
    fn kill_outside(&self) {
        self.fake.kill_session(&self.name).expect("kill");
        self.fake.kill_calls.lock().unwrap().clear();
    }

    async fn claim(&self) -> anyhow::Result<LaunchClaim> {
        self.client.claim_launch_name(&self.name, &self.ws).await
    }

    /// The name is refused, nothing was killed, and the record reads `state`.
    async fn assert_held(&self, state: ManagedSessionState) {
        let err = self
            .claim()
            .await
            .expect_err("the name is held")
            .to_string();
        assert!(err.contains(&self.id.to_string()), "{err}");
        let record = self.mgr.get(&self.id).await.expect("record");
        assert_eq!(record.state, state);
        assert_eq!(record.stop_cause, None);
        assert!(self.fake.kill_calls.lock().unwrap().is_empty());
    }

    /// `POST …/runtime-stop`: the status and the body text.
    async fn stop(&self) -> (u16, String) {
        let url = format!("/api/v1/sessions/managed/{}/runtime-stop", self.id);
        let resp = self.client.post(&url).send().await.expect("stop");
        let code = resp.status().as_u16();
        (code, resp.text().await.unwrap_or_default())
    }
}

/// AC1 and AC3: both kinds resume their own record at once, and the record
/// reads what the reap tick writes for a session killed on a live server.
#[tokio::test]
async fn a_launch_claims_the_name_of_a_session_killed_outside_tm_13708() {
    for kind in [SessionKind::Architect, SessionKind::Ordinary] {
        let rig = rig(kind, ManagedSessionState::Active).await;
        rig.kill_outside();
        let before = rig.mgr.get(&rig.id).await.expect("before");

        match rig.claim().await {
            Ok(LaunchClaim::Resume(holder)) => {
                assert_eq!(holder.id, rig.id.to_string());
                assert_eq!(holder.kind, Some(kind));
            }
            other => panic!("{kind:?}: {other:?}"),
        }
        let mut expected = before;
        expected.state = ManagedSessionState::Stopped;
        expected.stop_cause = Some(StopCause::Deliberate);
        assert_eq!(
            serde_json::to_value(rig.mgr.get(&rig.id).await.expect("after")).unwrap(),
            serde_json::to_value(expected).unwrap(),
            "{kind:?}: only the state and the cause change"
        );
        assert!(rig.fake.kill_calls.lock().unwrap().is_empty());
    }
}

/// AC1: a legacy row of the dead session (boot discovery adds one per claude
/// pane) goes with it, as the reap tick removes both.
#[tokio::test]
async fn the_dead_sessions_legacy_row_does_not_hold_the_name_13708() {
    let rig = rig(SessionKind::Architect, ManagedSessionState::Active).await;
    let mut row = Session::new(SessionId::new(), "/w", ControlModel::Tmux, None);
    row.status = SessionStatus::Active;
    row.tmux_name = rig.name.clone();
    let mut other = row.clone();
    other.id = SessionId::new();
    other.tmux_name = "tm-starting".into();
    let (twin, unrelated) = (row.id, other.id);
    rig.state.register_session(row);
    rig.state.register_session(other);
    rig.kill_outside();

    let claim = rig.claim().await;
    assert!(matches!(claim, Ok(LaunchClaim::Resume(_))), "{claim:?}");
    assert!(rig.state.session(twin).is_none());
    assert!(
        rig.state.session(unrelated).is_some(),
        "a launch registered before its tmux session exists is left alone"
    );
}

/// AC2: a stop of the dead Architect answers 200 `stopped`, once and again.
#[tokio::test]
async fn stopping_a_dead_architect_is_a_stopped_result_not_a_conflict_13708() {
    let rig = rig(SessionKind::Architect, ManagedSessionState::Active).await;
    rig.kill_outside();
    for round in 0..2 {
        let (code, body) = rig.stop().await;
        assert_eq!(code, 200, "round {round}: {body}");
        let body: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["state"], "stopped", "{body}");
    }
    let record = rig.mgr.get(&rig.id).await.expect("record");
    assert_eq!(record.state, ManagedSessionState::Stopped);
}

/// Kept as it was: a live session holds its name, and the Architect's stop
/// is the deliberate 409.
#[tokio::test]
async fn a_live_session_still_holds_its_name_and_refuses_the_stop_13708() {
    for kind in [SessionKind::Architect, SessionKind::Ordinary] {
        let rig = rig(kind, ManagedSessionState::Active).await;
        rig.assert_held(ManagedSessionState::Active).await;
        if kind == SessionKind::Architect {
            let (code, body) = rig.stop().await;
            assert_eq!(
                (code, body.contains("does not stop it")),
                (409, true),
                "{body}"
            );
            rig.assert_held(ManagedSessionState::Active).await;
        }
    }
}

/// Error arm (Fail-Open Check): a tmux probe that fails never frees the
/// name, marks the record stopped or lifts the Architect's 409.
#[tokio::test]
async fn a_failed_tmux_probe_never_frees_the_name_13708() {
    for cold in [false, true] {
        let rig = rig(SessionKind::Architect, ManagedSessionState::Active).await;
        rig.kill_outside();
        // `cold` is tmux's `error connecting to … (No such file or
        // directory)`: the socket is missing, which no live server proves.
        let knob = if cold {
            &rig.fake.cold_tmux_host
        } else {
            &rig.fake.list_sessions_should_fail
        };
        *knob.lock().unwrap() = true;
        rig.assert_held(ManagedSessionState::Active).await;
        let (code, body) = rig.stop().await;
        assert_eq!(code, 409, "{body}");
        rig.assert_held(ManagedSessionState::Active).await;
    }
}

/// An empty listing is also what a live server with a full listen queue gives
/// on macOS, so it frees the name only when the server process is dead.
#[tokio::test]
async fn an_empty_listing_settles_only_with_a_dead_server_process_13708() {
    for unproven in [
        Some(live_tmux_server()),
        None,
        Some("unreadable".to_owned()),
    ] {
        let rig = rig(SessionKind::Architect, ManagedSessionState::Active).await;
        rig.empty_listing(unproven.clone()).await;
        rig.assert_held(ManagedSessionState::Active).await;
        let (code, body) = rig.stop().await;
        assert_eq!(code, 409, "{unproven:?}: {body}");
        rig.assert_held(ManagedSessionState::Active).await;
    }

    let rig1 = rig(SessionKind::Architect, ManagedSessionState::Active).await;
    rig1.empty_listing(Some(dead_tmux_server())).await;
    let claim = rig1.claim().await;
    assert!(matches!(claim, Ok(LaunchClaim::Resume(_))), "{claim:?}");
    let record = rig1.mgr.get(&rig1.id).await.expect("record");
    // #6194: a lost server is no decision about the session, as on the tick.
    assert_eq!(record.stop_cause, Some(StopCause::Unexpected));

    let rig2 = rig(SessionKind::Architect, ManagedSessionState::Active).await;
    rig2.empty_listing(Some(dead_tmux_server())).await;
    let (code, body) = rig2.stop().await;
    assert_eq!(code, 200, "{body}");
}

/// #13833: a settle after a server loss keeps the `Completed` of a run that
/// finished first, in its answer and in the store; a run that never reported
/// a finish is `Unexpected` and auto-resumable.
#[tokio::test]
async fn settling_a_finished_run_after_a_server_loss_keeps_completed() {
    for (before, expected) in [
        (Some(StopCause::Completed), StopCause::Completed),
        (None, StopCause::Unexpected),
    ] {
        let rig = rig(SessionKind::Ordinary, ManagedSessionState::Active).await;
        rig.empty_listing(Some(dead_tmux_server())).await;
        let mut record = rig.mgr.get(&rig.id).await.expect("record");
        record.runtime = crate::runtime::RuntimeKind::Tcode;
        record.stop_cause = before;
        rig.mgr
            .store
            .write()
            .await
            .upsert(record)
            .await
            .expect("seed cause");

        let settled = rig.mgr.settle_tmux_gone(&rig.id).await.expect("settled");

        let after = rig.mgr.get(&rig.id).await.expect("record");
        for record in [&settled, &after] {
            assert_eq!(record.state, ManagedSessionState::Stopped, "{before:?}");
            assert_eq!(record.stop_cause, Some(expected), "{before:?}");
        }
        assert_ne!(
            after.stop_cause == Some(StopCause::Completed),
            after.is_auto_resumable(),
            "{before:?}"
        );
    }
}

/// The daemon's own guards, without the client's filter in front: a record
/// still starting is never settled, even with its tmux session absent.
#[tokio::test]
async fn the_daemon_never_settles_a_starting_record_13708() {
    let rig1 = rig(SessionKind::Ordinary, ManagedSessionState::Provisioning).await;
    rig1.kill_outside();
    let url = format!("/api/v1/sessions/managed/{}/settle", rig1.id);
    let resp = rig1.client.post(&url).send().await.expect("settle");
    assert_eq!(resp.status().as_u16(), 409);
    let body = resp.text().await.unwrap_or_default();
    assert!(body.contains("the record is 'provisioning'"), "{body}");
    let record = rig1.mgr.get(&rig1.id).await.expect("record");
    assert_eq!(record.state, ManagedSessionState::Provisioning);
}

/// A session still starting has a record and no tmux session yet: it is not
/// dead, whether it is provisioning or a resume is rebuilding its pane.
#[tokio::test]
async fn a_starting_session_is_never_settled_as_dead_13708() {
    let rig1 = rig(SessionKind::Ordinary, ManagedSessionState::Provisioning).await;
    rig1.kill_outside();
    rig1.assert_held(ManagedSessionState::Provisioning).await;

    let rig2 = rig(SessionKind::Ordinary, ManagedSessionState::Active).await;
    rig2.kill_outside();
    let _claim = rig2.mgr.begin_resume(&rig2.id).expect("resume claim");
    rig2.assert_held(ManagedSessionState::Active).await;
}

/// The session was renamed inside tmux: its pane runs on, so the record is
/// not dead although no session carries its name.
#[tokio::test]
async fn a_session_renamed_in_tmux_is_never_settled_as_dead_13708() {
    let rig = rig(SessionKind::Architect, ManagedSessionState::Active).await;
    super::tests::bind_pane(&rig.mgr, &rig.id).await;
    rig.kill_outside();
    // The fake's pane `%1` now answers for session `tm-renamed`.
    rig.fake
        .seeded_names
        .lock()
        .unwrap()
        .push("tm-renamed".into());
    rig.fake.pane_exists("tm-renamed", "%1");
    let record = rig.mgr.get(&rig.id).await.expect("record");
    assert_eq!(record.tmux_server.as_deref(), Some(FAKE_TMUX_SERVER));

    let (code, body) = rig.stop().await;
    assert_eq!(code, 409, "{body}");
    let after = rig.mgr.get(&rig.id).await.expect("record");
    assert_eq!(after.state, ManagedSessionState::Active);
}

/// Two launches race for one dead name: one resumes it, and the other's
/// claim then finds it live. Exactly one tmux session is created.
#[tokio::test]
async fn two_racing_launches_create_one_session_13708() {
    let rig = rig(SessionKind::Ordinary, ManagedSessionState::Active).await;
    rig.fake.create_cwd_calls.lock().unwrap().clear();
    rig.kill_outside();
    *rig.fake.pane_cwd_override.lock().unwrap() = Some(rig.ws.clone());

    let (a, b) = tokio::join!(rig.claim(), rig.claim());
    assert!(
        matches!(a, Ok(LaunchClaim::Resume(_))) || matches!(b, Ok(LaunchClaim::Resume(_))),
        "{a:?} {b:?}"
    );
    let (a, b) = tokio::join!(rig.mgr.resume(&rig.id), rig.mgr.resume(&rig.id));
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    rig.assert_held(ManagedSessionState::Active).await;
    assert_eq!(rig.fake.create_cwd_calls.lock().unwrap().len(), 1);
}

/// A tmux that lists only another session, and runs `during` inside its first listing.
struct ChangesDuringProbe {
    during: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl ManagedTmuxDriver for ChangesDuringProbe {
    fn create_session(&self, _: &str, _: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn kill_session(&self, _: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn send_line(&self, _: &str, _: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn capture(&self, _: &str, _: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        if let Some(during) = self.during.lock().unwrap().take() {
            during();
        }
        Ok(vec!["tm-other".into()])
    }
}

/// Another launch brings the session back while the probe runs: the probe's
/// "gone" is stale, so the new `Active` record is never overwritten.
#[tokio::test]
async fn a_record_changed_during_the_probe_is_not_written_13708() {
    let dir = crate::test_support::hermetic_temp_dir();
    let tmux = Arc::new(ChangesDuringProbe {
        during: std::sync::Mutex::new(None),
    });
    let mgr = SessionManager::new(dir.path(), tmux.clone())
        .await
        .expect("manager");
    let id = ManagedSessionId::new();
    seed_record(&mgr, &dir, id, ManagedSessionState::Active, false).await;
    let mut relaunched = mgr.get(&id).await.expect("seeded");
    relaunched.pane_id = Some("%9".into());
    let (store, runtime) = (Arc::clone(&mgr.store), tokio::runtime::Handle::current());
    // The first listing runs on a blocking thread, so it may wait on the store.
    *tmux.during.lock().unwrap() = Some(Box::new(move || {
        runtime.block_on(async {
            store
                .write()
                .await
                .upsert(relaunched)
                .await
                .expect("relaunch")
        });
    }));

    let settled = mgr.settle_tmux_gone(&id).await;
    assert!(
        matches!(&settled, Err(ManagedError::InvalidState(_, why)) if why.contains("changed")),
        "{settled:?}"
    );
    let record = mgr.get(&id).await.expect("record");
    assert_eq!(record.state, ManagedSessionState::Active);
    assert_eq!(record.pane_id.as_deref(), Some("%9"));
}
