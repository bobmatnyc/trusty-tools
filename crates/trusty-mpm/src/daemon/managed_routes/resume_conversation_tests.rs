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
//! session list, so no test here can reach a real tmux server.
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
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionRecord,
};
use crate::supervisor::SupervisorConfig;

const FIRST: &str = "550e8400-e29b-41d4-a716-446655414511";
const SECOND: &str = "550e8400-e29b-41d4-a716-446655414512";
const FRESH: &str = "550e8400-e29b-41d4-a716-446655414513";

/// An in-memory tmux server that can be lost, and that keeps the launch spec
/// of every launch line typed into a pane.
#[derive(Default)]
struct LostServer {
    sessions: Mutex<Vec<String>>,
    launches: Mutex<Vec<LaunchSpec>>,
}

impl LostServer {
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
    fn create_session(&self, name: &str, _workdir: &str) -> Result<(), ManagedError> {
        self.sessions
            .lock()
            .expect("sessions")
            .push(name.to_owned());
        Ok(())
    }

    fn kill_session(&self, name: &str) -> Result<(), ManagedError> {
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
        Ok(self.sessions.lock().expect("sessions").clone())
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
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("workspace");
        let ws = ws.canonicalize().expect("canonical workspace");
        let tmux = Arc::new(LostServer::default());
        let driver: Arc<dyn ManagedTmuxDriver> = tmux.clone();
        let state = Arc::new(
            DaemonState::with_root_isolated_managed_and_driver(
                dir.path().join("framework"),
                driver,
            )
            .await,
        );
        super::auto_relaunch::install_auto_relauncher(&state).await;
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
        let dir = FrameworkPaths::from_root(self.state.framework_root())
            .managed_claude_config_dir()
            .join("projects")
            .join(crate::runtime::encode_project_dir(&self.ws));
        std::fs::create_dir_all(&dir).expect("projects dir");
        std::fs::write(dir.join(format!("{claude}.jsonl")), "{}").expect("transcript");
    }

    /// Deliver one hook event, as the session's `claude` does.
    async fn hook(&self, event: HookEvent, claude: &str) {
        let post = HookPost {
            session_id: claude.to_owned(),
            event,
            payload: serde_json::json!({ "cwd": self.ws.display().to_string() }),
        };
        ingest_hook(&self.state, post).await.expect("hook accepted");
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
