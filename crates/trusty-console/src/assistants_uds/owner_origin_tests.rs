//! Which asks reach the ask daemon as the owner's (#12453).
//!
//! What: the production loopback guard and tailnet gate in front of the real
//! router, and a fake ask daemon that records the request line it read, so
//! each case asserts on the `origin` the daemon actually received.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinHandle;
use tower::ServiceExt;

use super::AskOrigin;
use super::owner_origin::{ask_origin, owner_login_from};
use crate::server::{AppState, build_router, guard_loopback_listener};
use crate::tailnet_peer::{
    AdmittedBy, PeerIdentity, PeerResolver, TailnetPeerGate, WhoisError, serve_tailnet,
};

const OWNER: &str = "owner@example.com";
const OTHER: &str = "other@example.com";
const HOST_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));

/// Answers the host and every peer as one untagged `login`, so the tailnet
/// gate admits the peer and records that login.
struct OneLogin(&'static str);

impl PeerResolver for OneLogin {
    fn whois(&self, _ip: IpAddr) -> BoxFuture<'_, Result<PeerIdentity, WhoisError>> {
        let login = self.0.to_owned();
        Box::pin(async move {
            Ok(PeerIdentity {
                login,
                tagged: false,
                node_name: Some("node.example.test".to_owned()),
            })
        })
    }
}

/// Serve `state`'s router through the production tailnet gate, whose whois
/// answers `login`, and POST one ask for `id`; the status.
async fn post_tailnet(state: AppState, id: &str, login: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let gate = Arc::new(TailnetPeerGate::new(Arc::new(OneLogin(login)), HOST_IP));
    tokio::spawn(serve_tailnet(
        listener,
        build_router(state),
        gate,
        std::future::pending(),
    ));
    let base = format!("http://{addr}");
    reqwest::Client::new()
        .post(format!("{base}/api/console/assistants/{id}/ask"))
        .header("origin", base.clone())
        .json(&json!({ "question": "send it" }))
        .send()
        .await
        .expect("ask")
        .status()
        .as_u16()
}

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
    ("x-forwarded-for", "198.51.100.2"),
    ("x-ta-origin", "cli"),
    ("origin-channel", "cli"),
];

/// Control 2 (test c): a loopback ask — the `tailscale serve` path — reaches
/// the daemon with no `origin`, whatever owner headers it carries, even with
/// the owner login configured.
#[tokio::test]
async fn a_loopback_ask_with_forged_owner_headers_is_not_owner() {
    let seeded = Seeded::new("loopcase");
    let state = seeded
        .state()
        .with_assistants_owner_login(Some(OWNER.into()));
    let body = json!({ "question": "send it" }).to_string();
    let status = post_loopback(state, "loopcase", &body, FORGED_OWNER_HEADERS).await;
    assert_eq!(status, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert!(seen.get("origin").is_none(), "loopback forwarded {seen}");
}

/// Control 2 (test c): a client-supplied `origin` body field is refused
/// before any dial, so it can never reach the daemon.
#[tokio::test]
async fn a_client_supplied_origin_field_is_refused_and_never_dials() {
    let seeded = Seeded::new("fieldcase");
    for origin in ["cli", "console"] {
        let state = seeded
            .state()
            .with_assistants_owner_login(Some(OWNER.into()));
        let body = json!({ "question": "send it", "origin": origin }).to_string();
        let status = post_loopback(state, "fieldcase", &body, &[]).await;
        assert_eq!(status, 400, "origin {origin}");
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!seeded.daemon.is_finished(), "the daemon was dialled");
    seeded.daemon.abort();
}

/// Control 1 (test a): the configured owner login, admitted by the tailnet
/// gate, reaches the daemon as `origin: "cli"`.
#[tokio::test]
async fn the_owner_login_on_the_tailnet_is_forwarded_as_owner() {
    let seeded = Seeded::new("ownercase");
    let state = seeded
        .state()
        .with_assistants_owner_login(Some(OWNER.into()));
    assert_eq!(post_tailnet(state, "ownercase", OWNER).await, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "cli", "{seen}");
}

/// Control 1 (test b): a tailnet login other than the configured owner's is
/// admitted by the gate but reaches the daemon with no `origin`.
#[tokio::test]
async fn another_tailnet_login_is_not_owner() {
    let seeded = Seeded::new("othercase");
    let state = seeded
        .state()
        .with_assistants_owner_login(Some(OWNER.into()));
    assert_eq!(post_tailnet(state, "othercase", OTHER).await, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert!(
        seen.get("origin").is_none(),
        "another login forwarded {seen}"
    );
}

/// Control 1 (test d): with the owner login unset or blank, even the host's
/// own login on the tailnet is not the owner's.
#[tokio::test]
async fn an_unset_or_blank_owner_login_marks_nothing() {
    assert_eq!(owner_login_from(None), None);
    assert_eq!(owner_login_from(Some("  ")), None);
    assert_eq!(owner_login_from(Some(" a@b ")).as_deref(), Some("a@b"));
    for configured in [None, Some(String::new()), Some("   ".to_owned())] {
        let seeded = Seeded::new("unsetcase");
        let state = seeded
            .state()
            .with_assistants_owner_login(configured.clone());
        assert_eq!(post_tailnet(state, "unsetcase", OWNER).await, 200);
        let seen = seeded.daemon.await.expect("daemon task");
        assert!(
            seen.get("origin").is_none(),
            "{configured:?} forwarded {seen}"
        );
    }
}

/// The decision on its own: only an untagged tailnet identity whose login is
/// the configured owner's is the owner.
#[test]
fn the_decision_table() {
    let peer: SocketAddr = "198.51.100.2:5555".parse().expect("addr");
    let tailnet = |login: &str, tagged: bool| AdmittedBy::Tailnet {
        peer,
        identity: Some(PeerIdentity {
            login: login.to_owned(),
            tagged,
            node_name: None,
        }),
    };
    let no_identity = AdmittedBy::Tailnet {
        peer,
        identity: None,
    };
    let owner = Some(OWNER);
    assert_eq!(
        ask_origin(Some(&tailnet(OWNER, false)), owner),
        Some(AskOrigin::Cli)
    );
    for (admitted, login) in [
        (Some(&tailnet(OWNER, true)), owner),
        (Some(&tailnet(OTHER, false)), owner),
        (Some(&no_identity), owner),
        (Some(&tailnet(OWNER, false)), None),
        (Some(&tailnet(OWNER, false)), Some("")),
        (Some(&tailnet("", false)), Some("")),
        (Some(&AdmittedBy::Loopback), owner),
        (None, owner),
    ] {
        assert_eq!(ask_origin(admitted, login), None, "{admitted:?} {login:?}");
    }
}
