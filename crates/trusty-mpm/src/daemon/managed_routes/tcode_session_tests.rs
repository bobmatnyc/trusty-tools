//! `tcode` and `tcode-micro` through the spawn, resume and reconnect routes
//! (#13775).
//!
//! Why: the post-launch check looks for a `claude` process, so it must give no
//! verdict on a `tcode-micro` run, and keep the one it gives plain `tcode`; and
//! a `tcode-micro` request is one-shot, so no live session may answer it, and
//! a live micro session answers no other request (#13832).
//! What: drives the real `spawn_managed`, `resume_managed` and `resume_sweep`,
//! and the MCP and HTTP spawn entry points, over a driver whose panes are live
//! and never run `claude`, with a fake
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
        // MCP spawning is on, for the MCP-path test; the project still must be
        // registered before that path spawns.
        let config = creds.home().join(TOOLS_DIR_NAME).join("trusty-mpm");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::write(
            config.join("config.yaml"),
            "daemon:\n  allow_mcp_spawn: true\ndisk:\n  max_usage_pct: 100\n",
        )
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
        self.spawn_with(runtime, force_new, worktree, Some(true))
            .await
    }

    /// [`Self::spawn`] with the request's `ephemeral` field.
    async fn spawn_with(
        &self,
        runtime: Option<&str>,
        force_new: bool,
        worktree: bool,
        ephemeral: Option<bool>,
    ) -> Result<SessionRecord, String> {
        let params = SpawnParams {
            repo_url: self.checkout.to_string_lossy().into_owned(),
            git_ref: "main".into(),
            task: NEW_TASK.into(),
            name_hint: None,
            runtime: runtime.map(str::to_owned),
            ephemeral,
            mcp_initiated: false,
            inject_task: None,
            deliverable_id: None,
            force_new,
            worktree,
            claude_sandbox: false,
        };
        spawn_managed(&self.state, ManagedSessionId::new(), params).await
    }

    /// Register the checkout as a project, which an MCP spawn requires.
    async fn register_project(&self) -> String {
        let repo_url = self.checkout.to_string_lossy().into_owned();
        self.state
            .project_registry()
            .await
            .register(crate::project::Project {
                name: "widget".into(),
                repo_url: repo_url.clone(),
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
                project_key: None,
                decommissioned_at: None,
                archived_at: None,
                registered_via: None,
            })
            .await
            .expect("register the project");
        repo_url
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

/// Assert `got` is a new `tcode-micro` session beside `live`, with one launch
/// line sent, and that `live` still runs its own task.
async fn assert_new_micro_beside(fx: &Fixture, got: &SessionRecord, live: &SessionRecord) {
    assert_ne!(got.id, live.id, "the micro request reconnected");
    assert_eq!(got.runtime, RuntimeKind::TcodeMicro);
    assert_eq!(got.task, NEW_TASK);
    assert_eq!(fx.records().await.len(), 2, "one new session");
    fx.assert_running(&got.id, NEW_TASK).await;
    fx.assert_running(&live.id, OLD_TASK).await;
    let sent = fx.driver.sent();
    let launches: Vec<_> = sent.iter().filter(|l| l.contains(" run-task ")).collect();
    assert_eq!(launches.len(), 1, "one launch line: {sent:?}");
    assert!(launches[0].contains("--mode micro"), "{sent:?}");
    assert!(launches[0].contains(NEW_TASK), "{sent:?}");
}

/// #13775: a micro request without `force_new` is one-shot at every reconnect
/// site. Beside a live session of any runtime, micro included, it starts a new
/// micro session and leaves the live one untouched.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_request_starts_a_new_session_beside_any_live_session() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for other in [
            RuntimeKind::ClaudeCode,
            RuntimeKind::Tcode,
            RuntimeKind::TcodeMicro,
        ] {
            let fx = Fixture::new(site).await;
            let live = fx.live_session(other).await;

            let got = fx
                .spawn(Some("tcode-micro"), false, matches!(site, Site::Worktree))
                .await
                .unwrap_or_else(|e| panic!("{site:?} beside {other:?}: {e}"));

            assert_new_micro_beside(&fx, &got, &live).await;
        }
    }
}

/// #13832: a micro run that finished leaves its record `Active`, with the cause
/// `Completed`, until the reaper's next pass. A request that arrives then, with
/// no runtime or for `tcode-micro`, gets its own new session, and the finished
/// run is left as it was.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_request_beside_a_finished_micro_run_starts_a_new_session() {
    let completed = Some(crate::session_manager::StopCause::Completed);
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for (requested, runtime) in [
            (None, RuntimeKind::ClaudeCode),
            (Some("tcode-micro"), RuntimeKind::TcodeMicro),
        ] {
            let case = format!("{site:?} {requested:?}");
            let fx = Fixture::new(site).await;
            let mut finished = fx.live_session(RuntimeKind::TcodeMicro).await;
            finished.stop_cause = completed;
            let mgr = fx.state.session_manager().await;
            let seeded = mgr.store.write().await.upsert(finished.clone()).await;
            seeded.expect("seed the finish");

            let got = fx
                .spawn(requested, false, matches!(site, Site::Worktree))
                .await
                .unwrap_or_else(|e| panic!("{case}: {e}"));

            assert_ne!(got.id, finished.id, "{case}: the task was dropped");
            assert_eq!(got.runtime, runtime, "{case}");
            assert!(got.task.starts_with(NEW_TASK), "{case}: {}", got.task);
            assert_eq!(fx.records().await.len(), 2, "{case}: one new session");
            fx.assert_running(&finished.id, OLD_TASK).await;
            let after = mgr.get(&finished.id).await.expect("record");
            assert_eq!(after.stop_cause, completed, "{case}");
        }
    }
}

/// #13775: MCP `session_new` always sends `force_new: false`. A micro request
/// through it, from a project with a live Claude Code PM session, starts a new
/// micro session.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn an_mcp_micro_request_beside_a_live_pm_session_starts_a_new_one() {
    let fx = Fixture::new(Site::OnMain).await;
    let pm = fx.live_session(RuntimeKind::ClaudeCode).await;
    let repo_url = fx.register_project().await;

    let json = crate::daemon::mcp_session::session_new(
        &fx.state,
        &repo_url,
        "main",
        NEW_TASK,
        None,
        Some("tcode-micro"),
        Some(true),
        None,
    )
    .await
    .expect("MCP session_new");

    let id = json["id"].as_str().expect("id").to_owned();
    let got = fx
        .records()
        .await
        .into_iter()
        .find(|r| r.id.to_string() == id)
        .expect("the returned session is stored");
    assert_new_micro_beside(&fx, &got, &pm).await;
}

/// #13775: an HTTP spawn body that omits `force_new` gets `false`. A micro
/// request with it, beside a live Claude Code PM session, starts a new micro
/// session.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn an_http_micro_request_beside_a_live_pm_session_starts_a_new_one() {
    let fx = Fixture::new(Site::OnMain).await;
    let pm = fx.live_session(RuntimeKind::ClaudeCode).await;
    let req: super::SpawnRequest = serde_json::from_value(serde_json::json!({
        "repo_url": fx.checkout.to_string_lossy(),
        "ref": "main",
        "task": NEW_TASK,
        "runtime": "tcode-micro",
        "ephemeral": true,
    }))
    .expect("spawn body");
    assert!(!req.force_new, "the body must leave force_new false");

    let outcome = super::cores::spawn_core(&fx.state, req).await;

    assert_eq!(outcome.status, 201, "{:?}", outcome.body);
    let crate::daemon::rpc::managed::outcome::RouteBody::Json(body) = outcome.body else {
        panic!("a spawn success is JSON: {:?}", outcome.body);
    };
    assert_eq!(body["runtime"], "tcode-micro");
    let id = body["id"].as_str().expect("id").to_owned();
    let got = fx
        .records()
        .await
        .into_iter()
        .find(|r| r.id.to_string() == id)
        .expect("the returned session is stored");
    assert_new_micro_beside(&fx, &got, &pm).await;
}

/// A pane whose shell has no child: the runtime in it has exited.
struct NoChild;

impl crate::daemon::orphan_gc::ChildLivenessProbe for NoChild {
    fn has_live_child(&self, _pane_pid: Option<u32>) -> bool {
        false
    }
}

/// #13775: always-new micro sessions do not pile up as live ones. A finished
/// micro run leaves its pane at a shell; the runtime reaper marks the record
/// `Stopped`, as for any runtime, and a later micro request starts a new one.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_finished_micro_session_is_reaped() {
    let fx = Fixture::new(Site::OnMain).await;
    let run = fx
        .spawn(Some("tcode-micro"), false, false)
        .await
        .expect("spawn");
    let pane = crate::daemon::orphan_gc::PaneInfo {
        session_name: run.tmux_name.clone(),
        pane_current_command: "zsh".into(),
        pane_pid: Some(4242),
        pane_id: None,
        pane_current_path: None,
    };

    let mgr = fx.state.session_manager().await;
    let reaped = crate::daemon::runtime_reap::stop_runtime_exited(&mgr, &[pane], &NoChild).await;

    assert_eq!(reaped, 1);
    let after = mgr.get(&run.id).await.expect("record");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert!(
        !after.is_auto_resumable(),
        "a stopped micro run stays stopped"
    );
}

/// #13775: a micro record is ephemeral whatever the request sent, so the 24 h
/// ephemeral reap tears it down; a plain `tcode` one keeps the request's value.
/// Covers the HTTP, MCP and in-process spawn routes, at all three sites, and
/// the manager's own `create_with_id`, which the CLI launch calls.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_micro_record_is_ephemeral_by_default() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for runtime in TCODE_RUNTIMES {
            for ephemeral in [None, Some(false)] {
                let fx = Fixture::new(site).await;
                let got = fx
                    .spawn_with(
                        Some(runtime.as_str()),
                        true,
                        matches!(site, Site::Worktree),
                        ephemeral,
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{site:?} {runtime:?} {ephemeral:?}: {e}"));
                let stored = fx.state.session_manager().await.get(&got.id).await;
                let micro = runtime == RuntimeKind::TcodeMicro;
                assert_eq!(
                    stored.expect("stored").ephemeral,
                    micro,
                    "{site:?} {runtime:?} {ephemeral:?}"
                );
            }
        }
    }

    // HTTP: a spawn body with no `ephemeral` field.
    let fx = Fixture::new(Site::OnMain).await;
    let req: super::SpawnRequest = serde_json::from_value(serde_json::json!({
        "repo_url": fx.checkout.to_string_lossy(),
        "ref": "main",
        "task": NEW_TASK,
        "runtime": "tcode-micro",
    }))
    .expect("spawn body");
    let outcome = super::cores::spawn_core(&fx.state, req).await;
    assert_eq!(outcome.status, 201, "{:?}", outcome.body);

    // MCP `session_new` with `ephemeral` omitted.
    let repo_url = fx.register_project().await;
    crate::daemon::mcp_session::session_new(
        &fx.state,
        &repo_url,
        "main",
        NEW_TASK,
        None,
        Some("tcode-micro"),
        None,
        None,
    )
    .await
    .expect("MCP session_new");

    // The manager's own create, as the CLI launch calls it.
    let mgr = fx.state.session_manager().await;
    let id = ManagedSessionId::new();
    mgr.create_with_id(
        id,
        NEW_TASK.into(),
        Some(fx.checkout.clone()),
        None,
        None,
        None,
        None,
        RuntimeKind::TcodeMicro,
        false,
        false,
    )
    .await
    .expect("create");

    let records = fx.records().await;
    assert_eq!(records.len(), 3, "three micro sessions");
    for record in records {
        assert!(record.ephemeral, "{} is not ephemeral", record.id);
    }
}

/// A request with no runtime, at every site, is not answered by a live micro
/// session (#13832). Alone, the micro session is skipped and a new Claude Code
/// session starts; beside a live Claude Code session, that one answers. The
/// micro session keeps its task either way.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_request_with_no_runtime_is_not_answered_by_a_live_micro_session() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for beside in [None, Some(RuntimeKind::ClaudeCode)] {
            let fx = Fixture::new(site).await;
            let micro = fx.live_session(RuntimeKind::TcodeMicro).await;
            let other = match beside {
                Some(runtime) => Some(fx.live_session(runtime).await),
                None => None,
            };

            let got = fx
                .spawn(None, false, matches!(site, Site::Worktree))
                .await
                .unwrap_or_else(|e| panic!("{site:?} {beside:?}: {e}"));

            assert_ne!(
                got.id, micro.id,
                "{site:?} {beside:?}: got the micro session"
            );
            assert_eq!(got.runtime, RuntimeKind::ClaudeCode, "{site:?} {beside:?}");
            if let Some(other) = &other {
                assert_eq!(got.id, other.id, "{site:?}: the live session answers");
            }
            // Beside a live session nothing new starts; alone, exactly one does.
            assert_eq!(fx.records().await.len(), 2, "{site:?} {beside:?}");
            fx.assert_running(&micro.id, OLD_TASK).await;
        }
    }
}

/// Control: a request for any runtime but `tcode-micro` still reconnects to
/// whatever non-micro session is live, whichever runtime that has (#1707).
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn other_runtimes_still_reconnect_to_any_live_session() {
    for site in [Site::OnMain, Site::Worktree, Site::LocalOnly] {
        for (requested, live) in [
            // #13832: was `TcodeMicro`; a micro session answers no other request.
            (None, RuntimeKind::Tcode),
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
