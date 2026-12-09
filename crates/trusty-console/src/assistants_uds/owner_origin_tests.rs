//! Which asks reach the ask daemon as the owner's (#12453).
//!
//! What: the production loopback guard and tailnet gate in front of the real
//! router, and a fake ask daemon that records the request line it read, so
//! each case asserts on the `origin` the daemon actually received.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinHandle;
use tower::ServiceExt;

use super::owner_origin::ask_origin;
use crate::server::{AppState, build_router, guard_loopback_listener};
use crate::tailnet_peer::AdmittedBy;

const OWNER: &str = "owner@example.com";

/// A root holding instance `id`, a `0700` data dir, and a one-shot fake
/// daemon on `id`'s socket that answers and returns the request it read.
struct Seeded {
    _root: tempfile::TempDir,
    _data: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    daemon: JoinHandle<Value>,
}

impl Seeded {
    fn new(id: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let data = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join(id)).expect("mkdir");
        std::fs::write(root.path().join(id).join("instructions.md"), "x").expect("write");
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        let socket = data.path().join(format!("trusty-agents-{id}.sock"));
        let listener = UnixListener::bind(&socket).expect("bind");
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let daemon = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read)
                .read_line(&mut line)
                .await
                .expect("read");
            let reply =
                "{\"protocol\":1,\"daemon_pid\":7,\"outcome\":\"answer\",\"answer\":\"ok\"}\n";
            write.write_all(reply.as_bytes()).await.expect("write");
            serde_json::from_str(&line).expect("request is JSON")
        });
        Self {
            root: root.path().to_path_buf(),
            data: data.path().to_path_buf(),
            _root: root,
            _data: data,
            daemon,
        }
    }

    fn state(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_data_dir(self.data.clone())
    }
}

/// POST `body` to `id`'s ask route on a loopback listener, with this
/// listener's own Host and Origin plus `extra` headers; the status.
async fn post_loopback(state: AppState, id: &str, body: &str, extra: &[(&str, &str)]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("guard");
    let mut req = Request::post(format!("/api/console/assistants/{id}/ask"))
        .header("host", host.clone())
        .header("origin", format!("http://{host}"))
        .header("content-type", "application/json");
    for (name, value) in extra {
        req = req.header(*name, *value);
    }
    let resp = router
        .oneshot(req.body(Body::from(body.to_owned())).expect("request"))
        .await
        .expect("response");
    resp.status().as_u16()
}

/// The headers a `tailscale serve` front end, or a client forging one, adds.
const FORGED_OWNER_HEADERS: &[(&str, &str)] = &[
    ("tailscale-user-login", OWNER),
    ("tailscale-user-name", "Owner"),
    ("x-forwarded-for", "100.64.0.2"),
    ("x-ta-origin", "cli"),
    ("origin-channel", "cli"),
];

/// Control 2: a loopback ask — the `tailscale serve` path — reaches the
/// daemon with no `origin`, whatever owner headers it carries.
#[tokio::test]
async fn a_loopback_ask_with_forged_owner_headers_is_not_owner() {
    let seeded = Seeded::new("loopcase");
    let body = json!({ "question": "send it" }).to_string();
    let status = post_loopback(seeded.state(), "loopcase", &body, FORGED_OWNER_HEADERS).await;
    assert_eq!(status, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert!(seen.get("origin").is_none(), "loopback forwarded {seen}");
}

/// Control 2: a client-supplied `origin` body field is refused before any
/// dial, so it can never reach the daemon.
#[tokio::test]
async fn a_client_supplied_origin_field_is_refused_and_never_dials() {
    let seeded = Seeded::new("fieldcase");
    for origin in ["cli", "console"] {
        let body = json!({ "question": "send it", "origin": origin }).to_string();
        let status = post_loopback(seeded.state(), "fieldcase", &body, &[]).await;
        assert_eq!(status, 400, "origin {origin}");
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!seeded.daemon.is_finished(), "the daemon was dialled");
    seeded.daemon.abort();
}

/// Control 2: the decision itself never names the owner for loopback or an
/// unmarked request.
#[test]
fn loopback_is_never_owner() {
    assert_eq!(ask_origin(Some(&AdmittedBy::Loopback)), None);
    assert_eq!(ask_origin(None), None);
}
