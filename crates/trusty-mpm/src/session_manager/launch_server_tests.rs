//! Tests for `launch_server` (#10101): a fresh PM launch creates its session
//! on its workspace's tmux server and records that server's socket.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::daemon::tmux::TmuxDriver;
use crate::session_manager::real_tmux::FakeNoopTmuxDriver;
use crate::session_manager::{RealTmuxDriver, SessionManager};

/// A scratch dir with a fake tmux that logs every argv and answers nothing,
/// and a real driver over it whose socket directory is that scratch dir.
fn real_driver() -> (tempfile::TempDir, PathBuf, RealTmuxDriver) {
    let dir = crate::test_support::hermetic_temp_dir();
    let log = dir.path().join("calls.log");
    let bin = dir.path().join("fake-tmux");
    let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", log.display());
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    let driver = TmuxDriver::with_tmux_path_for_test(bin.to_string_lossy().into_owned());
    let driver =
        RealTmuxDriver::from_driver_for_test(driver).with_socket_dir_for_test(dir.path().into());
    (dir, log, driver)
}

/// The manager's data dir under a scratch framework root (`<dir>/.trusty-mpm`),
/// so nothing the manager deploys reaches the operator's home.
fn scratch_data_dir(dir: &std::path::Path) -> PathBuf {
    let data = dir.join(".trusty-mpm").join("session-manager");
    std::fs::create_dir_all(&data).expect("data dir");
    data
}

/// #10101 (owner ruling 2026-11-18): with `TM_WORKSPACE_TMUX` unset, the
/// daemon and the CLI both launch on the default server. Red on d4ab972f18,
/// where an unset variable picked the `tm-ws-*` server.
#[serial_test::serial]
#[test]
fn with_no_env_a_launch_stays_on_the_default_server() {
    let (dir, _log, tmux) = real_driver();
    assert!(launch_target_with(&tmux, dir.path(), None).is_none());
    assert!(cli_launch_server_with(dir.path(), None, dir.path()).is_none());
}

/// #10101: only `TM_WORKSPACE_TMUX=1` reaches the workspace server.
#[serial_test::serial]
#[test]
fn only_the_opt_in_reaches_the_workspace_server() {
    let (dir, _log, tmux) = real_driver();
    assert!(opted_in(Some("1")));
    assert!(opted_in(Some(" 1 ")));
    assert!(!opted_in(Some("0")));
    assert!(!opted_in(None));
    assert!(launch_target_with(&tmux, dir.path(), Some("0")).is_none());
    let (_, socket) = launch_target_with(&tmux, dir.path(), Some("1")).expect("workspace server");
    assert_eq!(
        socket,
        dir.path()
            .join(crate::core::tmux_server::workspace_server_name(dir.path()))
    );
    // A driver that reaches no named server launches on the default server.
    assert!(launch_target_with(&FakeNoopTmuxDriver, dir.path(), Some("1")).is_none());
}

/// #10101 (ruling 2026-11-18): with `TM_WORKSPACE_TMUX` unset, a create
/// stores no socket and creates its session on the default server.
#[serial_test::serial]
#[tokio::test]
async fn with_no_env_a_create_stores_no_socket() {
    let _env = crate::secret_source::test_env::EnvVarGuard::unset(WORKSPACE_TMUX_ENV);
    let (dir, log, tmux) = real_driver();
    let workspace = dir.path().join("repo");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mgr = SessionManager::new(&scratch_data_dir(dir.path()), Arc::new(tmux))
        .await
        .expect("manager");
    let record = mgr
        .create("task".into(), Some(workspace), None, None, None, None)
        .await
        .expect("create");
    assert_eq!(record.tmux_socket, None);
    let calls = std::fs::read_to_string(&log).expect("log");
    assert!(
        calls.lines().all(|l| !l.starts_with("-L ")),
        "a call reached a named server: {calls}"
    );
}

/// The create path starts the workspace server, creates the session there and
/// nowhere else, and stores the server's socket on the record; the record
/// then routes to that server. Red on 420b3717bf, which created every session
/// on the default server and stored no socket.
#[serial_test::serial]
#[tokio::test]
async fn a_fresh_launch_creates_its_session_on_the_workspace_server() {
    // #10101: the workspace server is opt-in since the 2026-11-18 ruling.
    let _opt_in = crate::secret_source::test_env::EnvVarGuard::set(WORKSPACE_TMUX_ENV, "1");
    let (dir, log, tmux) = real_driver();
    let workspace = dir.path().join("repo");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let server = crate::core::tmux_server::workspace_server_name(&workspace);
    let data = scratch_data_dir(dir.path());
    let mgr = SessionManager::new(&data, Arc::new(tmux))
        .await
        .expect("manager");

    let record = mgr
        .create(
            "task".into(),
            Some(workspace.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");

    assert_eq!(record.tmux_socket, Some(dir.path().join(&server)));
    let calls = std::fs::read_to_string(&log).expect("log");
    let on_server = format!("-L {server} ");
    let creates: Vec<&str> = calls
        .lines()
        .filter(|l| l.contains("new-session"))
        .collect();
    assert!(!creates.is_empty(), "{calls}");
    assert!(
        creates.iter().all(|l| l.starts_with(&on_server)),
        "a session was created off the workspace server: {calls}"
    );
    assert!(
        calls
            .lines()
            .any(|l| l == format!("-L {server} start-server")),
        "the workspace server was not started: {calls}"
    );
    assert!(
        mgr.tmux_driver_for(&record)
            .is_ok_and(|_| crate::session_manager::tmux_route::route(
                mgr.tmux_driver().as_ref(),
                &record
            )
            .is_ok_and(|t| t.is_named())),
        "the record routes to its server"
    );
}

/// Error arm (Fail-Open Check): a workspace server that crashed leaves a
/// socket that refuses (ECONNREFUSED). Resume starts that server again, reads
/// it as empty and recreates the pane on it. Red on 420b3717bf, where the
/// refused listing failed the resume.
#[serial_test::serial]
#[tokio::test]
async fn resuming_on_a_crashed_workspace_server_restarts_it_and_recreates_the_pane() {
    // #10101: only an opted-in record stays on its workspace server.
    let _opt_in = crate::secret_source::test_env::EnvVarGuard::set(WORKSPACE_TMUX_ENV, "1");
    let dir = crate::test_support::hermetic_temp_dir();
    let workdir = std::fs::canonicalize(dir.path()).expect("canonical");
    let log = dir.path().join("calls.log");
    let up = dir.path().join("server-up");
    let bin = dir.path().join("fake-tmux");
    let server = "tm-ws-10101-crashed";
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{log}'\n\
         if [ \"$1\" = -L ] && [ \"$3\" = start-server ]; then touch '{up}'; exit 0; fi\n\
         if [ \"$1\" = -L ] && [ \"$3\" = list-sessions ] && [ ! -f '{up}' ]; then \
         echo 'error connecting to /tmp/{server} (Connection refused)' >&2; exit 1; fi\n\
         case \"$*\" in *pane_current_path*) echo '{wd}';; esac\nexit 0\n",
        log = log.display(),
        up = up.display(),
        wd = workdir.display(),
    );
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    let driver = TmuxDriver::with_tmux_path_for_test(bin.to_string_lossy().into_owned());
    let driver =
        RealTmuxDriver::from_driver_for_test(driver).with_socket_dir_for_test(dir.path().into());
    let mgr = SessionManager::new(&scratch_data_dir(dir.path()), Arc::new(driver))
        .await
        .expect("manager");
    let id = crate::session_manager::ManagedSessionId::new();
    let record: crate::session_manager::SessionRecord = serde_json::from_value(serde_json::json!({
        "id": id.to_string(), "task": "t", "tmux_name": "tm-crashed",
        "cwd": workdir, "state": "stopped", "created_at": "2026-11-07T00:00:00Z",
        "tmux_socket": dir.path().join(server),
    }))
    .expect("record");
    mgr.store.write().await.upsert(record).await.expect("seed");

    let resumed = mgr.resume(&id).await.expect("resume after a server crash");

    assert_eq!(
        resumed.state,
        crate::session_manager::ManagedSessionState::Active
    );
    let calls = std::fs::read_to_string(&log).expect("log");
    assert!(
        calls
            .lines()
            .any(|l| l.starts_with(&format!("-L {server} ")) && l.contains("new-session")),
        "the pane was not recreated on its server: {calls}"
    );
}

/// Error arm (Fail-Open Check): two PMs of one project, each in its own
/// worktree, launch on one server named for the project root; a PM of another
/// project launches on another server. Red on 26474c385d, which named the
/// server after each session's worktree.
#[serial_test::serial]
#[test]
fn two_worktrees_of_one_project_share_one_server() {
    let (dir, _log, tmux) = real_driver();
    let one = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let other = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let first = one.add_worktree("pm-a-10101");
    let second = one.add_worktree("pm-b-10101");
    let elsewhere = other.add_worktree("pm-c-10101");

    let socket =
        |cwd: &std::path::Path| launch_target_with(&tmux, cwd, Some("1")).expect("server").1;

    let expected = dir
        .path()
        .join(crate::core::tmux_server::workspace_server_name(&one.repo));
    assert_eq!(socket(&first), expected, "named after the project root");
    assert_eq!(socket(&second), expected, "the second PM shares the server");
    assert_ne!(socket(&elsewhere), expected, "another project has its own");
}

/// #10101: a CLI launch from a worktree names the server the daemon's create
/// path picks for it, and the socket in the given socket directory.
#[serial_test::serial]
#[test]
fn a_cli_launch_names_the_daemons_workspace_server() {
    let (dir, _log, tmux) = real_driver();
    let fixture = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let worktree = fixture.add_worktree("pm-cli-10101");
    let (_, daemon) = launch_target_with(&tmux, &worktree, Some("1")).expect("daemon server");
    let (name, socket) =
        cli_launch_server_with(&worktree, Some("1"), dir.path()).expect("cli server");
    assert_eq!(socket, daemon, "one rule for both launch paths");
    assert_eq!(
        name,
        crate::core::tmux_server::workspace_server_name(&fixture.repo)
    );
}

/// #10101: a CLI launch reaches the workspace server only under
/// `TM_WORKSPACE_TMUX=1`.
#[test]
fn the_cli_needs_the_opt_in_for_the_workspace_server() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(cli_launch_server_with(dir.path(), Some("0"), dir.path()).is_none());
    assert!(cli_launch_server_with(dir.path(), Some("1"), dir.path()).is_some());
}

/// A driver with a socket directory that reaches no named server.
struct NoNamedServer(PathBuf);

impl ManagedTmuxDriver for NoNamedServer {
    fn create_session(&self, _n: &str, _w: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn kill_session(&self, _n: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn send_line(&self, _n: &str, _t: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn capture(&self, _n: &str, _l: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(Vec::new())
    }
    fn socket_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

/// #12077 AC3: an opted-in launch whose driver has no socket directory, or
/// cannot reach the named server, is refused naming the workspace server and
/// the reason; a launch that did not opt in keeps the default-server
/// fallback, and a reachable server is still chosen.
#[serial_test::serial]
#[test]
fn an_opted_in_launch_off_a_reachable_workspace_server_is_refused_12077() {
    let (dir, log, tmux) = real_driver();
    let server = server_name_for(dir.path());
    let cases: [(&dyn ManagedTmuxDriver, &str); 2] = [
        (&FakeNoopTmuxDriver, "no socket directory"),
        (
            &NoNamedServer(dir.path().into()),
            "cannot reach that server",
        ),
    ];
    for (driver, why) in cases {
        let err = sandboxed_launch_target(driver, dir.path(), Some("1"))
            .err()
            .expect("refused");
        let text = err.to_string();
        assert!(text.contains(&server) && text.contains(why), "{text}");
        // Not opted in to the sandbox: today's fallback to the default server.
        assert!(launch_target_with(driver, dir.path(), Some("1")).is_none());
    }
    let off = sandboxed_launch_target(&tmux, dir.path(), None)
        .err()
        .expect("no TM_WORKSPACE_TMUX");
    assert!(off.to_string().contains("TM_WORKSPACE_TMUX"), "{off}");
    let (_, socket) = sandboxed_launch_target(&tmux, dir.path(), Some("1"))
        .expect("reachable")
        .expect("workspace server");
    assert_eq!(socket, dir.path().join(&server));
    assert!(!log.exists(), "the check started or created something");
}
