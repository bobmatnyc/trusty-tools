//! #11090: the registration's capture task records a `tm launch` session's
//! tmux identity once tmux creates the session, even though the launch
//! registers first. Real tmux, on a private server the test owns.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

use crate::core::paths::FrameworkPaths;
use crate::core::session::SessionId;
use crate::daemon::state::DaemonState;
use crate::test_support::tmux_session::{
    PrivateTmuxServer, ScratchTmuxSession, reserved_session_name,
};

/// `POST /sessions` on the real daemon router, as `tm launch` sends it
/// (`launch_host::register_launch`); the new record's id.
async fn register_like_tm_launch(state: &Arc<DaemonState>, body: serde_json::Value) -> SessionId {
    let request = Request::builder()
        .method("POST")
        .uri("/sessions")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).expect("encode body")))
        .expect("build request");
    let response = crate::daemon::api::router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("router answers");
    assert!(response.status().is_success(), "{}", response.status());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let answer: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    serde_json::from_value(answer["id"].clone()).expect("session id")
}

/// #11090 regression: `tm launch` registers (step 10) before it creates the
/// tmux session (step 12). The capture task read the identity at once, found
/// no pane, and never retried, so no launch session was ever followed. Red on
/// 52545e1791. The identity is only ever written by the daemon's own task.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_registered_before_its_tmux_session_records_its_identity_11090() {
    let tmux = crate::core::tmux::resolve_tmux_binary_or_bare();
    if !ScratchTmuxSession::tmux_available(&tmux) {
        eprintln!("skipping: tmux is not available");
        return;
    }
    let server = PrivateTmuxServer::new(&tmux, "lr11090");
    let socket = crate::core::tmux_server::ambient_socket_dir().join(server.name());
    let name = reserved_session_name("launch11090");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())));

    let id = register_like_tm_launch(
        &state,
        serde_json::json!({
            "project": dir.path(),
            "project_path": dir.path(),
            "name": name,
            "tmux_socket": socket,
        }),
    )
    .await;
    assert_eq!(state.session(id).and_then(|s| s.tmux_identity), None);

    // The launch's splash runs between the two steps; the capture task has
    // already looked once by the time tmux creates the session.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _session = ScratchTmuxSession::spawn_on_socket(&tmux, Some(server.name()), &name, "sh");

    let deadline = Instant::now() + Duration::from_secs(20);
    let identity = loop {
        if let Some(identity) = state.session(id).and_then(|s| s.tmux_identity) {
            break Some(identity);
        }
        if Instant::now() > deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let identity = identity.expect("the launch session's tmux identity is recorded");
    let exact = trusty_common::tmux::exact_session_target(&name);
    let pane = server
        .query(&["list-panes", "-t", &exact, "-F", "#{pane_id}"])
        .expect("pane id");
    assert_eq!(identity.pane_id, pane);
    assert!(identity.session_id.starts_with('$'), "{identity:?}");
}
