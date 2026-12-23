//! Session state model.
//!
//! Why: The daemon, TUI, and Telegram bot all need a shared view of what a
//! Claude Code session is and what state it is in.
//! What: Defines `SessionId`, `SessionStatus`, and the `Session` snapshot type
//! exchanged over IPC.
//! Test: `cargo test -p trusty-mpm-core` round-trips a `Session` through JSON.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Stable identifier for a managed session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(value_type = String, format = "uuid")]
pub struct SessionId(pub Uuid);

impl SessionId {
    /// Generate a fresh random session id.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Lifecycle state of a managed Claude Code session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub enum SessionStatus {
    /// Session process is spawning.
    Starting,
    /// Session is running and accepting input.
    Active,
    /// Session is blocked awaiting a permission decision.
    AwaitingApproval,
    /// Session has been detached but the process is still alive.
    Detached,
    /// Session has been paused by the operator; its state is saved for resume.
    Paused,
    /// Session process has exited.
    Stopped,
}

impl SessionStatus {
    /// The canonical display word for this status.
    ///
    /// Why: several surfaces (the coordinator LLM prompt, the dashboard) render
    /// a status as a human word. Historically each hand-rolled its own match,
    /// which drifted from the serde wire form; centralizing the mapping here —
    /// next to the enum — keeps every surface byte-identical to the wire form
    /// (the enum has no `rename_all`, so the serde name and this word match).
    /// What: maps each variant to its PascalCase name.
    /// Test: `status_word_matches_serde` pins it against the serde form.
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Starting => "Starting",
            SessionStatus::Active => "Active",
            SessionStatus::AwaitingApproval => "AwaitingApproval",
            SessionStatus::Detached => "Detached",
            SessionStatus::Paused => "Paused",
            SessionStatus::Stopped => "Stopped",
        }
    }
}

impl fmt::Display for SessionStatus {
    /// Render the canonical display word (see [`SessionStatus::as_str`]).
    ///
    /// Why: lets callers use `status.to_string()` / `{status}` instead of a
    /// bespoke match; the output is byte-identical to the serde wire token.
    /// What: writes [`SessionStatus::as_str`].
    /// Test: `status_word_matches_serde`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Control model used to host a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub enum ControlModel {
    /// Session runs inside a named tmux session.
    Tmux,
    /// Session runs under a daemon-owned PTY.
    Pty,
    /// Session runs non-interactively via the Claude Code SDK / headless mode.
    Sdk,
}

/// How a managed session was discovered or created.
///
/// Why: most Claude Code sessions run in native Terminal.app windows rather
/// than tmux, so the dashboard and API must distinguish a tmux-discovered
/// session from a bare OS process so operators know what they can control.
/// What: [`Tmux`](SessionHost::Tmux) for tmux-hosted sessions (the default,
/// for backward compatibility), [`Native`](SessionHost::Native) for a
/// `claude`/`claude-code` OS process discovered via `ps`.
/// Test: covered by `Session` JSON round-trip tests and the discovery suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SessionHost {
    /// Session was created or discovered inside a tmux session.
    #[default]
    Tmux,
    /// Session is a native OS process (e.g. running in Terminal.app).
    Native,
}

/// A point-in-time snapshot of a session, returned by the daemon API.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Session {
    /// Unique session id.
    pub id: SessionId,
    /// Working directory the session was launched in.
    pub workdir: String,
    /// Current lifecycle status.
    pub status: SessionStatus,
    /// How the session is hosted.
    pub control: ControlModel,
    /// Number of active agent delegations within the session.
    pub active_delegations: u32,
    /// Friendly tmux session name (`tm-<adjective>-<noun>`).
    ///
    /// Why: the daemon's reaper compares this against the live tmux session
    /// list, and the dashboard shows it instead of the raw UUID.
    #[serde(default)]
    pub tmux_name: String,
    /// When the session was registered with the daemon.
    #[serde(default = "SystemTime::now")]
    #[schema(value_type = String, format = "date-time")]
    pub created_at: SystemTime,
    /// When the session was last observed alive (heartbeat / activity).
    #[serde(default = "SystemTime::now")]
    #[schema(value_type = String, format = "date-time")]
    pub last_seen: SystemTime,
    /// The trusty-mpm project this session belongs to, if any.
    ///
    /// Why: a session is started inside a registered project; recording the
    /// project root lets the CLI and dashboard filter sessions per project.
    /// `None` for sessions started outside any registered project.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub project_path: Option<PathBuf>,
    /// When the session was paused (`None` if not paused).
    ///
    /// Why: the operator pauses a session to step away and resume later; the
    /// pause timestamp is shown in the dashboard and persisted to disk.
    /// What: stamped to now on pause, cleared to `None` on resume.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "date-time")]
    pub paused_at: Option<SystemTime>,
    /// A short summary captured when the session was paused.
    ///
    /// Why: gives the operator a "where I left off" note when resuming; either
    /// supplied explicitly or derived from the captured pane output.
    /// What: free-form text, cleared to `None` on resume.
    #[serde(default)]
    pub pause_summary: Option<String>,
    /// How the session was discovered or created.
    ///
    /// Why: native Terminal.app `claude` processes are discovered alongside
    /// tmux sessions; the dashboard shows the origin so operators know whether
    /// the session is tmux-controllable.
    /// What: defaults to [`SessionHost::Tmux`] for backward compatibility.
    #[serde(default)]
    pub origin: SessionHost,
    /// OS process id, when the session is a discovered native process.
    ///
    /// Why: native sessions are keyed by pid; recording it lets the discovery
    /// scan skip a process already registered and lets the dashboard show it.
    /// What: `Some(pid)` for [`SessionHost::Native`] sessions, `None` otherwise.
    #[serde(default)]
    pub pid: Option<u32>,
    /// The socket of the tmux server the session runs on; `None` is the
    /// default server.
    ///
    /// Why (#10101): a CLI launch starts a fresh PM on its workspace's own
    /// server, which the default server cannot see; every tmux call for this
    /// session must go to that server.
    /// What: set from the registration body; absent from older records, so
    /// those stay on the default server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub tmux_socket: Option<PathBuf>,
    /// The session's own tmux pane, read on its server right after launch
    /// (#11090).
    ///
    /// Why: a `tmux rename-session` keeps the pane; the record names the old
    /// session until a follow pass reads which session holds this pane now.
    /// What: `None` until the daemon captures it, and whenever the capture
    /// failed (fail closed: a session with no identity is never followed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_identity: Option<TmuxIdentity>,
    /// A newer session of the same `claude` (pid + start time) replaced this
    /// one (#13910).
    ///
    /// Why: each `/clear`, resume or startup in one `claude` registers a new
    /// id; the earlier record is kept, Stopped, and marked so `tm status` can
    /// count it apart from a session that ended.
    /// What: set once by `DaemonState::supersede_prior_sessions`; absent from
    /// older records and from the wire while false.
    /// Test: `a_newer_session_from_the_same_claude_supersedes_the_older_13910`,
    /// `a_session_record_without_superseded_still_loads_13910`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

/// A legacy session's pane, the server instance it was read on, and its
/// session's `$N` id (#11090).
///
/// Why: a `%N` pane id is unique only within one server instance (#9004);
/// the follow and the rename trust the pane only on the recorded server.
/// What: the fields of
/// [`crate::session_manager::pane_identity::capture`], all present or the
/// identity is not stored.
/// Test: `a_launch_session_records_its_pane_identity_11090`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TmuxIdentity {
    /// The pane's `%N` id.
    pub pane_id: String,
    /// The server instance, `<pid>:<start_time>`.
    pub server: String,
    /// The `$N` id of the session that held the pane at capture.
    pub session_id: String,
}

impl Session {
    /// Build a freshly-registered session with derived metadata.
    ///
    /// Why: every call site that creates a `Session` needs the same defaults —
    /// a friendly tmux name and `created_at`/`last_seen` stamped to now;
    /// centralizing it prevents drift. A session belongs to a project, so the
    /// tmux name should identify that project rather than be random.
    /// What: when `project_dir` is `Some`, derives `tmux_name` from the folder
    /// basename via [`crate::core::names::name_from_dir`] (`tm-<folder>`); when
    /// `None`, falls back to the UUID-derived [`crate::core::names::name_from_uuid`].
    /// Both timestamps are stamped to the current time.
    /// Test: `new_derives_tmux_name`, `new_derives_tmux_name_from_dir`.
    pub fn new(
        id: SessionId,
        workdir: impl Into<String>,
        control: ControlModel,
        project_dir: Option<&Path>,
    ) -> Self {
        let now = SystemTime::now();
        let tmux_name = match project_dir {
            Some(dir) => crate::core::names::name_from_dir(dir),
            None => crate::core::names::name_from_uuid(&id.0),
        };
        Self {
            id,
            workdir: workdir.into(),
            status: SessionStatus::Starting,
            control,
            active_delegations: 0,
            tmux_name,
            created_at: now,
            last_seen: now,
            project_path: None,
            paused_at: None,
            pause_summary: None,
            origin: SessionHost::Tmux,
            pid: None,
            tmux_socket: None,
            tmux_identity: None,
            superseded: false,
        }
    }

    /// Mark the session as observed alive right now.
    ///
    /// Why: the reaper and dashboard use `last_seen` to distinguish active from
    /// stale sessions; heartbeats and activity must refresh it.
    /// What: sets `last_seen` to the current time.
    /// Test: `touch_advances_last_seen`.
    pub fn touch(&mut self) {
        self.last_seen = SystemTime::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_json_roundtrip() {
        let mut session = Session::new(SessionId::new(), "/tmp/project", ControlModel::Tmux, None);
        session.status = SessionStatus::Active;
        session.active_delegations = 2;
        let json = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, session.id);
        assert_eq!(back.active_delegations, 2);
        assert_eq!(back.tmux_name, session.tmux_name);
    }

    #[test]
    fn new_derives_tmux_name() {
        let id = SessionId::new();
        let session = Session::new(id, "/tmp/p", ControlModel::Tmux, None);
        assert_eq!(session.tmux_name, crate::core::names::name_from_uuid(&id.0));
        assert!(session.tmux_name.starts_with("tm-"));
        assert_eq!(session.status, SessionStatus::Starting);
    }

    #[test]
    fn new_derives_tmux_name_from_dir() {
        // With a project dir the tmux name is the sanitized folder, not random.
        let dir = std::path::Path::new("/Users/x/trusty-mpm");
        let session = Session::new(
            SessionId::new(),
            "/Users/x/trusty-mpm",
            ControlModel::Tmux,
            Some(dir),
        );
        assert_eq!(session.tmux_name, "tm-trusty-mpm");
    }

    #[test]
    fn new_has_no_project_by_default() {
        let session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        assert_eq!(session.project_path, None);
    }

    #[test]
    fn project_path_survives_json_roundtrip() {
        let mut session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        session.project_path = Some(std::path::PathBuf::from("/work/proj"));
        let json = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.project_path,
            Some(std::path::PathBuf::from("/work/proj"))
        );
    }

    #[test]
    fn new_has_no_pause_state_by_default() {
        let session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        assert_eq!(session.paused_at, None);
        assert_eq!(session.pause_summary, None);
    }

    #[test]
    fn pause_state_survives_json_roundtrip() {
        let mut session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        session.status = SessionStatus::Paused;
        session.paused_at = Some(SystemTime::now());
        session.pause_summary = Some("mid-task".to_string());
        let json = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(back.status, SessionStatus::Paused);
        assert!(back.paused_at.is_some());
        assert_eq!(back.pause_summary.as_deref(), Some("mid-task"));
    }

    #[test]
    fn new_defaults_to_tmux_host_without_pid() {
        let session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        assert_eq!(session.origin, SessionHost::Tmux);
        assert_eq!(session.pid, None);
    }

    #[test]
    fn native_host_state_survives_json_roundtrip() {
        let mut session = Session::new(SessionId::new(), "/work/proj", ControlModel::Pty, None);
        session.origin = SessionHost::Native;
        session.pid = Some(4242);
        let json = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(back.origin, SessionHost::Native);
        assert_eq!(back.pid, Some(4242));
    }

    #[test]
    fn session_host_label_is_lowercase_in_json() {
        // The wire form must be a stable lowercase token the dashboard keys on.
        assert_eq!(
            serde_json::to_string(&SessionHost::Native).unwrap(),
            "\"native\"",
        );
        assert_eq!(
            serde_json::to_string(&SessionHost::Tmux).unwrap(),
            "\"tmux\"",
        );
    }

    #[test]
    fn legacy_session_json_without_origin_defaults_to_tmux() {
        // Sessions persisted before the `origin`/`pid` fields existed must still
        // deserialize, defaulting to a tmux host.
        let legacy = r#"{
            "id": "00000000-0000-0000-0000-000000000000",
            "workdir": "/tmp/p",
            "status": "Active",
            "control": "Tmux",
            "active_delegations": 0
        }"#;
        let back: Session = serde_json::from_str(legacy).unwrap();
        assert_eq!(back.origin, SessionHost::Tmux);
        assert_eq!(back.pid, None);
    }

    #[test]
    fn status_word_matches_serde() {
        // The Display/as_str rendering MUST stay byte-identical to the serde
        // wire token for every variant — that byte-identity is the whole point
        // of removing the duplicated coordinator match (PR: stringly-typed).
        for status in [
            SessionStatus::Starting,
            SessionStatus::Active,
            SessionStatus::AwaitingApproval,
            SessionStatus::Detached,
            SessionStatus::Paused,
            SessionStatus::Stopped,
        ] {
            let serde = serde_json::to_string(&status).unwrap();
            let serde_word = serde.trim_matches('"');
            assert_eq!(status.as_str(), serde_word);
            assert_eq!(status.to_string(), serde_word);
        }
        // Pin the exact literals the coordinator surface historically emitted.
        assert_eq!(SessionStatus::Starting.to_string(), "Starting");
        assert_eq!(SessionStatus::Active.to_string(), "Active");
        assert_eq!(
            SessionStatus::AwaitingApproval.to_string(),
            "AwaitingApproval"
        );
        assert_eq!(SessionStatus::Detached.to_string(), "Detached");
        assert_eq!(SessionStatus::Paused.to_string(), "Paused");
        assert_eq!(SessionStatus::Stopped.to_string(), "Stopped");
    }

    #[test]
    fn touch_advances_last_seen() {
        let mut session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        let before = session.last_seen;
        std::thread::sleep(std::time::Duration::from_millis(2));
        session.touch();
        assert!(session.last_seen >= before);
    }

    /// #13910: a record written before `superseded` existed still loads and
    /// reads not superseded; a superseded record round-trips, and a false
    /// flag stays off the wire.
    #[test]
    fn a_session_record_without_superseded_still_loads_13910() {
        let old = serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "workdir": "",
            "status": "Stopped",
            "control": "Tmux",
            "active_delegations": 0,
            "tmux_name": "tm-old",
        });
        let loaded: Session = serde_json::from_value(old).expect("an older record loads");
        assert!(!loaded.superseded);
        assert!(
            serde_json::to_value(&loaded)
                .unwrap()
                .get("superseded")
                .is_none()
        );

        let mut session = loaded;
        session.superseded = true;
        let wire = serde_json::to_value(&session).unwrap();
        assert_eq!(wire["superseded"], serde_json::json!(true));
        let back: Session = serde_json::from_value(wire).unwrap();
        assert!(back.superseded);
    }
}
