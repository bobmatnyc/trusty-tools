//! Tests for #14627: `DELETE /sessions/{id}` acts on the row it names, never
//! on another session that carries the same tmux name.
//!
//! Hermetic: the by-name kill of the project route goes to a scripted tmux
//! that logs its argv; every pane question goes to [`Host`], an in-memory
//! driver. Answers are read as JSON, as a client reads them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::client::http_client::launch_claim::Registered;
use crate::client::{CommandExecutor, CommandResult, DaemonClient, TrustyCommand};
use crate::core::host_state_gate::ALLOW_HOST_STATE_ENV;
use crate::core::session::{ControlModel, Session, SessionId, SessionStatus, TmuxIdentity};
use crate::daemon::orphan_gc::PaneInfo;
use crate::daemon::rpc::sessions_legacy_ops;
use crate::daemon::state::DaemonState;
use crate::secret_source::test_env::EnvVarGuard;
use crate::session_manager::pane_identity::PaneIdentity;
use crate::session_manager::tests::make_active_test_record;
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionManager,
};

/// The tmux name every row and record below carries.
const NAME: &str = "api";
/// The server instance every pane below runs on.
const INSTANCE: &str = "4242:1700000000";
/// The socket of the second tmux server.
const OTHER_SOCKET: &str = "/sockets/tm-ws-other";
/// A pid no process has, so the idle probe finds no child.
const NO_PROCESS: u32 = 9_999_999;

/// One live pane: its `%N`, its session's `$N` and its foreground command.
#[derive(Clone)]
struct Pane {
    pane_id: &'static str,
    session_id: &'static str,
    command: &'static str,
}

/// An in-memory tmux whose every session is named [`NAME`].
#[derive(Default)]
struct Host {
    panes: Mutex<Vec<Pane>>,
    /// Every kill asked of this server.
    kills: Mutex<Vec<String>>,
    servers: HashMap<String, Arc<Host>>,
    /// No probe of this server answers.
    down: bool,
    /// A kill by session id fails.
    kill_fails: bool,
}

impl Host {
    fn with(panes: &[Pane]) -> Self {
        Self {
            panes: Mutex::new(panes.to_vec()),
            ..Self::default()
        }
    }

    fn kills(&self) -> Vec<String> {
        self.kills.lock().expect("kills").clone()
    }
}

/// A pane running `command` in session `$N`.
fn pane(pane_id: &'static str, session_id: &'static str, command: &'static str) -> Pane {
    Pane {
        pane_id,
        session_id,
        command,
    }
}

fn unavailable() -> ManagedError {
    ManagedError::TmuxUnavailable("fake: no server".into())
}

impl ManagedTmuxDriver for Host {
    fn create_session(&self, _n: &str, _w: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn kill_session(&self, name: &str) -> Result<(), ManagedError> {
        self.kills
            .lock()
            .expect("kills")
            .push(format!("name {name}"));
        Ok(())
    }
    fn kill_session_id(&self, name: &str, id: &str) -> Result<(), ManagedError> {
        self.kills
            .lock()
            .expect("kills")
            .push(format!("{id} {name}"));
        if self.kill_fails {
            return Err(unavailable());
        }
        self.panes
            .lock()
            .expect("panes")
            .retain(|p| p.session_id != id);
        Ok(())
    }
    fn send_line(&self, _n: &str, _t: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn capture(&self, _n: &str, _l: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        if self.down {
            return Err(unavailable());
        }
        let live = !self.panes.lock().expect("panes").is_empty();
        Ok(live.then(|| NAME.to_string()).into_iter().collect())
    }
    fn pane_exists_checked(&self, _name: &str, pane_id: &str) -> Option<bool> {
        let panes = self.panes.lock().expect("panes");
        (!self.down).then(|| panes.iter().any(|p| p.pane_id == pane_id))
    }
    fn pane_identity(&self, pane_id: &str) -> Result<PaneIdentity, ManagedError> {
        let panes = self.panes.lock().expect("panes");
        let found = panes.iter().find(|p| p.pane_id == pane_id);
        let found = found.ok_or_else(unavailable)?;
        Ok(PaneIdentity {
            pane_id: pane_id.to_owned(),
            session_id: found.session_id.into(),
            server: INSTANCE.into(),
            session_name: NAME.into(),
        })
    }
    fn session_panes(&self, name: &str) -> Result<Vec<PaneInfo>, ManagedError> {
        let panes = self.panes.lock().expect("panes");
        Ok(panes
            .iter()
            .map(|p| PaneInfo {
                session_name: name.to_owned(),
                pane_current_command: p.command.into(),
                pane_pid: Some(NO_PROCESS),
                pane_id: Some(p.pane_id.into()),
                pane_current_path: None,
            })
            .collect())
    }
    fn on_server(&self, server: &str) -> Option<Arc<dyn ManagedTmuxDriver>> {
        self.servers
            .get(server)
            .map(|s| Arc::clone(s) as Arc<dyn ManagedTmuxDriver>)
    }
}

/// A daemon state over `host`, with a logging fake tmux binary.
struct Fixture {
    dir: tempfile::TempDir,
    state: Arc<DaemonState>,
    mgr: Arc<SessionManager>,
}

impl Fixture {
    async fn new(host: &Arc<Host>) -> Self {
        let dir = crate::test_support::hermetic_temp_dir();
        let driver = Arc::clone(host) as Arc<dyn ManagedTmuxDriver>;
        let mgr = SessionManager::new(&dir.path().join("sm"), driver)
            .await
            .expect("manager");
        let mgr = Arc::new(mgr);
        let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));
        Self { dir, state, mgr }
    }

    /// Register a project row named [`NAME`]; `pane_id` is its recorded pane.
    fn row(&self, status: SessionStatus, pane_id: Option<&str>, socket: Option<&str>) -> SessionId {
        let id = SessionId::new();
        let mut session = Session::new(id, "/tmp/p", ControlModel::Tmux, None);
        session.tmux_name = NAME.into();
        session.status = status;
        session.tmux_socket = socket.map(PathBuf::from);
        session.tmux_identity = pane_id.map(|pane_id| TmuxIdentity {
            pane_id: pane_id.into(),
            server: INSTANCE.into(),
            session_id: "$1".into(),
        });
        self.state.register_session(session);
        id
    }

    /// Seed a managed record named [`NAME`] that captured `pane_id`.
    async fn record(
        &self,
        state: ManagedSessionState,
        pane_id: &str,
        socket: Option<&str>,
    ) -> ManagedSessionId {
        // One workspace per record: a decommission refuses a workspace that
        // another Active record holds, and that refusal would hide a missing
        // server comparison.
        let workspace = format!("/tmp/ws-14627-{}", uuid::Uuid::new_v4());
        let mut record = make_active_test_record(NAME, "t", &workspace);
        record.state = state;
        record.pane_id = Some(pane_id.into());
        record.tmux_server = Some(INSTANCE.into());
        record.tmux_socket = socket.map(PathBuf::from);
        let id = record.id;
        let mut store = self.mgr.store.write().await;
        store.upsert(record).await.expect("seed");
        id
    }

    async fn state_of(&self, id: &ManagedSessionId) -> ManagedSessionState {
        self.mgr.get(id).await.expect("record").state
    }

    /// `DELETE /sessions/{id}`: the answer, and the by-name kills it ran.
    async fn delete(&self, id: SessionId) -> (Value, Vec<String>) {
        let (answer, by_name) = self.delete_with(id, "exit 0").await;
        assert!(self.state.session(id).is_none(), "the row stayed");
        (answer.expect("the row is removed"), by_name)
    }

    /// [`Self::delete`] on a tmux binary that answers with `script`, after it
    /// logged its argv. `Err` is the daemon's refusal.
    async fn delete_with(
        &self,
        id: SessionId,
        script: &str,
    ) -> (Result<Value, String>, Vec<String>) {
        // A run under a scratch `$HOME` still reaches the fake binary.
        let _host = EnvVarGuard::set(ALLOW_HOST_STATE_ENV, "1");
        let log = self.dir.path().join("calls.log");
        let bin = self.dir.path().join("fake-tmux");
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{script}\n", log.display());
        // See #10248
        trusty_common::exec_stub::write_executable(&bin, script).expect("write fake tmux");
        let answer = crate::core::tmux::with_tmux_binary(
            bin,
            sessions_legacy_ops::remove_session(&self.state, &id.0.to_string()),
        )
        .await;
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let kills = calls.lines().filter(|l| l.contains("kill-session"));
        (
            answer
                .map(|a| serde_json::to_value(a).expect("answer"))
                .map_err(|e| e.to_string()),
            kills.map(str::to_owned).collect(),
        )
    }
}

/// The note that a tmux session was left running, if the answer has one.
fn note(answer: &Value) -> Option<&str> {
    answer.get("runtime_left_running").and_then(Value::as_str)
}

/// #14627, the reported case: a stopped row and a live session share one name
/// on one server. The live session, its row and its record stay.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stopped_row_leaves_the_live_session_of_its_name_14627() {
    let host = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let fx = Fixture::new(&host).await;
    let dead = fx.row(SessionStatus::Stopped, Some("%1"), None);
    let live = fx.row(SessionStatus::Active, Some("%2"), None);
    let record = fx.record(ManagedSessionState::Active, "%2", None).await;

    let (answer, by_name) = fx.delete(dead).await;

    assert!(by_name.is_empty(), "killed the live session: {by_name:?}");
    assert!(host.kills().is_empty(), "{:?}", host.kills());
    assert_eq!(fx.state_of(&record).await, ManagedSessionState::Active);
    assert!(fx.state.session(live).is_some(), "the live row is gone");
    assert!(note(&answer).is_some_and(|n| n.contains(NAME)), "{answer}");
}

/// #14627: the live session is on another tmux server. Nothing there is
/// touched, and nothing of the stopped row is left, so there is no note.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stopped_row_leaves_another_servers_session_14627() {
    let other = Arc::new(Host::with(&[pane("%1", "$1", "claude")]));
    let host = Arc::new(Host {
        servers: HashMap::from([("tm-ws-other".to_string(), Arc::clone(&other))]),
        ..Host::default()
    });
    let fx = Fixture::new(&host).await;
    let dead = fx.row(SessionStatus::Stopped, Some("%1"), None);
    let record = fx
        .record(ManagedSessionState::Active, "%1", Some(OTHER_SOCKET))
        .await;

    let (answer, by_name) = fx.delete(dead).await;

    assert_eq!(fx.state_of(&record).await, ManagedSessionState::Active);
    assert!(other.kills().is_empty(), "{:?}", other.kills());
    assert!(by_name.is_empty(), "{by_name:?}");
    assert_eq!(note(&answer), None, "{answer}");
}

/// #14627: DELETE by the live row's own id works as before. It ends the
/// session and decommissions its managed twin (#1454).
#[serial_test::serial]
#[tokio::test]
async fn delete_of_the_live_row_ends_its_session_as_before_14627() {
    let host = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let fx = Fixture::new(&host).await;
    fx.row(SessionStatus::Stopped, Some("%1"), None);
    let live = fx.row(SessionStatus::Active, Some("%2"), None);
    let record = fx.record(ManagedSessionState::Active, "%2", None).await;

    let (answer, by_name) = fx.delete(live).await;

    assert_eq!(by_name.len(), 1, "one kill by name: {by_name:?}");
    assert_eq!(
        fx.state_of(&record).await,
        ManagedSessionState::Decommissioned
    );
    assert_eq!(note(&answer), None, "{answer}");
}

/// #14627: DELETE of a live row decommissions no record of another server and
/// none that can still be resumed.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_spares_records_that_are_not_its_own_14627() {
    let other = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let host = Arc::new(Host {
        servers: HashMap::from([("tm-ws-other".to_string(), Arc::clone(&other))]),
        ..Host::with(&[pane("%2", "$2", "claude")])
    });
    let fx = Fixture::new(&host).await;
    let live = fx.row(SessionStatus::Active, Some("%2"), None);
    let elsewhere = fx
        .record(ManagedSessionState::Active, "%2", Some(OTHER_SOCKET))
        .await;
    // The live row's own pane, so only its state spares it.
    let errored = fx.record(ManagedSessionState::Errored, "%2", None).await;
    let stale = fx.record(ManagedSessionState::Active, "%9", None).await;

    fx.delete(live).await;

    assert_eq!(fx.state_of(&elsewhere).await, ManagedSessionState::Active);
    assert!(other.kills().is_empty(), "{:?}", other.kills());
    assert_eq!(fx.state_of(&errored).await, ManagedSessionState::Errored);
    // Its pane is not in the session that ended, so it is another session's.
    assert_eq!(fx.state_of(&stale).await, ManagedSessionState::Active);
}

/// #14627: a live row whose name another session took since ends nothing.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_whose_name_was_taken_kills_nothing_14627() {
    let host = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let fx = Fixture::new(&host).await;
    let stale = fx.row(SessionStatus::Active, Some("%1"), None);
    let record = fx.record(ManagedSessionState::Active, "%2", None).await;

    let (answer, by_name) = fx.delete(stale).await;

    assert!(by_name.is_empty(), "{by_name:?}");
    assert_eq!(fx.state_of(&record).await, ManagedSessionState::Active);
    assert!(note(&answer).is_some(), "{answer}");
}

/// #14627: the leftover shell of a stopped row is ended, by the session id its
/// ownership was proved for, and that is a full success.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stopped_row_ends_the_pane_it_alone_owns_14627() {
    let host = Arc::new(Host::with(&[pane("%1", "$1", "zsh")]));
    let fx = Fixture::new(&host).await;
    let dead = fx.row(SessionStatus::Stopped, Some("%1"), None);

    let (answer, by_name) = fx.delete(dead).await;

    assert_eq!(host.kills(), ["$1 api"]);
    assert!(by_name.is_empty(), "{by_name:?}");
    assert_eq!(note(&answer), None, "{answer}");
}

/// #14627: every case where the pane is not provably the stopped row's alone
/// keeps the pane, and the answer names it.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stopped_row_keeps_a_pane_it_cannot_prove_14627() {
    let shell = || Host::with(&[pane("%1", "$1", "zsh")]);
    let busy = || Host::with(&[pane("%1", "$1", "claude")]);
    let split = || Host::with(&[pane("%1", "$1", "zsh"), pane("%2", "$1", "zsh")]);
    let down = || Host {
        down: true,
        ..shell()
    };
    for (case, host, own_pane) in [
        ("no recorded pane", shell(), None),
        ("a program runs in it", busy(), Some("%1")),
        ("the session has a second pane", split(), Some("%1")),
        ("tmux does not answer", down(), Some("%1")),
    ] {
        let host = Arc::new(host);
        let fx = Fixture::new(&host).await;
        let dead = fx.row(SessionStatus::Stopped, own_pane, None);

        let (answer, by_name) = fx.delete(dead).await;

        assert!(by_name.is_empty(), "{case}: {by_name:?}");
        assert!(host.kills().is_empty(), "{case}: {:?}", host.kills());
        assert!(note(&answer).is_some(), "{case}: {answer}");
    }
}

/// #14627: a pane that another row or a resumable record also claims stays.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stopped_row_keeps_a_pane_another_claims_14627() {
    for case in ["row", "record", "unreadable store"] {
        let host = Arc::new(Host::with(&[pane("%1", "$1", "zsh")]));
        let fx = Fixture::new(&host).await;
        let dead = fx.row(SessionStatus::Stopped, Some("%1"), None);
        let record = fx.record(ManagedSessionState::Stopped, "%1", None).await;
        if case != "record" {
            let mut store = fx.mgr.store.write().await;
            store.remove(&record).await.expect("no record claims it");
        }
        if case == "row" {
            fx.row(SessionStatus::Active, None, None);
        }
        if case == "unreadable store" {
            let path = fx.mgr.data_dir().join("sessions.json");
            std::fs::write(path, b"{ not json ]").expect("break the store");
        }

        let (answer, by_name) = fx.delete(dead).await;

        assert!(by_name.is_empty(), "{case}: {by_name:?}");
        assert!(host.kills().is_empty(), "{case}: {:?}", host.kills());
        assert!(note(&answer).is_some(), "{case}: {answer}");
    }
}

/// #14627: a failed kill is not a full success.
#[serial_test::serial]
#[tokio::test]
async fn delete_reports_a_leftover_pane_it_could_not_end_14627() {
    let host = Arc::new(Host {
        kill_fails: true,
        ..Host::with(&[pane("%1", "$1", "zsh")])
    });
    let fx = Fixture::new(&host).await;
    let dead = fx.row(SessionStatus::Stopped, Some("%1"), None);

    let (answer, _) = fx.delete(dead).await;

    assert!(note(&answer).is_some(), "{answer}");
}

/// Delete a live row on `socket` with a managed twin, through a tmux that
/// answers with `script` and so does not end the session. The answer must be a
/// failure that says why, and row and record must still lead to the session.
async fn assert_failed_kill_keeps_the_row(fx: &Fixture, socket: Option<&str>, script: &str) {
    let live = fx.row(SessionStatus::Active, Some("%2"), socket);
    let record = fx.record(ManagedSessionState::Active, "%2", socket).await;

    let (answer, _) = fx.delete_with(live, script).await;

    let why = answer.expect_err("a session that may still run was reported as ended");
    assert!(why.contains(NAME) && why.contains("may still run"), "{why}");
    assert!(why.contains(&live.0.to_string()), "no row named: {why}");
    assert!(fx.state.session(live).is_some(), "no row leads to it");
    assert_eq!(fx.state_of(&record).await, ManagedSessionState::Active);
}

/// #14627: the row's server is outside the daemon's socket directory, so the
/// kill is skipped while that server still answers.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_on_an_unreachable_server_is_no_success_14627() {
    let fx = Fixture::new(&Arc::new(Host::default())).await;
    let socket = fx.dir.path().join("tm-ws-else");
    let _server = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let socket = socket.to_str().expect("utf-8");

    assert_failed_kill_keeps_the_row(&fx, Some(socket), "exit 0").await;
}

/// #14627: tmux refuses the kill and still has the session.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_whose_kill_fails_is_no_success_14627() {
    let host = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let fx = Fixture::new(&host).await;
    let script = "case \"$*\" in *kill-session*) echo 'fake failure' >&2; exit 1;; esac\nexit 0";

    assert_failed_kill_keeps_the_row(&fx, None, script).await;
}

/// #14627: no tmux call answers, so nobody knows whether the session runs.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_while_tmux_does_not_answer_is_no_success_14627() {
    let host = Arc::new(Host {
        down: true,
        ..Host::default()
    });
    let fx = Fixture::new(&host).await;

    assert_failed_kill_keeps_the_row(&fx, None, "echo 'lost server' >&2; exit 1").await;
}

/// #14627: a kill that fails because the session or its server is gone is a
/// full success, as before: the row is removed and its record decommissioned.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_live_row_whose_session_is_gone_succeeds_14627() {
    let elsewhere = "/no-such-dir-14627/tm-ws-gone";
    for (socket, stderr) in [
        (None, "can't find session: api"),
        (None, "no server running on /tmp/tmux-1/default"),
        (
            None,
            "error connecting to /tmp/x (No such file or directory)",
        ),
        (Some(elsewhere), "not asked"),
    ] {
        let fx = Fixture::new(&Arc::new(Host::default())).await;
        let live = fx.row(SessionStatus::Active, None, socket);

        let script = format!("echo \"{stderr}\" >&2; exit 1");
        let (answer, _) = fx.delete_with(live, &script).await;

        let answer = answer.expect(stderr);
        assert_eq!(note(&answer), None, "{stderr}: {answer}");
        assert!(fx.state.session(live).is_none(), "{stderr}: the row stayed");
    }
}

/// #14627: a row that still reads live but recorded no pane is a dead row when
/// another live row proves that the session of that name is its own.
#[serial_test::serial]
#[tokio::test]
async fn delete_of_a_stale_live_row_spares_the_proven_owner_of_its_name_14627() {
    let host = Arc::new(Host::with(&[pane("%2", "$2", "claude")]));
    let fx = Fixture::new(&host).await;
    let stale = fx.row(SessionStatus::Active, None, None);
    let owner = fx.row(SessionStatus::Active, Some("%2"), None);
    let record = fx.record(ManagedSessionState::Active, "%2", None).await;

    let (answer, by_name) = fx.delete(stale).await;

    assert!(
        by_name.is_empty(),
        "killed the owner's session: {by_name:?}"
    );
    assert_eq!(fx.state_of(&record).await, ManagedSessionState::Active);
    assert!(fx.state.session(owner).is_some(), "the owner's row is gone");
    let owner = owner.0.to_string();
    assert!(
        note(&answer).is_some_and(|n| n.contains(&owner)),
        "{answer}"
    );
}

/// #14627: the note about a leftover shell that may be the row's own names a
/// way to look at it and end it. One of another session names none.
#[serial_test::serial]
#[tokio::test]
async fn the_note_of_a_kept_shell_names_a_way_to_end_it_14627() {
    for (own_pane, live_pane, hint) in [(None, "%1", true), (Some("%1"), "%2", false)] {
        let host = Arc::new(Host::with(&[pane(live_pane, "$1", "zsh")]));
        let fx = Fixture::new(&host).await;
        let dead = fx.row(SessionStatus::Stopped, own_pane, None);

        let (answer, _) = fx.delete(dead).await;

        let note = note(&answer).expect("a note");
        assert_eq!(note.contains("tmux attach -t '=api'"), hint, "{note}");
    }
}

/// #14627: a client passes on the daemon's reason when a live row's session
/// could not be ended.
#[tokio::test]
async fn clients_say_why_a_session_may_still_run_14627() {
    use axum::{Json, Router, http::StatusCode, routing::delete};
    let app = Router::new().route(
        "/sessions/{id}",
        delete(|| async {
            let body = serde_json::json!({ "error": "session 'api' may still run: fake" });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let killed = CommandExecutor::new(url.clone())
        .execute(TrustyCommand::Kill {
            session_id: "row-1".into(),
        })
        .await;
    match killed {
        CommandResult::Error(text) => assert!(text.contains("may still run: fake"), "{text}"),
        other => panic!("expected Error, got {other:?}"),
    }
    let client = DaemonClient::new(&url);
    let err = client.kill_session("row-1").await.expect_err("not a stop");
    assert!(
        format!("{err:#}").contains("may still run: fake"),
        "{err:#}"
    );
    let undone = Registered::new(&client, Some(SessionId::new()))
        .fail(anyhow::anyhow!("launch failed"))
        .await;
    let undone = format!("{undone:#}");
    assert!(undone.contains("may still run: fake"), "{undone}");
    server.abort();
}

/// #14627: the callers that say "stopped" or "killed" do not say it when the
/// daemon left the tmux session running.
#[tokio::test]
async fn clients_do_not_report_a_kill_that_left_the_session_running_14627() {
    use axum::{Json, Router, routing::delete};
    let app = Router::new().route(
        "/sessions/{id}",
        delete(|| async {
            Json(serde_json::json!({
                "removed": "row-1",
                "runtime_left_running": "tmux session 'api' was left running",
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let client = DaemonClient::new(&url);
    let err = client.kill_session("row-1").await.expect_err("not a stop");
    assert!(format!("{err:#}").contains("left running"), "{err:#}");
    let killed = CommandExecutor::new(url.clone())
        .execute(TrustyCommand::Kill {
            session_id: "row-1".into(),
        })
        .await;
    match killed {
        CommandResult::Error(text) => assert!(text.contains("left running"), "{text}"),
        other => panic!("expected Error, got {other:?}"),
    }
    let undone = Registered::new(&client, Some(SessionId::new()))
        .fail(anyhow::anyhow!("launch failed"))
        .await;
    assert!(format!("{undone:#}").contains("left running"), "{undone:#}");
    server.abort();
}
