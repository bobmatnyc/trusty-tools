//! What a session gets back after its tmux server is lost (#14511).
//!
//! Why: on 2026-12-27 the tmux server died, each `claude` ran its `SessionEnd`
//! hook, and the daemon erased 38 stored conversation ids seconds before
//! auto-resume relaunched those sessions. They came back blank, and nothing a
//! person reads said so.
//! What: each test delivers the `SessionEnd` a stub `claude` cannot send, runs
//! the daemon's own auto-resume tick (or the operator route), and asserts on
//! the launch spec the pane received and on the wire summary `tm session ls`
//! reads. [`LostServer`] is an in-memory tmux: losing the server empties its
//! session list. A test that needs a real pane or a real server death uses
//! [`PrivateServer`], which can only name a socket inside this test process's
//! own tmux directory.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::core::hook::HookEvent;
use crate::core::paths::FrameworkPaths;
use crate::daemon::api::HookPost;
use crate::daemon::auto_resume_loop::AutoResumeLoop;
use crate::daemon::rpc::sessions_legacy_ops::ingest_hook;
use crate::daemon::state::DaemonState;
use crate::runtime::launch_spec::LaunchSpec;
use crate::session_manager::relaunch::RuntimeRelauncher;
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, RealTmuxDriver,
    SessionRecord,
};
use crate::supervisor::SupervisorConfig;

const FIRST: &str = "550e8400-e29b-41d4-a716-446655414511";
const SECOND: &str = "550e8400-e29b-41d4-a716-446655414512";
const FRESH: &str = "550e8400-e29b-41d4-a716-446655414513";

/// An in-memory tmux server that can be lost, and that keeps the launch spec
/// of every launch line typed into a pane. With `real` set, its sessions and
/// panes live on this test process's own default tmux server instead; a launch
/// line is still only recorded, never typed.
#[derive(Default)]
struct LostServer {
    sessions: Mutex<Vec<String>>,
    launches: Mutex<Vec<LaunchSpec>>,
    real: Option<RealTmuxDriver>,
}

impl LostServer {
    /// Sessions on this test process's own default tmux server.
    fn on_real_tmux() -> Self {
        let real =
            RealTmuxDriver::discover().expect("this test needs tmux and does not skip without it");
        Self {
            real: Some(real),
            ..Self::default()
        }
    }

    /// The server dies: every session goes with it.
    fn lose(&self) {
        self.sessions.lock().expect("sessions").clear();
    }

    /// The arguments of the one launch sent for `id`.
    fn launch_args(&self, id: &ManagedSessionId) -> Vec<String> {
        let launches = self.launches.lock().expect("launches");
        let mine: Vec<_> = launches
            .iter()
            .filter(|spec| spec.session_id == id.to_string())
            .collect();
        assert_eq!(mine.len(), 1, "one launch for {id}");
        mine[0].args.clone()
    }
}

impl ManagedTmuxDriver for LostServer {
    fn create_session(&self, name: &str, workdir: &str) -> Result<(), ManagedError> {
        if let Some(real) = &self.real {
            return real.create_session(name, workdir);
        }
        self.sessions
            .lock()
            .expect("sessions")
            .push(name.to_owned());
        Ok(())
    }

    fn kill_session(&self, name: &str) -> Result<(), ManagedError> {
        if let Some(real) = &self.real {
            return real.kill_session(name);
        }
        self.sessions
            .lock()
            .expect("sessions")
            .retain(|n| n != name);
        Ok(())
    }

    fn send_line(&self, _name: &str, text: &str) -> Result<(), ManagedError> {
        if let Some((_, rest)) = text.split_once("--launch-spec '") {
            let path = rest.split('\'').next().expect("a quoted spec path");
            let spec = LaunchSpec::consume(Path::new(path)).expect("the launch spec");
            self.launches.lock().expect("launches").push(spec);
        }
        Ok(())
    }

    fn capture(&self, _name: &str, _lines: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }

    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        if let Some(real) = &self.real {
            return real.list_sessions();
        }
        Ok(self.sessions.lock().expect("sessions").clone())
    }

    /// A record on a named server is reached through the real driver, which
    /// is how a resume learns that the server is dead.
    fn on_server(&self, server: &str) -> Option<Arc<dyn ManagedTmuxDriver>> {
        RealTmuxDriver::discover().ok()?.on_server(server)
    }

    fn get_pane_cwd(&self, name: &str) -> Option<PathBuf> {
        self.real.as_ref().and_then(|real| real.get_pane_cwd(name))
    }

    fn get_pane_id(&self, name: &str) -> Option<String> {
        if let Some(real) = &self.real {
            return real.get_pane_id(name);
        }
        Some(crate::test_support::self_describing_pane(name))
    }

    fn pane_identity(
        &self,
        pane_id: &str,
    ) -> Result<crate::session_manager::pane_identity::PaneIdentity, ManagedError> {
        if let Some(real) = &self.real {
            return real.pane_identity(pane_id);
        }
        Ok(crate::test_support::self_describing_identity(pane_id))
    }
}

/// A real tmux server that a test may kill.
///
/// Why: `kill-server` on the wrong socket ends every session on the host. So
/// each command names its socket with `-S`, and [`Self::run`] first proves
/// that the socket is inside the tmux directory this test process created for
/// itself (`core::tmux_test_isolation`, `/tmp/tm-tmux-u<uid>/<pid>`).
/// What: one server with one session. A host with no tmux fails the test; it
/// never skips. The process's exit destructor kills a server left behind.
struct PrivateServer {
    bin: String,
    socket: PathBuf,
}

impl PrivateServer {
    /// A socket named for `tag` in this process's private tmux directory.
    ///
    /// Why: the directory is shared with every other test in this process, and
    /// production scans it for `tm-ws-*` servers. One that is dying fails a
    /// scan closed, and so failed another test's reclaim gate (#14511).
    /// What: the name lacks that prefix, so no scan finds the server. A record
    /// that stores the socket still reaches it: a route needs the directory,
    /// not the prefix.
    fn socket_for(tag: &str) -> PathBuf {
        let dir = crate::core::tmux_server::ambient_socket_dir();
        let name = format!("tm-test-14511-{tag}");
        assert!(!name.starts_with(crate::core::tmux_server::WORKSPACE_SERVER_PREFIX));
        let socket = dir.join(name);
        Self::assert_private(&socket);
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .expect("private socket directory");
        socket
    }

    /// Panics unless `socket` is inside this process's own tmux directory.
    fn assert_private(socket: &Path) {
        let own = crate::core::tmux_test_isolation::relocated_dir()
            .expect("this test process must run on relocated tmux servers")
            .canonicalize()
            .expect("the relocated tmux directory");
        assert!(
            own.ends_with(std::process::id().to_string()) && socket.starts_with(&own),
            "refusing tmux on {}: not inside this test's own directory {}",
            socket.display(),
            own.display()
        );
    }

    /// Start a server holding session `name`, whose pane runs `pane`.
    fn start(tag: &str, name: &str, workdir: &Path, pane: &[&str]) -> Self {
        let socket = Self::socket_for(tag);
        let bin = crate::core::tmux::resolve_tmux_binary()
            .expect("this test needs tmux and does not skip without it");
        let server = Self {
            bin: bin.to_string_lossy().into_owned(),
            socket,
        };
        let workdir = workdir.to_string_lossy();
        let mut args = vec!["new-session", "-d", "-s", name, "-c", &*workdir];
        args.extend(pane);
        server.tmux(&args);
        server
    }

    /// Run one tmux command on this server's socket.
    fn run(&self, args: &[&str]) -> std::process::Output {
        Self::assert_private(&self.socket);
        let socket = self.socket.to_string_lossy();
        let argv: Vec<String> = ["-S", &*socket, "-f", "/dev/null"]
            .iter()
            .chain(args)
            .map(|a| (*a).to_owned())
            .collect();
        crate::core::spawn_disclaim::disclaimed_output(&self.bin, &argv)
            .expect("run the private tmux")
    }

    /// [`Self::run`] for a command that must succeed; its trimmed stdout.
    fn tmux(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "tmux {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Wait until the pane's shell sits at its prompt.
    fn wait_until_idle(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let command = self.tmux(&["list-panes", "-a", "-F", "#{pane_current_command}"]);
            if crate::daemon::orphan_gc::is_idle_shell(&command) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "still runs {command:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Kill the server, and wait until nothing answers on its socket.
    fn kill(&self) {
        self.run(&["kill-server"]);
        let probe = std::time::Duration::from_millis(500);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while crate::core::tmux_server::socket_answers(&self.socket, probe) != Some(false) {
            assert!(
                std::time::Instant::now() < deadline,
                "the killed server still answers"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// The daemon's relauncher, after one hook event that arrives while the
/// relaunch is under way.
struct HookDuringRelaunch {
    inner: super::auto_relaunch::DaemonRelauncher,
    state: std::sync::Weak<DaemonState>,
    ws: PathBuf,
    event: HookEvent,
    claude: &'static str,
}

#[async_trait::async_trait]
impl RuntimeRelauncher for HookDuringRelaunch {
    /// Runs between the `Active` write of `resume_inner` and the launch.
    async fn relaunch(&self, record: &SessionRecord) -> Result<(), String> {
        let state = self.state.upgrade().expect("the daemon state");
        deliver(&state, &self.ws, self.event, self.claude).await;
        self.inner.relaunch(record).await
    }
}

/// Deliver one hook event from directory `ws`, as a session's `claude` does.
async fn deliver(state: &Arc<DaemonState>, ws: &Path, event: HookEvent, claude: &str) {
    let post = HookPost {
        session_id: claude.to_owned(),
        event,
        payload: serde_json::json!({ "cwd": ws.display().to_string() }),
    };
    ingest_hook(state, post).await.expect("hook accepted");
}

/// Points `$HOME` at a temp dir until dropped. Callers are `#[serial]`.
struct TempHome {
    prev: Option<std::ffi::OsString>,
    dir: tempfile::TempDir,
}

impl TempHome {
    fn set() -> Self {
        let dir = tempfile::tempdir().expect("temp home");
        let prev = std::env::var_os("HOME");
        // SAFETY: callers are `#[serial]`; `Drop` restores the value.
        unsafe { std::env::set_var("HOME", dir.path()) };
        Self { prev, dir }
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match self.prev.take() {
                Some(home) => std::env::set_var("HOME", home),
                None => std::env::remove_var("HOME"),
            }
        }
    }
}

/// An isolated daemon with the real relauncher over a [`LostServer`].
struct Rig {
    dir: tempfile::TempDir,
    ws: PathBuf,
    state: Arc<DaemonState>,
    tmux: Arc<LostServer>,
}

impl Rig {
    async fn new() -> Self {
        let rig = Self::over(LostServer::default()).await;
        super::auto_relaunch::install_auto_relauncher(&rig.state).await;
        rig
    }

    /// A rig whose default tmux server is this process's own real one.
    async fn on_real_tmux() -> Self {
        let rig = Self::over(LostServer::on_real_tmux()).await;
        super::auto_relaunch::install_auto_relauncher(&rig.state).await;
        rig
    }

    /// A rig over `tmux` where `event` for `claude` arrives during a relaunch.
    async fn with_a_hook_during_relaunch(
        tmux: LostServer,
        event: HookEvent,
        claude: &'static str,
    ) -> Self {
        let rig = Self::over(tmux).await;
        let relauncher = HookDuringRelaunch {
            inner: super::auto_relaunch::DaemonRelauncher::new(&rig.state),
            state: Arc::downgrade(&rig.state),
            ws: rig.ws.clone(),
            event,
            claude,
        };
        let mgr = rig.state.session_manager().await;
        assert!(mgr.install_relauncher(Arc::new(relauncher)));
        rig
    }

    /// The daemon over `tmux`, with no relauncher installed.
    async fn over(tmux: LostServer) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("workspace");
        let ws = ws.canonicalize().expect("canonical workspace");
        let tmux = Arc::new(tmux);
        let driver: Arc<dyn ManagedTmuxDriver> = tmux.clone();
        let state = Arc::new(
            DaemonState::with_root_isolated_managed_and_driver(
                dir.path().join("framework"),
                driver,
            )
            .await,
        );
        Self {
            dir,
            ws,
            state,
            tmux,
        }
    }

    /// A new `Active` session in the shared workspace, with no conversation id.
    async fn session(&self) -> ManagedSessionId {
        let mgr = self.state.session_manager().await;
        let ws = Some(self.ws.clone());
        let record = mgr
            .create("resume-14511".into(), ws, None, None, None, None)
            .await
            .expect("create");
        self.activate(&record.id).await;
        record.id
    }

    async fn activate(&self, id: &ManagedSessionId) {
        let mgr = self.state.session_manager().await;
        mgr.set_workspace(id, self.ws.clone(), ManagedSessionState::Active)
            .await
            .expect("set Active");
    }

    /// Store `claude` on `id` and write the transcript a resume needs.
    async fn converse(&self, id: &ManagedSessionId, claude: &str) {
        let mgr = self.state.session_manager().await;
        mgr.set_claude_session_id(id, claude)
            .await
            .expect("claude session id");
        self.transcript(claude);
    }

    /// Write the transcript of `claude` where the launch looks for it.
    fn transcript(&self, claude: &str) {
        let dir = FrameworkPaths::from_root(self.state.framework_root())
            .managed_claude_config_dir()
            .join("projects")
            .join(crate::runtime::encode_project_dir(&self.ws));
        std::fs::create_dir_all(&dir).expect("projects dir");
        std::fs::write(dir.join(format!("{claude}.jsonl")), "{}").expect("transcript");
    }

    /// Deliver one hook event, as the session's `claude` does.
    async fn hook(&self, event: HookEvent, claude: &str) {
        deliver(&self.state, &self.ws, event, claude).await;
    }

    /// Move `id` to the server at `socket`, as a workspace-server launch does.
    async fn put_on(&self, id: &ManagedSessionId, socket: &Path) {
        let mgr = self.state.session_manager().await;
        let mut record = self.record(id).await;
        record.tmux_socket = Some(socket.to_path_buf());
        record.pane_id = None;
        record.tmux_server = None;
        record.tmux_session_id = None;
        let mut store = mgr.store.write().await;
        store.upsert(record).await.expect("store the socket");
    }

    /// Give `id` a real server of its own, whose pane runs `pane`.
    async fn real_pane(&self, id: &ManagedSessionId, tag: &str, pane: &[&str]) -> PrivateServer {
        let name = self.record(id).await.tmux_name;
        self.tmux
            .kill_session(&name)
            .expect("leave the default server");
        let server = PrivateServer::start(tag, &name, &self.ws, pane);
        self.put_on(id, &server.socket).await;
        server
    }

    /// `server` dies, the reaper stops `id`, and auto-resume relaunches it.
    /// Returns the arguments of the launch.
    async fn lose_and_relaunch(
        &self,
        id: &ManagedSessionId,
        server: &PrivateServer,
    ) -> Vec<String> {
        assert_eq!(
            self.record(id).await.state,
            ManagedSessionState::Active,
            "premise: the pane was live, so the stop was deferred"
        );
        server.kill();
        self.reap(id).await;
        self.auto_resume(1).await;
        self.tmux.launch_args(id)
    }

    async fn stored(&self, id: &ManagedSessionId) -> Option<String> {
        self.record(id).await.claude_session_id
    }

    /// Mark a session whose runtime died with no `SessionEnd`, as the reaper does.
    async fn reap(&self, id: &ManagedSessionId) {
        let mgr = self.state.session_manager().await;
        mgr.mark_runtime_exited_stopped(id).await.expect("reap");
    }

    async fn record(&self, id: &ManagedSessionId) -> SessionRecord {
        let mgr = self.state.session_manager().await;
        mgr.get(id).await.expect("record")
    }

    /// One tick of the daemon's auto-resume loop, which must resume `n`.
    async fn auto_resume(&self, n: usize) {
        let cfg = SupervisorConfig {
            auto_resume: true,
            classify_idle: false,
            ..SupervisorConfig::default()
        };
        let mgr = self.state.session_manager().await;
        let mut driver = AutoResumeLoop::new(mgr, cfg, self.dir.path().join("absent"));
        let tick = driver.tick().await;
        assert_eq!(tick.report.resumed.len(), n, "{tick:?}");
    }

    /// The notice `tm session ls` gets for `id`, read off the wire JSON.
    async fn notice(&self, id: &ManagedSessionId) -> Option<String> {
        let summary = super::record_to_summary(&self.record(id).await);
        let json = serde_json::to_value(summary).expect("summary json");
        json["conversation_lost"].as_str().map(str::to_owned)
    }
}

/// Whether `args` resume conversation `claude`.
fn resumes(args: &[String], claude: &str) -> bool {
    args.windows(2)
        .any(|w| w[0] == "--resume" && w[1] == claude)
}

/// #14511 criterion 2: the tmux server dies, `SessionEnd` arrives with the
/// stored id, and auto-resume launches `--resume` with that id.
/// Test: this function IS the test. Fails if `SessionEnd` erases the id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_session_lost_with_its_tmux_server_resumes_its_conversation_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;

    rig.tmux.lose();
    rig.hook(HookEvent::SessionEnd, FIRST).await;
    assert_eq!(
        rig.record(&id).await.state,
        ManagedSessionState::Stopped,
        "premise: SessionEnd stopped the record"
    );
    rig.auto_resume(1).await;

    let args = rig.tmux.launch_args(&id);
    assert!(resumes(&args, FIRST), "not resumed: {args:?}");
    assert_eq!(rig.notice(&id).await, None, "a resume gives no notice");
}

/// #14511: sessions that share a directory each resume their own conversation,
/// and one with no stored id starts fresh, says so, and takes no other's id.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn sessions_in_one_directory_keep_their_own_conversations_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let (a, b, c) = (
        rig.session().await,
        rig.session().await,
        rig.session().await,
    );
    rig.converse(&a, FIRST).await;
    rig.converse(&b, SECOND).await;

    rig.tmux.lose();
    rig.hook(HookEvent::SessionEnd, FIRST).await;
    rig.hook(HookEvent::SessionEnd, SECOND).await;
    rig.reap(&c).await;
    rig.auto_resume(3).await;
    for claude in [FRESH, SECOND, FIRST] {
        rig.hook(HookEvent::SessionStart, claude).await;
    }

    assert!(resumes(&rig.tmux.launch_args(&a), FIRST), "a's own");
    assert!(resumes(&rig.tmux.launch_args(&b), SECOND), "b's own");
    let fresh = rig.tmux.launch_args(&c);
    assert!(!fresh.iter().any(|a| a == "--resume"), "{fresh:?}");
    let stored = |r: SessionRecord| r.claude_session_id;
    assert_eq!(stored(rig.record(&a).await).as_deref(), Some(FIRST));
    assert_eq!(stored(rig.record(&b).await).as_deref(), Some(SECOND));
    assert_eq!(stored(rig.record(&c).await), None);
    assert!(rig.notice(&c).await.is_some(), "c lost its conversation");
}

/// #14511: `/clear` in a shared directory ends the stored conversation, and
/// the new one cannot be attributed. The old id must not survive to be resumed.
/// Test: this function IS the test. Fails if the ended id is kept there.
#[tokio::test]
async fn an_unattributed_start_forgets_an_ended_conversation_14511() {
    let rig = Rig::new().await;
    let (a, b) = (rig.session().await, rig.session().await);
    rig.converse(&a, FIRST).await;
    rig.converse(&b, SECOND).await;
    rig.hook(HookEvent::SessionEnd, FIRST).await;
    // The pane still runs `claude`, so the record is `Active` after `/clear`.
    rig.activate(&a).await;

    rig.hook(HookEvent::SessionStart, FRESH).await;

    assert_eq!(rig.record(&a).await.claude_session_id, None);
    assert_eq!(
        rig.record(&b).await.claude_session_id.as_deref(),
        Some(SECOND),
        "a neighbour whose conversation did not end keeps its id"
    );
}

/// #14511: a stopped neighbour keeps its id now, so a start that reports that
/// id is never linked to another session in the same directory.
/// Test: this function IS the test.
#[tokio::test]
async fn a_neighbours_stored_id_is_never_linked_14511() {
    let rig = Rig::new().await;
    let (a, b) = (rig.session().await, rig.session().await);
    rig.converse(&a, FIRST).await;
    rig.reap(&a).await;

    rig.hook(HookEvent::SessionStart, FIRST).await;

    assert_eq!(rig.record(&b).await.claude_session_id, None);
    assert_eq!(
        rig.record(&a).await.claude_session_id.as_deref(),
        Some(FIRST)
    );
}

/// #14511 criterion 3: no stored id. The relaunch says the conversation was not
/// resumed and why, and the `SessionStart` that records the fresh id keeps it.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_relaunch_without_a_stored_id_says_so_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    rig.tmux.lose();
    rig.reap(&id).await;
    rig.auto_resume(1).await;
    let args = rig.tmux.launch_args(&id);
    assert!(!args.iter().any(|a| a == "--resume"), "{args:?}");

    rig.hook(HookEvent::SessionStart, FRESH).await;

    assert_eq!(
        rig.record(&id).await.claude_session_id.as_deref(),
        Some(FRESH),
        "premise: the fresh id is recorded"
    );
    let notice = rig.notice(&id).await.expect("a notice");
    assert!(notice.contains("no conversation id was stored"), "{notice}");
}

/// #14511 criterion 3: a stored id whose transcript is gone, on the operator's
/// resume. The notice names the id and survives the fresh `SessionStart`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_relaunch_with_a_missing_transcript_says_so_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    let mgr = rig.state.session_manager().await;
    mgr.set_claude_session_id(&id, FIRST).await.expect("id");
    rig.tmux.lose();
    rig.reap(&id).await;

    // Later route steps talk to trusty-search; only the launch matters here.
    let _ = super::lifecycle::resume_managed(&rig.state, &id).await;
    let args = rig.tmux.launch_args(&id);
    assert!(!args.iter().any(|a| a == "--resume"), "{args:?}");
    rig.hook(HookEvent::SessionStart, FRESH).await;

    let notice = rig.notice(&id).await.expect("a notice");
    assert!(notice.contains(FIRST), "names the conversation: {notice}");
    assert!(notice.contains("transcript"), "gives the reason: {notice}");
}

/// #14511: a new session's first launch gives no notice.
/// Test: this function IS the test.
#[tokio::test]
async fn a_first_launch_gives_no_notice_14511() {
    let rig = Rig::new().await;
    let id = rig.session().await;
    assert_eq!(rig.notice(&id).await, None);
    rig.hook(HookEvent::SessionStart, FIRST).await;
    assert_eq!(rig.notice(&id).await, None);
}

/// #14511: a record stored before the marks existed still loads, and a record
/// with none of them stores no new key.
/// Test: this function IS the test.
#[tokio::test]
async fn a_record_without_conversation_marks_still_loads_14511() {
    let rig = Rig::new().await;
    let id = rig.session().await;
    let json = serde_json::to_value(rig.record(&id).await).expect("json");
    assert!(json.get("conversation").is_none(), "{json}");
    let back: SessionRecord = serde_json::from_value(json).expect("an old record loads");
    assert_eq!(back.id, id);
}

/// A pane that runs something other than an idle shell, as `claude` does.
const RUNNING: &[&str] = &["sleep", "600"];

/// #14511 criterion 2, with a real kill: a session on its own tmux server, the
/// server is killed, `SessionEnd` arrives with the stored id. The pane gate
/// must read the dead server as gone, and auto-resume must recreate the pane
/// on a live server and launch `--resume` with that id.
/// Test: this function IS the test. Fails if `SessionEnd` erases the id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_killed_tmux_server_resumes_the_conversation_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::on_real_tmux().await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;
    let name = rig.record(&id).await.tmux_name;
    let server = rig.real_pane(&id, "killed", RUNNING).await;
    assert_eq!(
        server.tmux(&["list-sessions", "-F", "#{session_name}"]),
        name,
        "premise: the session lives on the server about to die"
    );

    server.kill();
    rig.hook(HookEvent::SessionEnd, FIRST).await;
    assert_eq!(
        rig.record(&id).await.state,
        ManagedSessionState::Stopped,
        "the gate must not defer on a dead server"
    );
    rig.auto_resume(1).await;

    let args = rig.tmux.launch_args(&id);
    assert!(resumes(&args, FIRST), "not resumed: {args:?}");
    assert_eq!(rig.notice(&id).await, None, "a resume gives no notice");
    let live = rig.tmux.list_sessions().expect("the default server");
    assert!(live.contains(&name), "the pane was recreated: {live:?}");
    rig.tmux.kill_session(&name).expect("clean up");
}

/// #14511 review F1, sequence A: `/clear` ends FIRST while the pane still runs,
/// and the `SessionStart` of its successor is lost. A later server loss must
/// not bring back the conversation the user cleared.
/// Test: this function IS the test. Fails if the id is kept behind a live pane.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_cleared_conversation_whose_successor_is_unknown_is_not_resumed_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;
    let server = rig.real_pane(&id, "clear", RUNNING).await;

    rig.hook(HookEvent::SessionEnd, FIRST).await;
    let args = rig.lose_and_relaunch(&id, &server).await;

    assert!(!args.iter().any(|a| a == "--resume"), "{args:?}");
    assert!(rig.notice(&id).await.is_some(), "the loss is reported");
}

/// #14511 review F1, sequence A in the other order: the successor's
/// `SessionStart` comes first and is refused, because FIRST still reads as
/// live (#4337). `SessionEnd` for FIRST follows.
/// Test: this function IS the test. Fails if the id is kept behind a live pane.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_cleared_conversation_is_not_resumed_when_its_successor_came_first_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;
    let server = rig.real_pane(&id, "clear-first", RUNNING).await;
    {
        // The #4337 refusal looks for the stored id's transcript under `$HOME`.
        let home = TempHome::set();
        let dir = crate::core::trusty_tools_config::managed_claude_config_dir_at(home.dir.path())
            .join("projects")
            .join(crate::runtime::encode_project_dir(&rig.ws));
        std::fs::create_dir_all(&dir).expect("projects dir");
        std::fs::write(dir.join(format!("{FIRST}.jsonl")), "{}").expect("transcript");
        rig.hook(HookEvent::SessionStart, FRESH).await;
    }
    assert_eq!(
        rig.stored(&id).await.as_deref(),
        Some(FIRST),
        "premise: the successor was refused"
    );

    rig.hook(HookEvent::SessionEnd, FIRST).await;
    let args = rig.lose_and_relaunch(&id, &server).await;

    assert!(!args.iter().any(|a| a == "--resume"), "{args:?}");
    assert!(rig.notice(&id).await.is_some(), "the loss is reported");
}

/// #14511 review F1, sequence B: a nested `claude` run from the session's shell
/// links its own id to a record that had none, and ends. It was never this
/// session's conversation, so a server loss must not resume it.
/// Test: this function IS the test. Fails if the id is kept behind a live pane.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_ended_nested_conversation_is_not_resumed_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig = Rig::new().await;
    let id = rig.session().await;
    let server = rig.real_pane(&id, "nested", RUNNING).await;
    rig.transcript(SECOND);
    rig.hook(HookEvent::SessionStart, SECOND).await;
    assert_eq!(
        rig.stored(&id).await.as_deref(),
        Some(SECOND),
        "premise: the nested id was linked"
    );

    rig.hook(HookEvent::SessionEnd, SECOND).await;
    let args = rig.lose_and_relaunch(&id, &server).await;

    assert!(!args.iter().any(|a| a == "--resume"), "{args:?}");
    assert!(rig.notice(&id).await.is_some(), "the loss is reported");
}

/// #14511 review F5: a normal exit leaves the pane at its shell. That pane is
/// proven live too, so the ended conversation is forgotten and a bare `tm`
/// there starts a new one, as before #14511.
/// Test: this function IS the test. Fails if the id is kept behind an idle pane.
#[tokio::test]
#[serial_test::serial]
async fn a_normal_exit_into_a_live_shell_forgets_the_conversation_14511() {
    let rig = Rig::new().await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;
    let server = rig.real_pane(&id, "exit", &["sh", "-i"]).await;
    server.wait_until_idle();

    rig.hook(HookEvent::SessionEnd, FIRST).await;

    assert_eq!(rig.stored(&id).await, None);
    assert_eq!(rig.record(&id).await.state, ManagedSessionState::Stopped);
    server.kill();
}

/// #14511 review F1, the race: `SessionEnd` arrives while the pane's state is
/// unknown. A socket that hangs up on every client stands for a dying server,
/// and tmux exits with an error; a socket no server can be named for defers
/// the stop. Neither proves the pane live, so neither may forget the
/// conversation.
/// Test: this function IS the test. Fails if an unknown pane clears the id.
#[tokio::test]
#[serial_test::serial]
async fn an_unreadable_pane_never_forgets_the_conversation_14511() {
    let dying = PrivateServer::socket_for("dying");
    let listener = std::os::unix::net::UnixListener::bind(&dying).expect("a dying server");
    // Ends with the test process: every client is dropped unanswered.
    std::thread::spawn(move || listener.incoming().for_each(drop));
    let elsewhere = PathBuf::from("/elsewhere/tm-ws-14511");
    for (socket, state) in [
        (dying, ManagedSessionState::Stopped),
        (elsewhere, ManagedSessionState::Active),
    ] {
        let rig = Rig::new().await;
        let id = rig.session().await;
        rig.converse(&id, FIRST).await;
        rig.put_on(&id, &socket).await;

        rig.hook(HookEvent::SessionEnd, FIRST).await;

        let case = socket.display();
        assert_eq!(rig.stored(&id).await.as_deref(), Some(FIRST), "{case}");
        assert_eq!(rig.record(&id).await.state, state, "{case}");
    }
}

/// #14511 review F2: a neighbour's `SessionStart` arrives after the relaunch
/// wrote `Active` and before it launched. It must not erase the id of the
/// session being relaunched, or the next server loss brings that one back blank.
/// Test: this function IS the test. Fails if the record is still marked ended
/// in that window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_neighbours_start_during_a_relaunch_keeps_the_conversation_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let rig =
        Rig::with_a_hook_during_relaunch(LostServer::default(), HookEvent::SessionStart, FRESH)
            .await;
    let (relaunched, neighbour) = (rig.session().await, rig.session().await);
    rig.converse(&relaunched, FIRST).await;
    let name = rig.record(&relaunched).await.tmux_name;
    rig.tmux.kill_session(&name).expect("the pane is lost");
    rig.hook(HookEvent::SessionEnd, FIRST).await;

    rig.auto_resume(1).await;

    let args = rig.tmux.launch_args(&relaunched);
    assert!(resumes(&args, FIRST), "not resumed: {args:?}");
    assert_eq!(rig.stored(&relaunched).await.as_deref(), Some(FIRST));
    assert_eq!(rig.stored(&neighbour).await, None, "an ambiguous start");
}

/// #14511 review F1, the race with a relaunch: the reaper stopped the session
/// first, so the dying `claude`'s `SessionEnd` arrives after the pane was
/// recreated. The live pane is the new one and proves nothing about the ended
/// conversation, which the launch is about to resume.
/// Test: this function IS the test. Fails if the recreated pane clears the id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_late_session_end_during_a_relaunch_keeps_the_conversation_14511() {
    let _claude = crate::test_support::fake_claude_on_path();
    let tmux = LostServer::on_real_tmux();
    let rig = Rig::with_a_hook_during_relaunch(tmux, HookEvent::SessionEnd, FIRST).await;
    let id = rig.session().await;
    rig.converse(&id, FIRST).await;
    let name = rig.record(&id).await.tmux_name;
    rig.tmux.kill_session(&name).expect("the pane is lost");
    rig.reap(&id).await;

    rig.auto_resume(1).await;

    let args = rig.tmux.launch_args(&id);
    assert!(resumes(&args, FIRST), "not resumed: {args:?}");
    assert_eq!(rig.stored(&id).await.as_deref(), Some(FIRST));
    rig.tmux.kill_session(&name).expect("clean up");
}
