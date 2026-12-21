//! The record a `SessionStart` leaves in the legacy registry (#13910).
//!
//! Why: a hook-registered record kept a blank workdir although the payload
//! carried `cwd`, and each `/clear` or resume inside one `claude` left the
//! earlier record Active until that `claude` exited.
//! What: drives `ingest_hook` (HTTP) and `ingest_hook_from_socket_with`
//! (socket, with an injected bind) against a hermetic state, then reads the
//! records back as `GET /sessions` serializes them.
//! Test: this file IS the test module.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::core::hook::HookEvent;
use crate::core::paths::FrameworkPaths;
use crate::core::session::{SessionId, SessionStatus};
use crate::core::twin_identity::ClaudeProcess;
use crate::daemon::api::HookPost;
use crate::daemon::rpc::sessions_legacy_ops::{ingest_hook, ingest_hook_from_socket_with};
use crate::daemon::services::delegation_repair_caller::RepairPeer;
use crate::daemon::state::DaemonState;

/// The `claude` every `/clear` in one terminal runs under.
const CLAUDE: ClaudeProcess = ClaudeProcess {
    pid: 300,
    start_time: 50,
};

/// A sibling `claude` in another terminal: same pid, later start time.
const SIBLING: ClaudeProcess = ClaudeProcess {
    pid: 300,
    start_time: 51,
};

/// A state rooted at an empty temp directory, plus the directory.
fn hermetic() -> (Arc<DaemonState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())));
    (state, dir)
}

/// A `SessionStart` for `id` carrying `payload`.
fn session_start(id: SessionId, payload: Value) -> HookPost {
    HookPost {
        session_id: id.0.to_string(),
        event: HookEvent::SessionStart,
        payload,
    }
}

/// Announce a new session id over the socket, bound to `claude`.
async fn announce(state: &Arc<DaemonState>, claude: ClaudeProcess) -> SessionId {
    let id = SessionId::new();
    let bind = move |held: Arc<DaemonState>, session: SessionId, _peer: RepairPeer| async move {
        held.bind_session_claude(session, claude)
    };
    ingest_hook_from_socket_with(state, session_start(id, json!({})), None, bind)
        .await
        .expect("the SessionStart is ingested");
    id
}

/// `id`'s record as `GET /sessions` serializes it.
fn wire(state: &DaemonState, id: SessionId) -> Value {
    serde_json::to_value(state.session(id).expect("the record is kept")).expect("serializes")
}

/// Whether `id`'s wire record reads superseded; an absent field reads false.
fn superseded(state: &DaemonState, id: SessionId) -> bool {
    wire(state, id)
        .get("superseded")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// #13910 AC1: a `SessionStart` carrying `cwd` registers its record with that
/// canonical path as the workdir; one without `cwd` still registers.
#[tokio::test]
async fn a_session_start_records_the_payload_cwd_as_its_workdir_13910() {
    let (state, _root) = hermetic();
    let cwd = tempfile::tempdir().expect("cwd dir");
    let canonical = std::fs::canonicalize(cwd.path()).expect("canonical cwd");

    let with_cwd = SessionId::new();
    let payload = json!({"cwd": cwd.path().to_string_lossy()});
    ingest_hook(&state, session_start(with_cwd, payload))
        .await
        .expect("ingested");
    assert_eq!(
        wire(&state, with_cwd)["workdir"],
        json!(canonical.to_string_lossy()),
        "the record carries the payload's canonical cwd"
    );

    let without_cwd = SessionId::new();
    ingest_hook(&state, session_start(without_cwd, json!({})))
        .await
        .expect("ingested");
    assert_eq!(wire(&state, without_cwd)["workdir"], json!(""));
}

/// #13910 AC3: a newer id announced by the same `claude` (pid + start time)
/// leaves the older record kept, Stopped and superseded. A sibling `claude`'s
/// record and an HTTP-announced id, which binds no `claude`, change nothing.
#[tokio::test]
async fn a_newer_session_from_the_same_claude_supersedes_the_older_13910() {
    let (state, _root) = hermetic();
    let older = announce(&state, CLAUDE).await;
    let sibling = announce(&state, SIBLING).await;

    let over_http = SessionId::new();
    ingest_hook(&state, session_start(over_http, json!({})))
        .await
        .expect("ingested");
    assert!(!superseded(&state, older), "an HTTP id supersedes nothing");
    assert_eq!(wire(&state, older)["status"], json!("Active"));

    let newer = announce(&state, CLAUDE).await;
    let old = state.session(older).expect("the older record is kept");
    assert_eq!(old.status, SessionStatus::Stopped);
    assert!(superseded(&state, older), "{}", wire(&state, older));

    for live in [newer, sibling, over_http] {
        assert_eq!(wire(&state, live)["status"], json!("Active"), "{live:?}");
        assert!(!superseded(&state, live), "{live:?}");
    }
}
