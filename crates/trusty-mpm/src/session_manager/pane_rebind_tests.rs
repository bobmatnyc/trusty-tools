//! Tests for #9313: re-bind a record to its live pane after a tmux server
//! replacement, only on exactly one match, and never touch the session.
//!
//! Hermetic: every manager runs [`RebindTmux`], an in-memory driver whose
//! panes are a table of `%N` → (server, session). It records every call that
//! could create, kill, rename, type into or signal a session, and the tests
//! assert that list stays empty.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::daemon::auto_resume_loop::AutoResumeLoop;
use crate::daemon::managed_routes::cores::list_core;
use crate::daemon::managed_routes::rebind::{rebind_all_core, rebind_core};
use crate::daemon::rpc::managed::outcome::RouteBody;
use crate::daemon::state::DaemonState;
use crate::session_manager::pane_identity::{PaneFacts, PaneIdentity};
use crate::session_manager::pane_rebind::RebindOutcome;
use crate::session_manager::record::StopCause;
use crate::session_manager::session_kind::SessionKind;
use crate::session_manager::store::SessionStore;
use crate::session_manager::tests::make_active_test_record;
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionManager,
};
use crate::supervisor::SupervisorConfig;

/// The server every record below captured its pane on.
const OLD: &str = "99330:1791270266";

/// The replacement server the live sessions run on now.
const NEW: &str = "66166:1791300000";

/// An in-memory tmux: live session names and a pane table.
#[derive(Default)]
struct RebindTmux {
    sessions: Vec<String>,
    /// `%N` → (server, session holding it).
    panes: HashMap<String, (String, String)>,
    /// Sessions whose `list-panes` fails.
    pane_list_fails: HashSet<String>,
    /// Every pane-identity read fails.
    identity_fails: bool,
    /// Session → `pane_current_path`; a session not listed sits in `/tmp`,
    /// the seeded records' own `cwd`.
    pane_cwds: HashMap<String, PathBuf>,
    /// Every call that could launch, kill, rename, type into or signal.
    mutations: Mutex<Vec<String>>,
}

impl RebindTmux {
    fn new(sessions: &[&str], panes: &[(&str, &str, &str)]) -> Self {
        Self {
            sessions: sessions.iter().map(|s| s.to_string()).collect(),
            panes: panes
                .iter()
                .map(|(p, srv, s)| (p.to_string(), (srv.to_string(), s.to_string())))
                .collect(),
            ..Self::default()
        }
    }

    fn touched(&self, call: String) -> Result<(), ManagedError> {
        self.mutations.lock().unwrap().push(call);
        Ok(())
    }

    fn mutations(&self) -> Vec<String> {
        self.mutations.lock().unwrap().clone()
    }
}

impl ManagedTmuxDriver for RebindTmux {
    fn create_session(&self, name: &str, _w: &str) -> Result<(), ManagedError> {
        self.touched(format!("create {name}"))
    }
    fn create_session_exclusive(&self, name: &str, _w: &str) -> Result<(), ManagedError> {
        self.touched(format!("create-exclusive {name}"))
    }
    fn kill_session(&self, name: &str) -> Result<(), ManagedError> {
        self.touched(format!("kill {name}"))
    }
    fn kill_session_id(&self, name: &str, id: &str) -> Result<(), ManagedError> {
        self.touched(format!("kill {id} {name}"))
    }
    fn rename_session(&self, old: &str, new: &str) -> Result<(), ManagedError> {
        self.touched(format!("rename {old} {new}"))
    }
    fn rename_session_id(&self, name: &str, id: &str, new: &str) -> Result<(), ManagedError> {
        self.touched(format!("rename {id} {name} {new}"))
    }
    fn send_line(&self, name: &str, _t: &str) -> Result<(), ManagedError> {
        self.touched(format!("send {name}"))
    }
    fn send_line_to_pane(&self, name: &str, pane: &str, _t: &str) -> Result<(), ManagedError> {
        self.touched(format!("send {name} {pane}"))
    }
    fn send_interrupt(&self, name: &str) -> Result<(), ManagedError> {
        self.touched(format!("interrupt {name}"))
    }
    fn graceful_stop(&self, name: &str, _pid: Option<u32>) -> Result<(), ManagedError> {
        self.touched(format!("graceful-stop {name}"))
    }
    fn signal_terminate(&self, name: &str, _pid: Option<u32>) {
        let _ = self.touched(format!("terminate {name}"));
    }
    fn signal_terminate_pane(&self, name: &str, pane: &str, _pid: Option<u32>) {
        let _ = self.touched(format!("terminate {name} {pane}"));
    }
    fn capture(&self, _n: &str, _l: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(self.sessions.clone())
    }
    fn pane_facts(&self, pane_id: &str) -> Result<PaneFacts, ManagedError> {
        let (_, session) = self.panes.get(pane_id).ok_or_else(|| {
            ManagedError::TmuxUnavailable(format!("fake: can't find pane {pane_id}"))
        })?;
        Ok(PaneFacts {
            session_id: "$3".into(),
            session_created: 0,
            current_path: self
                .pane_cwds
                .get(session)
                .cloned()
                .unwrap_or_else(|| PathBuf::from("/tmp")),
        })
    }
    fn pane_exists_checked(&self, name: &str, pane_id: &str) -> Option<bool> {
        Some(self.panes.get(pane_id).is_some_and(|(_, s)| s == name))
    }
    fn session_pane_ids(&self, name: &str) -> Result<Vec<String>, ManagedError> {
        if self.pane_list_fails.contains(name) {
            return Err(ManagedError::TmuxUnavailable(format!(
                "fake: list-panes failed for {name}"
            )));
        }
        let mut ids: Vec<String> = self
            .panes
            .iter()
            .filter(|(_, (_, s))| s == name)
            .map(|(p, _)| p.clone())
            .collect();
        ids.sort();
        Ok(ids)
    }
    fn pane_identity(&self, pane_id: &str) -> Result<PaneIdentity, ManagedError> {
        if self.identity_fails {
            return Err(ManagedError::TmuxUnavailable("fake: no server".into()));
        }
        let (server, session) = self.panes.get(pane_id).ok_or_else(|| {
            ManagedError::TmuxUnavailable(format!("fake: can't find pane {pane_id}"))
        })?;
        Ok(PaneIdentity {
            pane_id: pane_id.to_owned(),
            session_id: "$3".into(),
            server: server.clone(),
            session_name: session.clone(),
        })
    }
}

/// Seed a record named `name` in `state`, bound to `pane` on `server`.
async fn seed(
    mgr: &SessionManager,
    name: &str,
    state: ManagedSessionState,
    pane: &str,
    server: &str,
) -> ManagedSessionId {
    let mut record = make_active_test_record(name, "t", "/tmp");
    record.state = state;
    record.pane_id = Some(pane.into());
    record.tmux_server = Some(server.into());
    let id = record.id;
    mgr.store.write().await.upsert(record).await.expect("seed");
    id
}

async fn manager(tmux: Arc<RebindTmux>) -> (tempfile::TempDir, Arc<SessionManager>) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let mgr = SessionManager::new(dir.path(), tmux)
        .await
        .expect("manager");
    (dir, Arc::new(mgr))
}

/// The `tm ls` row for `id`: its `(name, state)`.
async fn listed(state: &Arc<DaemonState>, id: &ManagedSessionId) -> (String, String) {
    let outcome = list_core(state, None, true).await;
    let RouteBody::Json(body) = outcome.body else {
        panic!("list answered {}: {:?}", outcome.status, outcome.body);
    };
    let row = body["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|r| r["id"] == id.to_string())
        .unwrap_or_else(|| panic!("no row for {id} in {body}"))
        .clone();
    (
        row["name"].as_str().expect("name").to_owned(),
        row["state"].as_str().expect("state").to_owned(),
    )
}

/// The record's `(tmux_name, pane_id, tmux_server, state)`.
async fn binding(
    mgr: &SessionManager,
    id: &ManagedSessionId,
) -> (String, Option<String>, Option<String>, ManagedSessionState) {
    let r = mgr.get(id).await.expect("record");
    (r.tmux_name, r.pane_id, r.tmux_server, r.state)
}

fn bound(name: &str, pane: &str, server: &str) -> (String, Option<String>, Option<String>) {
    (name.into(), Some(pane.into()), Some(server.into()))
}

/// #9313 acceptance: tm-dogfood's record names `%12` on the old server; the
/// live session runs on the new server in `%1`. `tm ls` lists it active, and
/// the record now names `%1` on the new server. tmux was only read.
///
/// Test: this function IS the test.
#[tokio::test]
async fn exactly_one_pane_under_the_name_rebinds_a_stale_server_record() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-dogfood"],
        &[("%1", NEW, "tm-dogfood")],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-dogfood", ManagedSessionState::Active, "%12", OLD).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    assert_eq!(
        listed(&state, &id).await,
        ("tm-dogfood".to_string(), "active".to_string())
    );
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-dogfood", "%1", NEW));
    assert_eq!(st, ManagedSessionState::Active);
    assert!(tmux.mutations().is_empty(), "tmux was only read");
}

/// #9313: the session is live but lists no pane, so nothing matches; the
/// record keeps its old binding.
///
/// Test: this function IS the test.
#[tokio::test]
async fn no_pane_under_the_name_leaves_the_record_unchanged() {
    let tmux = Arc::new(RebindTmux::new(&["tm-iris"], &[]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-iris", ManagedSessionState::Stopped, "%4", OLD).await;

    let results = mgr.rebind_stale_panes().await;

    assert!(
        matches!(results.as_slice(), [(rid, RebindOutcome::NoMatch(_))] if *rid == id),
        "{results:?}"
    );
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-iris", "%4", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
    assert!(tmux.mutations().is_empty());
}

/// #9313 acceptance: two candidate panes refuse, in the automatic pass and
/// in the manual verb. Neither picks one; the record is unchanged.
///
/// Test: this function IS the test.
#[tokio::test]
async fn two_panes_in_the_session_refuse_the_rebind() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-iris"],
        &[("%5", NEW, "tm-iris"), ("%6", NEW, "tm-iris")],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-iris", ManagedSessionState::Active, "%4", OLD).await;

    let auto = mgr.rebind_stale_panes().await;
    let manual = mgr.rebind_session(&id, None).await.expect("verb");

    assert!(
        matches!(auto.as_slice(), [(_, RebindOutcome::Ambiguous(why))] if why.contains("%5, %6")),
        "{auto:?}"
    );
    assert!(matches!(manual, RebindOutcome::Ambiguous(_)), "{manual:?}");
    let (name, pane, server, _) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-iris", "%4", OLD));
    assert!(tmux.mutations().is_empty());
}

/// #9313: two records name the same live session. The one pane matches
/// both, so neither is rebound.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_second_record_naming_the_session_makes_the_rebind_ambiguous() {
    let tmux = Arc::new(RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let first = seed(&mgr, "tm-a", ManagedSessionState::Active, "%7", OLD).await;
    let second = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%8", OLD).await;

    let results = mgr.rebind_stale_panes().await;

    assert!(
        results
            .iter()
            .all(|(_, o)| matches!(o, RebindOutcome::Ambiguous(_))),
        "{results:?}"
    );
    assert_eq!(binding(&mgr, &first).await.1.as_deref(), Some("%7"));
    assert_eq!(binding(&mgr, &second).await.1.as_deref(), Some("%8"));
}

/// #9313 Fail-Open Check: `list-panes` fails for tm-a, so tm-a keeps its
/// binding; the failure does not stop tm-b, which has exactly one pane, from
/// being rebound. Pre-fix nothing rebinds tm-b, and an error arm that fell
/// through to a rebind would move tm-a.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_pane_list_error_leaves_that_record_unchanged_and_rebinds_the_rest() {
    let mut fake = RebindTmux::new(
        &["tm-a", "tm-b"],
        &[("%1", NEW, "tm-a"), ("%2", NEW, "tm-b")],
    );
    fake.pane_list_fails.insert("tm-a".into());
    let tmux = Arc::new(fake);
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let a = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%9", OLD).await;
    let b = seed(&mgr, "tm-b", ManagedSessionState::Stopped, "%8", OLD).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    list_core(&state, None, true).await;

    let (name, pane, server, st) = binding(&mgr, &a).await;
    assert_eq!((name, pane, server), bound("tm-a", "%9", OLD));
    assert_eq!(
        st,
        ManagedSessionState::Stopped,
        "an error never advances state"
    );
    let (name, pane, server, st) = binding(&mgr, &b).await;
    assert_eq!((name, pane, server), bound("tm-b", "%2", NEW));
    assert_eq!(st, ManagedSessionState::Active);
    assert!(tmux.mutations().is_empty());
}

/// #9313 Fail-Open Check: the pane identity cannot be read, so the manual
/// verb answers an error and the route 503; the record is unchanged.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_tmux_error_in_the_manual_verb_changes_nothing() {
    let mut fake = RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]);
    fake.identity_fails = true;
    let (_dir, mgr) = manager(Arc::new(fake)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%9", OLD).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let err = mgr.rebind_session(&id, None).await;
    let route = rebind_core(&state, &id.to_string(), None).await;

    assert!(
        matches!(err, Err(ManagedError::TmuxUnavailable(_))),
        "{err:?}"
    );
    assert_eq!(route.status, 503);
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-a", "%9", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
}

/// #9313 acceptance: tm-supervisor was renamed to tm-architect in tmux on
/// the old server, and the server was then replaced. The automatic pass
/// leaves it (its name is not live); `tm sessions rebind tm-supervisor
/// --tmux tm-architect` binds it to `%0` under the live name.
///
/// Test: this function IS the test.
#[tokio::test]
async fn the_manual_verb_rebinds_a_renamed_session_to_the_named_tmux_session() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-architect"],
        &[("%0", NEW, "tm-architect")],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(
        &mgr,
        "tm-supervisor",
        ManagedSessionState::Active,
        "%2140",
        OLD,
    )
    .await;

    assert!(mgr.rebind_stale_panes().await.is_empty());
    assert_eq!(binding(&mgr, &id).await.0, "tm-supervisor");

    let outcome = mgr
        .rebind_session(&id, Some("tm-architect"))
        .await
        .expect("verb");

    assert!(
        matches!(outcome, RebindOutcome::Rebound { .. }),
        "{outcome:?}"
    );
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-architect", "%0", NEW));
    assert_eq!(st, ManagedSessionState::Active);
    let again = mgr.rebind_session(&id, None).await.expect("again");
    assert!(matches!(again, RebindOutcome::Current { .. }), "{again:?}");
    assert!(tmux.mutations().is_empty());
}

/// #9313: on the SAME server a different pane under the name is a relaunch,
/// not a replacement. The automatic pass leaves it; the verb rebinds it.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_same_server_pane_change_is_left_to_the_manual_verb() {
    let tmux = Arc::new(RebindTmux::new(&["tm-a"], &[("%3", NEW, "tm-a")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Active, "%2", NEW).await;

    assert!(mgr.rebind_stale_panes().await.is_empty());
    assert_eq!(binding(&mgr, &id).await.1.as_deref(), Some("%2"));

    let outcome = mgr.rebind_session(&id, None).await.expect("verb");

    assert!(
        matches!(outcome, RebindOutcome::Rebound { .. }),
        "{outcome:?}"
    );
    assert_eq!(binding(&mgr, &id).await.1.as_deref(), Some("%3"));
}

/// #9313: boot reconcile with auto-resume on rebinds a stopped record whose
/// session runs on the replaced server, marks it active, and launches, kills
/// or signals nothing.
///
/// Test: this function IS the test.
#[tokio::test]
async fn boot_reconcile_rebinds_and_lists_the_session_active_without_a_launch_or_kill() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-dogfood"],
        &[("%1", NEW, "tm-dogfood")],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-dogfood", ManagedSessionState::Stopped, "%12", OLD).await;

    mgr.reconcile_on_boot(true).await.expect("reconcile");

    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-dogfood", "%1", NEW));
    assert_eq!(st, ManagedSessionState::Active);
    assert!(
        tmux.mutations().is_empty(),
        "no launch, kill or signal: {:?}",
        tmux.mutations()
    );
}

/// #9313: the routes report each outcome — `rebound` with the new pane,
/// `ambiguous` with the reason, 404 for an unknown id, 409 for a terminal
/// record — and `--all` covers only active and stopped records.
///
/// Test: this function IS the test.
#[tokio::test]
async fn the_rebind_routes_report_each_outcome() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-a", "tm-b"],
        &[
            ("%1", NEW, "tm-a"),
            ("%2", NEW, "tm-b"),
            ("%3", NEW, "tm-b"),
        ],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let a = seed(&mgr, "tm-a", ManagedSessionState::Active, "%9", OLD).await;
    let b = seed(&mgr, "tm-b", ManagedSessionState::Stopped, "%8", OLD).await;
    let gone = seed(&mgr, "tm-c", ManagedSessionState::Deleted, "%7", OLD).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let all = rebind_all_core(&state).await;
    let RouteBody::Json(body) = all.body else {
        panic!("rebind --all answered {}: {:?}", all.status, all.body);
    };
    let rows = body["results"].as_array().expect("results");
    let row = |id: &ManagedSessionId| {
        rows.iter()
            .find(|r| r["id"] == id.to_string())
            .unwrap_or_else(|| panic!("no row for {id} in {body}"))
    };
    assert_eq!(rows.len(), 2, "terminal records are not rebound: {body}");
    assert_eq!(row(&a)["outcome"], "rebound");
    assert_eq!(row(&a)["pane_id"], "%1");
    assert_eq!(row(&b)["outcome"], "ambiguous");
    assert!(row(&b)["detail"].as_str().unwrap().contains("2 panes"));

    let unknown = rebind_core(&state, &ManagedSessionId::new().to_string(), None).await;
    assert_eq!(unknown.status, 404);
    let terminal = rebind_core(&state, &gone.to_string(), None).await;
    assert_eq!(terminal.status, 409);
    assert!(tmux.mutations().is_empty());
}

/// #9313: the real driver against a private `-L` tmux server lists every
/// pane of a session across its windows, and a missing session is an `Err`,
/// never an empty list.
///
/// Test: this function IS the test.
#[serial_test::serial]
#[test]
fn the_real_driver_lists_every_pane_of_a_live_session() {
    use crate::test_support::tmux_session::{
        PrivateTmuxServer, ScratchTmuxSession, reserved_session_name,
    };
    if !ScratchTmuxSession::tmux_available("tmux") {
        eprintln!("tmux not available; skipping");
        return;
    }
    let server = PrivateTmuxServer::new("tmux", "9313-panes");
    let name = reserved_session_name("9313-panes");
    let _session =
        ScratchTmuxSession::spawn_on_socket("tmux", Some(server.name()), &name, "sleep 600");
    let driver = crate::session_manager::RealTmuxDriver::from_driver_for_test(
        crate::daemon::tmux::TmuxDriver::with_tmux_path_for_test(server.shim_bin()),
    );

    let one = driver.session_pane_ids(&name).expect("list-panes");
    assert_eq!(one.len(), 1, "{one:?}");
    assert_eq!(Some(one[0].clone()), driver.get_pane_id(&name));

    let target = trusty_common::tmux::exact_window_target(&name);
    server
        .query(&["new-window", "-d", "-t", &target, "sleep 600"])
        .expect("new-window");
    let two = driver.session_pane_ids(&name).expect("list-panes");
    assert_eq!(two.len(), 2, "{two:?}");
    assert!(two.iter().all(|p| p.starts_with('%')), "{two:?}");

    assert!(driver.session_pane_ids("tm-9313-no-such-session").is_err());
}

/// #9313 critic finding: a `Stopped` record whose pane and server match the
/// live ones (its runtime exited, the pane lives on as a shell) is not
/// written. Pre-fix the verb flipped it to `Active` and cleared its stop
/// cause, so idle-stop and shutdown treated a bare shell as a running Claude.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_stopped_record_already_on_its_live_pane_is_not_reactivated() {
    let tmux = Arc::new(RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%1", NEW).await;
    let mut record = mgr.get(&id).await.expect("record");
    record.stop_cause = Some(StopCause::Unexpected);
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("stop cause");
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let outcome = mgr.rebind_session(&id, None).await.expect("verb");

    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-a", "%1", NEW));
    assert_eq!(st, ManagedSessionState::Stopped, "{outcome:?}");
    let cause = mgr.get(&id).await.expect("record").stop_cause;
    assert_eq!(cause, Some(StopCause::Unexpected), "{outcome:?}");
    assert_eq!(outcome.label(), "current", "{outcome:?}");
    let route = rebind_core(&state, &id.to_string(), None).await;
    let RouteBody::Json(body) = route.body else {
        panic!("rebind answered {}: {:?}", route.status, route.body);
    };
    assert_eq!(body["outcome"], "current");
    assert!(
        body["detail"].as_str().expect("detail").contains("resume"),
        "{body}"
    );
    assert_eq!(binding(&mgr, &id).await.3, ManagedSessionState::Stopped);
    assert!(tmux.mutations().is_empty());
}

/// #13833: the automatic rebind reactivates a `Stopped` finished run whose
/// pane lives on the replaced server, and keeps its `Completed` cause. Pre-fix
/// it cleared the cause, so the reaper stamped `Unexpected` and the sweep ran
/// the finished task again.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_rebind_keeps_a_finished_run_completed() {
    let tmux = Arc::new(RebindTmux::new(&["tm-done"], &[("%1", NEW, "tm-done")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-done", ManagedSessionState::Stopped, "%12", OLD).await;
    let mut record = mgr.get(&id).await.expect("record");
    record.stop_cause = Some(StopCause::Completed);
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("completed");

    let results = mgr.rebind_stale_panes().await;

    assert!(
        matches!(results.as_slice(), [(rid, RebindOutcome::Rebound { .. })] if *rid == id),
        "{results:?}"
    );
    let after = mgr.get(&id).await.expect("record");
    assert_eq!(after.state, ManagedSessionState::Active, "{results:?}");
    assert_eq!(after.stop_cause, Some(StopCause::Completed), "{results:?}");
    assert!(tmux.mutations().is_empty());
}

/// #9313 critic finding: `--all` takes the automatic pass's server gate. On
/// a fleet whose records already name the live server, a different pane
/// under the name is skipped, not rebound; only a single named id moves it.
///
/// Test: this function IS the test.
#[tokio::test]
async fn rebind_all_leaves_a_same_server_fleet_unchanged() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-a", "tm-b", "tm-c"],
        &[
            ("%3", NEW, "tm-a"),
            ("%5", NEW, "tm-b"),
            ("%6", NEW, "tm-c"),
        ],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let a = seed(&mgr, "tm-a", ManagedSessionState::Active, "%2", NEW).await;
    let b = seed(&mgr, "tm-b", ManagedSessionState::Stopped, "%4", NEW).await;
    let c = seed(&mgr, "tm-c", ManagedSessionState::Active, "%6", NEW).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let all = rebind_all_core(&state).await;

    let RouteBody::Json(body) = all.body else {
        panic!("rebind --all answered {}: {:?}", all.status, all.body);
    };
    let outcome = |id: &ManagedSessionId| {
        body["results"]
            .as_array()
            .expect("results")
            .iter()
            .find(|r| r["id"] == id.to_string())
            .map(|r| r["outcome"].as_str().unwrap_or_default().to_owned())
    };
    assert_eq!(outcome(&a).as_deref(), Some("skipped"), "{body}");
    assert_eq!(outcome(&b).as_deref(), Some("skipped"), "{body}");
    assert_eq!(outcome(&c).as_deref(), Some("current"), "{body}");
    let (name, pane, server, st) = binding(&mgr, &a).await;
    assert_eq!((name, pane, server), bound("tm-a", "%2", NEW));
    assert_eq!(st, ManagedSessionState::Active);
    let (name, pane, server, st) = binding(&mgr, &b).await;
    assert_eq!((name, pane, server), bound("tm-b", "%4", NEW));
    assert_eq!(st, ManagedSessionState::Stopped);
    let (name, pane, server, _) = binding(&mgr, &c).await;
    assert_eq!((name, pane, server), bound("tm-c", "%6", NEW));
    assert!(tmux.mutations().is_empty());
}

/// #9313 critic finding: the replacement server runs a session under the
/// record's name whose one pane sits in another project. The automatic pass
/// answers `NoMatch` and leaves the record; a pane under the record's
/// `workspace_path` on the same pass still rebinds.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_pane_in_another_project_is_not_rebound_automatically() {
    let mut fake = RebindTmux::new(
        &["tm-a", "tm-b"],
        &[("%1", NEW, "tm-a"), ("%2", NEW, "tm-b")],
    );
    let foreign = PathBuf::from("/nonexistent-9313/other-project");
    fake.pane_cwds.insert("tm-a".into(), foreign);
    fake.pane_cwds
        .insert("tm-b".into(), PathBuf::from("/work/9313-proj/crates/x"));
    let tmux = Arc::new(fake);
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let a = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%12", OLD).await;
    let mut ours = make_active_test_record("tm-b", "t", "/work/9313-proj");
    ours.pane_id = Some("%8".into());
    ours.tmux_server = Some(OLD.into());
    let b = ours.id;
    mgr.store.write().await.upsert(ours).await.expect("seed b");

    let results = mgr.rebind_stale_panes().await;

    let found = |id: ManagedSessionId| results.iter().find(|(r, _)| *r == id).map(|(_, o)| o);
    assert!(
        matches!(found(a), Some(RebindOutcome::NoMatch(why)) if why.contains("other-project")),
        "{results:?}"
    );
    assert!(
        matches!(found(b), Some(RebindOutcome::Rebound { .. })),
        "{results:?}"
    );
    let (name, pane, server, st) = binding(&mgr, &a).await;
    assert_eq!((name, pane, server), bound("tm-a", "%12", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
    assert_eq!(binding(&mgr, &b).await.1.as_deref(), Some("%2"));
    assert!(tmux.mutations().is_empty());
}

/// #9313 critic finding: `tm sessions rebind --all` takes the automatic pass's
/// project gate, so a same-named pane from another project is not bound.
///
/// Test: this function IS the test.
#[tokio::test]
async fn rebind_all_does_not_bind_a_pane_from_another_project() {
    let mut fake = RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]);
    fake.pane_cwds.insert(
        "tm-a".into(),
        PathBuf::from("/nonexistent-9313/other-project"),
    );
    let tmux = Arc::new(fake);
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let a = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%12", OLD).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let all = rebind_all_core(&state).await;

    let RouteBody::Json(body) = all.body else {
        panic!("rebind --all answered {}: {:?}", all.status, all.body);
    };
    let row = body["results"]
        .as_array()
        .expect("results")
        .iter()
        .find(|r| r["id"] == a.to_string())
        .cloned();
    assert_eq!(
        row.as_ref().and_then(|r| r["outcome"].as_str()),
        Some("no_match"),
        "{body}"
    );
    let (name, pane, server, st) = binding(&mgr, &a).await;
    assert_eq!((name, pane, server), bound("tm-a", "%12", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
    assert!(tmux.mutations().is_empty());
}

/// #9313: another writer changes the record between the tmux read and the
/// write (a resume relaunched it in `%10`). The rebind answers `NoMatch` and
/// the record keeps what the other writer wrote.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_record_changed_mid_rebind_is_left_as_the_other_writer_left_it() {
    let tmux = Arc::new(RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%9", OLD).await;
    let before = mgr.get(&id).await.expect("record");
    let identity = tmux.pane_identity("%1").expect("identity");
    let mut moved = before.clone();
    moved.pane_id = Some("%10".into());
    moved.state = ManagedSessionState::Active;
    mgr.store
        .write()
        .await
        .upsert(moved)
        .await
        .expect("other writer");

    let outcome = mgr
        .write_rebind(&before, "tm-a", &identity)
        .await
        .expect("write");

    assert!(
        matches!(&outcome, RebindOutcome::NoMatch(why) if why.contains("changed while")),
        "{outcome:?}"
    );
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-a", "%10", OLD));
    assert_eq!(st, ManagedSessionState::Active);
}

/// #9313: `--tmux` names a session whose one pane another record already
/// holds on the live server (that record's session was renamed in tmux).
/// The rebind is ambiguous and neither record changes.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_pane_another_record_holds_refuses_a_tmux_rebind() {
    let tmux = Arc::new(RebindTmux::new(&["tm-x"], &[("%1", NEW, "tm-x")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let holder = seed(&mgr, "tm-old", ManagedSessionState::Active, "%1", NEW).await;
    let id = seed(&mgr, "tm-y", ManagedSessionState::Stopped, "%9", OLD).await;

    let outcome = mgr.rebind_session(&id, Some("tm-x")).await.expect("verb");

    assert!(
        matches!(&outcome, RebindOutcome::Ambiguous(why) if why.contains("already holds pane %1")),
        "{outcome:?}"
    );
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-y", "%9", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
    let (name, pane, server, st) = binding(&mgr, &holder).await;
    assert_eq!((name, pane, server), bound("tm-old", "%1", NEW));
    assert_eq!(st, ManagedSessionState::Active);
}

/// #9313 Fail-Open Check: the pane identity cannot be read on the AUTOMATIC
/// path, so the pass reports nothing for the record and leaves it unchanged.
///
/// Test: this function IS the test.
#[tokio::test]
async fn a_pane_identity_error_in_the_automatic_pass_changes_nothing() {
    let mut fake = RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]);
    fake.identity_fails = true;
    let (_dir, mgr) = manager(Arc::new(fake)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%9", OLD).await;

    let results = mgr.rebind_stale_panes().await;

    assert!(results.is_empty(), "{results:?}");
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-a", "%9", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
}

/// #9313 Fail-Open Check: the store write fails (read-only store directory).
/// The verb answers the store error, and neither the cached record nor the
/// one on disk carries the rebind, so a later save cannot persist it.
///
/// Test: this function IS the test.
#[cfg(unix)]
#[tokio::test]
async fn a_store_write_failure_leaves_the_record_unchanged() {
    use std::os::unix::fs::PermissionsExt;

    let tmux = Arc::new(RebindTmux::new(&["tm-a"], &[("%1", NEW, "tm-a")]));
    let (dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = seed(&mgr, "tm-a", ManagedSessionState::Stopped, "%9", OLD).await;
    let perms = std::fs::metadata(dir.path()).expect("meta").permissions();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555))
        .expect("make store dir read-only");

    let result = mgr.rebind_session(&id, None).await;

    // Restore first so TempDir cleanup works even when an assert fails.
    std::fs::set_permissions(dir.path(), perms).expect("restore perms");
    assert!(matches!(result, Err(ManagedError::Store(_))), "{result:?}");
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-a", "%9", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
    let disk = SessionStore::load(dir.path())
        .await
        .expect("load")
        .get(&id)
        .await
        .expect("on disk");
    assert_eq!(
        (disk.tmux_name, disk.pane_id, disk.tmux_server, disk.state),
        (
            "tm-a".into(),
            Some("%9".into()),
            Some(OLD.into()),
            ManagedSessionState::Stopped
        )
    );
}

/// A `Stopped` record named `name` whose front gate was answered (#9850).
///
/// Seeded `Provisioning` on the live server, answered through the `/answer`
/// route's claim write (`deny`, or an approve settled `Delivered`), stopped,
/// then left naming [`OLD`]: the record a tmux server replacement leaves
/// once the session is restored by name on the new server.
async fn answered_then_stopped(mgr: &SessionManager, name: &str, deny: bool) -> ManagedSessionId {
    use crate::session_manager::decision_tests::answer_front_gate;

    let id = seed(mgr, name, ManagedSessionState::Provisioning, "%1", NEW).await;
    answer_front_gate(mgr, &id, deny).await;
    mgr.stop_reporting(&id, StopCause::Deliberate)
        .await
        .expect("stop");
    let mut record = mgr.get(&id).await.expect("record");
    assert_eq!(record.state, ManagedSessionState::Stopped);
    record.tmux_server = Some(OLD.into());
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("old server");
    id
}

/// #9850: the automatic rebind skips a `Stopped` record its front gate
/// denied, on a replaced server; the record keeps its state and binding.
///
/// Why: the pass runs in boot reconcile and writes `Active`, so a stopped
/// denied task restored on a new tmux server would come back listed, and
/// treated, as a running session.
/// Test: this test; the no-hold control is
/// `rebind_still_moves_a_record_whose_front_gate_approved`.
#[tokio::test]
async fn the_automatic_rebind_skips_a_record_its_front_gate_denied() {
    let tmux = Arc::new(RebindTmux::new(&["tm-denied"], &[("%1", NEW, "tm-denied")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = answered_then_stopped(&mgr, "tm-denied", true).await;

    let results = mgr.rebind_stale_panes().await;

    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!(
        st,
        ManagedSessionState::Stopped,
        "the automatic pass reactivated a front-gate-denied record: {results:?}"
    );
    assert_eq!((name, pane, server), bound("tm-denied", "%1", OLD));
    assert!(results.is_empty(), "{results:?}");
}

/// #9850: `tm sessions rebind` refuses a `Stopped` record its front gate
/// denied: `InvalidState` from the verb, a 409 naming the front gate from
/// its route. The record keeps its state and binding.
///
/// Why: the verb writes `Active` like the automatic pass, on an operator's
/// word, but a denied launch is not the operator's to revive by rebinding.
/// Test: this test; the no-hold control is
/// `rebind_still_moves_a_record_whose_front_gate_approved`.
#[tokio::test]
async fn the_manual_rebind_refuses_a_record_its_front_gate_denied() {
    let tmux = Arc::new(RebindTmux::new(&["tm-denied"], &[("%1", NEW, "tm-denied")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = answered_then_stopped(&mgr, "tm-denied", true).await;
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));

    let verb = mgr.rebind_session(&id, None).await;

    assert!(
        matches!(&verb, Err(ManagedError::InvalidState(_, why)) if why.contains("front gate")),
        "the manual verb rebound a front-gate-denied record: {verb:?}"
    );
    let route = rebind_core(&state, &id.to_string(), None).await;
    assert_eq!(route.status, 409, "{:?}", route.body);
    let RouteBody::Text(why) = &route.body else {
        panic!("rebind answered {:?}", route.body);
    };
    assert!(why.contains("front gate"), "{why}");
    let (name, pane, server, st) = binding(&mgr, &id).await;
    assert_eq!((name, pane, server), bound("tm-denied", "%1", OLD));
    assert_eq!(st, ManagedSessionState::Stopped);
}

/// #9850 (control): an approved front-gate answer is not a hold, so both
/// rebind paths still move a stopped record that carries one.
#[tokio::test]
async fn rebind_still_moves_a_record_whose_front_gate_approved() {
    let tmux = Arc::new(RebindTmux::new(&["tm-auto"], &[("%1", NEW, "tm-auto")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let auto = answered_then_stopped(&mgr, "tm-auto", false).await;

    let results = mgr.rebind_stale_panes().await;

    assert!(
        matches!(results.as_slice(), [(rid, RebindOutcome::Rebound { .. })] if *rid == auto),
        "{results:?}"
    );
    assert_eq!(binding(&mgr, &auto).await.3, ManagedSessionState::Active);

    let tmux = Arc::new(RebindTmux::new(&["tm-verb"], &[("%1", NEW, "tm-verb")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let verb = answered_then_stopped(&mgr, "tm-verb", false).await;

    let outcome = mgr.rebind_session(&verb, None).await.expect("verb");

    assert!(
        matches!(outcome, RebindOutcome::Rebound { .. }),
        "{outcome:?}"
    );
    assert_eq!(binding(&mgr, &verb).await.3, ManagedSessionState::Active);
}

/// #9850: boot reconcile's live arm keeps a `Stopped` record its front gate
/// denied `Stopped`, after a tmux server replacement restored its session
/// name on the new server.
///
/// Why: the automatic rebind skips the record, but the live arm a few lines
/// later matched it by name and wrote `Active`, so a daemon restart listed
/// the denied task as running.
/// Test: this test; the no-hold control is
/// `boot_reconcile_still_readopts_a_stopped_record_whose_front_gate_approved`.
#[tokio::test]
async fn boot_reconcile_keeps_a_stopped_front_gate_denied_record_stopped() {
    let tmux = Arc::new(RebindTmux::new(&["tm-denied"], &[("%1", NEW, "tm-denied")]));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = answered_then_stopped(&mgr, "tm-denied", true).await;

    let report = mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_eq!(
        binding(&mgr, &id).await.3,
        ManagedSessionState::Stopped,
        "boot reconcile re-adopted a front-gate-denied record: {report:?}"
    );
}

/// #9850 (control): an approved front-gate answer is not a hold, so the
/// live arm still re-adopts a `Stopped` record carrying one as `Active`. The
/// record names the live server, so the automatic rebind leaves it to the
/// live arm.
#[tokio::test]
async fn boot_reconcile_still_readopts_a_stopped_record_whose_front_gate_approved() {
    let tmux = Arc::new(RebindTmux::new(
        &["tm-approved"],
        &[("%1", NEW, "tm-approved")],
    ));
    let (_dir, mgr) = manager(Arc::clone(&tmux)).await;
    let id = answered_then_stopped(&mgr, "tm-approved", false).await;
    let mut record = mgr.get(&id).await.expect("record");
    record.tmux_server = Some(NEW.into());
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("live server");

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_eq!(binding(&mgr, &id).await.3, ManagedSessionState::Active);
}

/// #14511: while the Architect's automatic restart is open, a listing leaves
/// its record on the lost server, so a launch that fails is shown on it and
/// its own server is never the next lost one. Once closed, it is rebound.
#[tokio::test]
async fn the_automatic_rebind_waits_for_an_open_architect_restart_14511() {
    let name = "tm-architect";
    let tmux = Arc::new(RebindTmux::new(&[name], &[("%1", NEW, name)]));
    let (_dir, mgr) = manager(tmux).await;
    let id = seed(&mgr, name, ManagedSessionState::Stopped, "%0", OLD).await;
    let mut record = mgr.get(&id).await.expect("record");
    record.kind = SessionKind::Architect;
    mgr.store.write().await.upsert(record).await.expect("kind");

    mgr.record_restart_attempt(OLD, false).expect("open");
    assert!(mgr.rebind_stale_panes().await.is_empty());
    let (_, _, server, state) = binding(&mgr, &id).await;
    assert_eq!(server.as_deref(), Some(OLD));
    assert_eq!(state, ManagedSessionState::Stopped);

    mgr.record_restart_attempt(OLD, true).expect("closed");
    mgr.rebind_stale_panes().await;
    let (_, _, server, state) = binding(&mgr, &id).await;
    assert_eq!(server.as_deref(), Some(NEW));
    assert_eq!(state, ManagedSessionState::Active);
}

/// A tmux server proven dead on any host: it started before every boot.
const DEAD: &str = "2147483646:1";

/// The Architect's record in `state` on server [`DEAD`], its session live on
/// [`NEW`], and the attempt for `DEAD` left open by an earlier daemon (#14511).
async fn orphaned_attempt(
    state: ManagedSessionState,
) -> (tempfile::TempDir, Arc<SessionManager>, ManagedSessionId) {
    let name = "tm-architect";
    let tmux = Arc::new(RebindTmux::new(&[name], &[("%1", NEW, name)]));
    let (dir, mgr) = manager(tmux).await;
    let id = seed(&mgr, name, state, "%0", DEAD).await;
    let mut record = mgr.get(&id).await.expect("record");
    record.kind = SessionKind::Architect;
    mgr.store.write().await.upsert(record).await.expect("kind");
    mgr.record_restart_attempt(DEAD, false).expect("open");
    (dir, mgr, id)
}

/// One tick of a daemon's auto-resume loop over `mgr`, with the switch `on`.
async fn architect_tick(dir: &tempfile::TempDir, mgr: &Arc<SessionManager>, on: bool) {
    let cfg = SupervisorConfig {
        auto_resume: on,
        classify_idle: false,
        ..SupervisorConfig::default()
    };
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(mgr)));
    AutoResumeLoop::new(Arc::clone(mgr), cfg, dir.path().join("no-switch-file"))
        .with_architect_restart(state)
        .tick()
        .await;
}

/// #14511: a daemon that stopped during the launch leaves the attempt open,
/// and the next boot sets the live session's record `Active` on the dead
/// server. A tick closes that attempt, also with the switch off, so the
/// record moves to the live server and its next loss gets its own restart.
#[tokio::test]
async fn a_tick_closes_an_attempt_whose_architect_runs_14511() {
    for on in [false, true] {
        let (dir, mgr, id) = orphaned_attempt(ManagedSessionState::Active).await;

        architect_tick(&dir, &mgr, on).await;
        mgr.rebind_stale_panes().await;

        let attempt = mgr.restart_attempt().expect("read").expect("an attempt");
        assert!(attempt.settled, "switch {on}: the attempt is still open");
        assert_eq!(attempt.server, DEAD, "switch {on}");
        let (_, _, server, state) = binding(&mgr, &id).await;
        assert_eq!(server.as_deref(), Some(NEW), "switch {on}");
        assert_eq!(state, ManagedSessionState::Active, "switch {on}");
    }
}

/// #14511: a failed restart whose session still runs is rebound `Active`.
/// The reason is on that record too, where `tm session ls` prints it.
#[tokio::test]
async fn a_failed_restart_is_shown_on_an_active_architect_14511() {
    let (dir, mgr, id) = orphaned_attempt(ManagedSessionState::Stopped).await;

    architect_tick(&dir, &mgr, true).await;

    let record = mgr.get(&id).await.expect("record");
    assert_eq!(record.state, ManagedSessionState::Active);
    assert_eq!(record.tmux_server.as_deref(), Some(NEW));
    let why = "the daemon stopped before the launch ended";
    assert!(
        record.task.contains(" [error: ") && record.task.contains(why),
        "the reason is not on the record: {}",
        record.task
    );
    // A second tick adds nothing: the failure is reported once.
    architect_tick(&dir, &mgr, true).await;
    let again = mgr.get(&id).await.expect("record");
    assert_eq!(again.task, record.task);
}
