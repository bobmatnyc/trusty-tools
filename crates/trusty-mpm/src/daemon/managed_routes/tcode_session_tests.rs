//! `tcode` and `tcode-micro` through the spawn, resume and reconnect routes
//! (#13775).
//!
//! Why: the post-launch check looks for a `claude` process, so it must give no
//! verdict on a `tcode-micro` run, and keep the one it gives plain `tcode`; and
//! a `tcode-micro` request could be answered with a live session on another
//! runtime, as success.
//! What: drives the real `spawn_managed`, `resume_managed` and `resume_sweep`
//! over a driver whose panes are live and never run `claude`, with a fake
//! `tcode` first on `PATH`. Every test is `#[serial]` and holds a
//! [`CredentialSandbox`], which restores the environment.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::SubscriberExt as _;
use trusty_common::credentials::test_sandbox::CredentialSandbox;
use trusty_common::install_paths::TOOLS_DIR_NAME;

use super::lifecycle::{SpawnParams, resume_managed, spawn_managed};
use crate::core::trusty_tools_config::WorkspaceRootEnv;
use crate::daemon::state::DaemonState;
use crate::runtime::RuntimeKind;
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionRecord,
};

const ORIGIN: &str = "https://github.com/acme/widget";
const OLD_TASK: &str = "the live session's own task";
const NEW_TASK: &str = "the requested task";
const TCODE_RUNTIMES: [RuntimeKind; 2] = [RuntimeKind::Tcode, RuntimeKind::TcodeMicro];

/// The route that reaches each of the three reconnect checks.
#[derive(Debug, Clone, Copy)]
enum Site {
    /// `lifecycle.rs`: a GitHub checkout, no worktree requested.
    OnMain,
    /// `lifecycle.rs`: a GitHub checkout, a worktree requested.
    Worktree,
    /// `local_only_spawn.rs`: a repository with no `origin`.
    LocalOnly,
}

/// Panes that exist until killed and in which `claude` never runs.
#[derive(Default)]
struct NoClaudeDriver {
    live: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
}

impl NoClaudeDriver {
    fn sent(&self) -> Vec<String> {
        self.sent.lock().expect("sent").clone()
    }
}

impl ManagedTmuxDriver for NoClaudeDriver {
    fn create_session(&self, name: &str, _workdir: &str) -> Result<(), ManagedError> {
        self.live.lock().expect("live").push(name.to_owned());
        Ok(())
    }

    fn kill_session(&self, name: &str) -> Result<(), ManagedError> {
        self.live.lock().expect("live").retain(|n| n != name);
        Ok(())
    }

    fn send_line(&self, _name: &str, text: &str) -> Result<(), ManagedError> {
        self.sent.lock().expect("sent").push(text.to_owned());
        Ok(())
    }

    fn capture(&self, _name: &str, _lines: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }

    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(self.live.lock().expect("live").clone())
    }

    fn get_pane_id(&self, name: &str) -> Option<String> {
        Some(crate::test_support::self_describing_pane(name))
    }

    fn pane_identity(
        &self,
        pane_id: &str,
    ) -> Result<crate::session_manager::pane_identity::PaneIdentity, ManagedError> {
        Ok(crate::test_support::self_describing_identity(pane_id))
    }

    fn runtime_ready(&self, _name: &str) -> bool {
        false
    }
}

/// One daemon and one checkout. `_creds` is last: it restores the environment.
struct Fixture {
    state: Arc<DaemonState>,
    driver: Arc<NoClaudeDriver>,
    checkout: PathBuf,
    _dirs: [tempfile::TempDir; 3],
    _root: WorkspaceRootEnv,
    _creds: CredentialSandbox,
}

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "git {args:?}");
}

impl Fixture {
    async fn new(site: Site) -> Self {
        let mut creds = CredentialSandbox::enter();
        creds.remove(crate::session_manager::launch_server::WORKSPACE_TMUX_ENV);
        // #7497: a worktree spawn must not depend on how full the host disk is.
        let config = creds.home().join(TOOLS_DIR_NAME).join("trusty-mpm");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::write(config.join("config.yaml"), "disk:\n  max_usage_pct: 100\n")
            .expect("config");

        let bin = crate::test_support::hermetic_temp_dir();
        trusty_common::exec_stub::write_executable(
            &bin.path().join("tcode"),
            "#!/bin/sh\necho 'modes: normal, micro'\n",
        )
        .expect("write the fake tcode");
        // The detached label step must not reach GitHub.
        trusty_common::exec_stub::write_executable(&bin.path().join("gh"), "#!/bin/sh\nexit 1\n")
            .expect("write the fake gh");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let entries = std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&path));
        creds.set("PATH", std::env::join_paths(entries).expect("join PATH"));

        // The checkout is the managed one, so no route clones anything.
        let root = crate::test_support::hermetic_temp_dir();
        let root_guard = WorkspaceRootEnv::pin(root.path());
        let checkout = crate::core::repo_paths::base_clone_path("acme", "widget");
        std::fs::create_dir_all(&checkout).expect("checkout dir");
        git(&checkout, &["init", "-q", "-b", "main"]);
        git(&checkout, &["commit", "-q", "--allow-empty", "-m", "init"]);
        if !matches!(site, Site::LocalOnly) {
            git(&checkout, &["remote", "add", "origin", ORIGIN]);
        }

        let data = crate::test_support::hermetic_temp_dir();
        let driver = Arc::new(NoClaudeDriver::default());
        let state = Arc::new(
            DaemonState::with_root_isolated_managed_and_driver(
                data.path().to_path_buf(),
                driver.clone(),
            )
            .await,
        );
        Self {
            state,
            driver,
            checkout,
            _dirs: [bin, root, data],
            _root: root_guard,
            _creds: creds,
        }
    }

    /// An `Active` session on `runtime` in the checkout, with a live pane.
    async fn live_session(&self, runtime: RuntimeKind) -> SessionRecord {
        let mgr = self.state.session_manager().await;
        let id = ManagedSessionId::new();
        mgr.create_with_id(
            id,
            OLD_TASK.into(),
            Some(self.checkout.clone()),
            None,
            Some(self.checkout.clone()),
            None,
            None,
            runtime,
            true,
            false,
        )
        .await
        .expect("create");
        mgr.set_source_id(&id, "acme/widget").await.expect("source");
        self.set_state(&id, ManagedSessionState::Active).await;
        mgr.get(&id).await.expect("record")
    }

    async fn set_state(&self, id: &ManagedSessionId, state: ManagedSessionState) {
        self.state
            .session_manager()
            .await
            .set_workspace(id, self.checkout.clone(), state)
            .await
            .expect("set state");
    }

    async fn spawn(
        &self,
        runtime: Option<&str>,
        force_new: bool,
        worktree: bool,
    ) -> Result<SessionRecord, String> {
        let params = SpawnParams {
            repo_url: self.checkout.to_string_lossy().into_owned(),
            git_ref: "main".into(),
            task: NEW_TASK.into(),
            name_hint: None,
            runtime: runtime.map(str::to_owned),
            ephemeral: Some(true),
            mcp_initiated: false,
            inject_task: None,
            deliverable_id: None,
            force_new,
            worktree,
            claude_sandbox: false,
        };
        spawn_managed(&self.state, ManagedSessionId::new(), params).await
    }

    async fn records(&self) -> Vec<SessionRecord> {
        self.state.session_manager().await.list().await
    }

    /// Assert the stored record `id` is `Active` and still carries `task`.
    async fn assert_running(&self, id: &ManagedSessionId, task: &str) {
        let mgr = self.state.session_manager().await;
        let record = mgr.get(id).await.expect("record");
        assert_eq!(record.state, ManagedSessionState::Active, "{}", record.task);
        assert_eq!(record.task, task, "the stored task was changed");
    }

    /// Assert the launch check marked `id` `Errored` and noted why on `task`.
    async fn assert_errored(&self, id: &ManagedSessionId, task: &str) {
        let mgr = self.state.session_manager().await;
        let record = mgr.get(id).await.expect("record");
        assert_eq!(record.state, ManagedSessionState::Errored);
        assert!(record.task.starts_with(task), "{}", record.task);
        assert!(
            record.task.contains("launch ran and failed"),
            "{}",
            record.task
        );
    }

    /// Assert the end state of a launch whose pane never runs `claude`: only a
    /// `tcode-micro` one stays `Active`.
    async fn assert_launch_result(&self, id: &ManagedSessionId, runtime: RuntimeKind, task: &str) {
        if runtime == RuntimeKind::TcodeMicro {
            self.assert_running(id, task).await;
        } else {
            self.assert_errored(id, task).await;
        }
    }
}

/// Capture every log line on this thread while the returned guard lives.
fn capture_logs() -> (
    trusty_common::log_buffer::LogBuffer,
    tracing::subscriber::DefaultGuard,
) {
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(1024);
    let layer = trusty_common::log_buffer::LogBufferLayer::new(buffer.clone());
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    (buffer, guard)
}

/// No log line may say a launch nobody observed was verified.
fn assert_no_verified_claim(buffer: &trusty_common::log_buffer::LogBuffer) {
    let lines = buffer.tail(1024);
    let claim = lines.iter().find(|l| l.contains("launch verified"));
    assert!(claim.is_none(), "unobserved launch confirmed: {claim:?}");
}

/// A `tcode-micro` launch on the main checkout is not failed for lack of
/// `claude`, and a plain `tcode` one is; `force_new` starts either beside a live
/// Claude Code session.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn only_a_micro_launch_on_main_stays_active_without_a_claude_process() {
    for runtime in TCODE_RUNTIMES {
        let fx = Fixture::new(Site::OnMain).await;
        let other = fx.live_session(RuntimeKind::ClaudeCode).await;
        let (logs, guard) = capture_logs();

        let record = fx
            .spawn(Some(runtime.as_str()), true, false)
            .await
            .expect("spawn");
        drop(guard);

        assert_ne!(record.id, other.id, "force_new must not reconnect");
        assert_eq!(record.runtime, runtime);
        assert_eq!(record.cwd, fx.checkout, "the launch-on-main route ran");
        fx.assert_launch_result(&record.id, runtime, NEW_TASK).await;
        let sent = fx.driver.sent();
        let launches = sent.iter().filter(|l| l.contains(" run-task ")).count();
        assert_eq!(launches, 1, "one launch line: {sent:?}");
        assert_no_verified_claim(&logs);
    }
}

/// The same for a session in its own worktree.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn only_a_micro_worktree_launch_stays_active_without_a_claude_process() {
    for runtime in TCODE_RUNTIMES {
        let fx = Fixture::new(Site::LocalOnly).await;
        let record = fx
            .spawn(Some(runtime.as_str()), true, true)
            .await
            .expect("spawn");
        assert!(
            record.cwd.starts_with(fx.checkout.join(".worktrees")),
            "the worktree route ran: {}",
            record.cwd.display()
        );
        fx.assert_launch_result(&record.id, runtime, NEW_TASK).await;
    }
}

/// An operator resume of a `tcode-micro` session is not a failed launch; one of
/// a plain `tcode` session is, and the caller gets the error.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn only_a_micro_resume_succeeds_without_a_claude_process() {
    for runtime in TCODE_RUNTIMES {
        let fx = Fixture::new(Site::LocalOnly).await;
        let id = fx.live_session(runtime).await.id;
        fx.set_state(&id, ManagedSessionState::Stopped).await;

        let got = resume_managed(&fx.state, &id).await;

        let micro = runtime == RuntimeKind::TcodeMicro;
        assert_eq!(got.is_ok(), micro, "{runtime:?}: {got:?}");
        fx.assert_launch_result(&id, runtime, OLD_TASK).await;
    }
}

/// A stopped plain `tcode` session is auto-resumed once: its launch line is
/// sent, the launch check marks it `Errored`, and after a reaper pass the next
/// sweep does not run the task again. A stopped `tcode-micro` session gets no
/// launch line at all.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn an_auto_resumed_tcode_is_errored_and_not_run_again() {
    use crate::daemon::orphan_gc::{AlwaysIdleProbe, PaneInfo};
    for (runtime, launches) in [(RuntimeKind::Tcode, 1), (RuntimeKind::TcodeMicro, 0)] {
        let fx = Fixture::new(Site::LocalOnly).await;
        let session = fx.live_session(runtime).await;
        let id = session.id;
        fx.set_state(&id, ManagedSessionState::Stopped).await;
        super::auto_relaunch::install_auto_relauncher(&fx.state).await;
        let mgr = fx.state.session_manager().await;
        let cfg = crate::supervisor::SupervisorConfig {
            auto_resume: true,
            ..Default::default()
        };
        // The run ended: the pane is back at its shell.
        let idle_pane = PaneInfo {
            session_name: session.tmux_name.clone(),
            pane_current_command: "zsh".into(),
            pane_pid: None,
            pane_id: None,
            pane_current_path: None,
        };
        let (logs, guard) = capture_logs();

        let first = crate::supervisor::resume_sweep(&mgr, &cfg).await;
        crate::daemon::runtime_reap::stop_runtime_exited(&mgr, &[idle_pane], &AlwaysIdleProbe)
            .await;
        let second = crate::supervisor::resume_sweep(&mgr, &cfg).await;
        drop(guard);

        let sent = fx.driver.sent();
        let runs = sent.iter().filter(|l| l.contains(" run-task ")).count();
        assert_eq!(runs, launches, "{runtime:?}: {sent:?}");
        assert!(first.resumed.is_empty(), "{:?}", first.resumed);
        assert_eq!(first.resume_failures, launches, "{runtime:?}");
        assert!(second.resumed.is_empty(), "{:?}", second.resumed);
        assert_eq!(second.resume_failures, 0, "{runtime:?}");
        if runtime == RuntimeKind::Tcode {
            fx.assert_errored(&id, OLD_TASK).await;
        } else {
            let record = mgr.get(&id).await.expect("record");
            assert_eq!(record.state, ManagedSessionState::Stopped);
            assert_eq!(record.task, OLD_TASK);
        }
        assert_no_verified_claim(&logs);
    }
}

/// A micro request at `site` is refused while a session on another runtime is
/// live there, naming that session, and nothing is started or written.
async fn micro_is_refused_at(site: Site) {
    for other in [RuntimeKind::ClaudeCode, RuntimeKind::Tcode] {
        let fx = Fixture::new(site).await;
        let live = fx.live_session(other).await;

        let err = fx
            .spawn(Some("tcode-micro"), false, matches!(site, Site::Worktree))
            .await
            .expect_err("a micro request must not be answered by another runtime");

        assert!(err.contains(&live.tmux_name), "{site:?}: {err}");
        assert!(
            err.contains(&format!("'{}'", other.as_str())),
            "{site:?}: the live session's runtime is not named: {err}"
        );
        assert_eq!(fx.records().await.len(), 1, "a session was created");
        assert!(fx.driver.sent().is_empty(), "{:?}", fx.driver.sent());
        assert!(!fx.checkout.join("TASK.md").exists());
        assert!(!fx.checkout.join(".worktrees").exists());
        fx.assert_running(&live.id, OLD_TASK).await;
    }
}

/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_request_on_main_never_gets_another_runtimes_session() {
    micro_is_refused_at(Site::OnMain).await;
}

/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_worktree_request_never_gets_another_runtimes_session() {
    micro_is_refused_at(Site::Worktree).await;
}

/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_local_only_request_never_gets_another_runtimes_session() {
    micro_is_refused_at(Site::LocalOnly).await;
}

/// A micro request reconnects to a live micro session at every site, also when
/// a Claude Code session is live beside it.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_request_reconnects_to_the_live_micro_session() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        let fx = Fixture::new(site).await;
        fx.live_session(RuntimeKind::ClaudeCode).await;
        let micro = fx.live_session(RuntimeKind::TcodeMicro).await;

        let got = fx
            .spawn(Some("tcode-micro"), false, matches!(site, Site::Worktree))
            .await
            .expect("a live micro session answers a micro request");

        assert_eq!(got.id, micro.id, "{site:?}");
        assert_eq!(fx.records().await.len(), 2, "{site:?}: a session was made");
    }
}

/// Control: a request for any other runtime still reconnects to whatever
/// session is live, whichever runtime that has (#1707).
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn other_runtimes_still_reconnect_to_any_live_session() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for (requested, live) in [
            (None, RuntimeKind::TcodeMicro),
            (Some("claude-code"), RuntimeKind::Tcode),
            (Some("tcode"), RuntimeKind::ClaudeCode),
        ] {
            let fx = Fixture::new(site).await;
            let live = fx.live_session(live).await;
            let got = fx
                .spawn(requested, false, matches!(site, Site::Worktree))
                .await
                .expect("reconnect");
            assert_eq!(got.id, live.id, "{site:?} {requested:?}");
        }
    }
}
