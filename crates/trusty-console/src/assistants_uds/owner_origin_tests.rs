//! Which asks reach the ask daemon as the owner's (#12453, #13070).
//!
//! What: the production loopback guard and tailnet gate in front of the real
//! router, and a fake ask daemon that records the request line it read, so
//! each case asserts on the `origin` the daemon actually received. The pure
//! decision, arm by arm, is in `owner_token_tests.rs`. #13193: the cases also
//! assert the `owner` flag the console reply carries. #13140: every non-owner
//! ask reaches the daemon as `origin: "chat"`, set by the console alone.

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

use super::owner_config::{OWNER_TOKEN_HEADER, OwnerConfig};
use crate::server::{AppState, build_router, guard_loopback_listener};
use crate::tailnet_peer::{PeerIdentity, PeerResolver, TailnetPeerGate, WhoisError, serve_tailnet};
use crate::test_log_capture::{capture_logs, logged};

const OWNER: &str = "owner@example.com";
const OTHER: &str = "other@example.com";
const HOST_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
/// A test-only token: one letter repeated 64 times, never a real secret.
pub(super) const TOKEN: &str = "tttttttttttttttttttttttttttttttttttttttttttttttttttttttttttttttt";

/// A `0600` owner token file holding [`TOKEN`] and the owner config naming it.
pub(super) struct TokenFile {
    _dir: tempfile::TempDir,
    pub(super) path: PathBuf,
}

impl TokenFile {
    pub(super) fn new(mode: u32) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("owner-token");
        std::fs::write(&path, format!("{TOKEN}\n")).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        Self { _dir: dir, path }
    }

    pub(super) fn owner(&self) -> OwnerConfig {
        OwnerConfig {
            login: OWNER.to_owned(),
            token_file: self.path.clone(),
        }
    }
}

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
/// answers `login`, and POST one ask for `id` with `token` as the owner token
/// header when given; the status and the reply body.
async fn post_tailnet(
    state: AppState,
    id: &str,
    login: &'static str,
    token: Option<&str>,
) -> (u16, Value) {
    post_tailnet_body(state, id, login, token, json!({ "question": "send it" })).await
}

/// [`post_tailnet`] with `body` as the ask body (#13140).
async fn post_tailnet_body(
    state: AppState,
    id: &str,
    login: &'static str,
    token: Option<&str>,
    body: Value,
) -> (u16, Value) {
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
    let mut req = reqwest::Client::new()
        .post(format!("{base}/api/console/assistants/{id}/ask"))
        .header("origin", base.clone())
        .json(&body);
    if let Some(token) = token {
        req = req.header(OWNER_TOKEN_HEADER, token);
    }
    let resp = req.send().await.expect("ask");
    let status = resp.status().as_u16();
    (status, resp.json().await.expect("reply is JSON"))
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
/// listener's own Host and Origin plus `extra` headers; the status and the
/// reply body.
async fn post_loopback(
    state: AppState,
    id: &str,
    body: &str,
    extra: &[(&str, &str)],
) -> (u16, Value) {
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
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).expect("reply is JSON"),
    )
}

/// The headers a `tailscale serve` front end, or a client forging one, adds,
/// plus the valid owner token (#13070: loopback is never owner, token or not).
const FORGED_OWNER_HEADERS: &[(&str, &str)] = &[
    ("tailscale-user-login", OWNER),
    ("tailscale-user-name", "Owner"),
    ("x-forwarded-for", "198.51.100.2"),
    ("x-ta-origin", "cli"),
    ("origin-channel", "cli"),
    (OWNER_TOKEN_HEADER, TOKEN),
];

/// Control 2 (test c): a loopback ask — the `tailscale serve` path — reaches
/// the daemon as `chat` (#13140), never `cli`, whatever owner headers it
/// carries, the valid owner token included, with the owner fully configured.
#[tokio::test]
async fn a_loopback_ask_with_forged_owner_headers_is_not_owner() {
    let seeded = Seeded::new("loopcase");
    let file = TokenFile::new(0o600);
    let state = seeded.state().with_assistants_owner(Some(file.owner()));
    let body = json!({ "question": "send it" }).to_string();
    let (status, reply) = post_loopback(state, "loopcase", &body, FORGED_OWNER_HEADERS).await;
    assert_eq!(status, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "chat", "loopback forwarded {seen}");
    // #13193: the reply says the ask ran without the owner's write tools.
    assert_eq!(reply["owner"], false, "{reply}");
}

/// Control 2 (test c): a client-supplied `origin` body field is refused
/// before any dial, so it can never reach the daemon.
#[tokio::test]
async fn a_client_supplied_origin_field_is_refused_and_never_dials() {
    let seeded = Seeded::new("fieldcase");
    let file = TokenFile::new(0o600);
    for origin in ["cli", "console"] {
        let state = seeded.state().with_assistants_owner(Some(file.owner()));
        let body = json!({ "question": "send it", "origin": origin }).to_string();
        let (status, _) = post_loopback(state, "fieldcase", &body, &[]).await;
        assert_eq!(status, 400, "origin {origin}");
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!seeded.daemon.is_finished(), "the daemon was dialled");
    seeded.daemon.abort();
}

/// Control 1 (test a) plus #13070: the configured owner login, admitted by
/// the tailnet gate and carrying the owner token, reaches the daemon as
/// `origin: "cli"`.
#[tokio::test]
async fn the_owner_on_the_tailnet_with_the_token_is_forwarded_as_owner() {
    let seeded = Seeded::new("ownercase");
    let file = TokenFile::new(0o600);
    let state = seeded.state().with_assistants_owner(Some(file.owner()));
    let (status, reply) = post_tailnet(state, "ownercase", OWNER, Some(TOKEN)).await;
    assert_eq!(status, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "cli", "{seen}");
    // #13193: the reply says the ask ran as the owner's.
    assert_eq!(reply["owner"], true, "{reply}");
}

/// #13070: the owner's own login on the tailnet with no token header — any
/// local process dialing the tailnet address — is not the owner's; it goes
/// as `chat` (#13140).
#[tokio::test]
async fn the_owner_login_without_the_token_is_not_owner() {
    let seeded = Seeded::new("notokencase");
    let file = TokenFile::new(0o600);
    let state = seeded.state().with_assistants_owner(Some(file.owner()));
    let (status, reply) = post_tailnet(state, "notokencase", OWNER, None).await;
    assert_eq!(status, 200);
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "chat", "no token forwarded {seen}");
    // #13193: the tailnet without the token is non-owner in the reply too.
    assert_eq!(reply["owner"], false, "{reply}");
}

/// Control 1 (test b): a tailnet login other than the configured owner's is
/// admitted by the gate but reaches the daemon as `chat` (#13140), even with
/// the valid token.
#[tokio::test]
async fn another_tailnet_login_is_not_owner() {
    let seeded = Seeded::new("othercase");
    let file = TokenFile::new(0o600);
    let state = seeded.state().with_assistants_owner(Some(file.owner()));
    assert_eq!(
        post_tailnet(state, "othercase", OTHER, Some(TOKEN)).await.0,
        200
    );
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "chat", "another login forwarded {seen}");
}

/// Control 1 (test d): with no owner config, even the host's own login on the
/// tailnet with the token is not the owner's; it goes as `chat` (#13140).
#[tokio::test]
async fn no_owner_config_marks_nothing() {
    let seeded = Seeded::new("unsetcase");
    let state = seeded.state().with_assistants_owner(None);
    assert_eq!(
        post_tailnet(state, "unsetcase", OWNER, Some(TOKEN)).await.0,
        200
    );
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "chat", "unset forwarded {seen}");
}

/// #13140 AC1: a plain loopback ask with no owner configured reaches the
/// daemon as `origin: "chat"`, and the reply says it is not the owner's.
#[tokio::test]
async fn a_non_owner_ask_is_forwarded_with_origin_chat() {
    let seeded = Seeded::new("chatcase");
    let body = json!({ "question": "hello" }).to_string();
    let (status, reply) = post_loopback(seeded.state(), "chatcase", &body, &[]).await;
    assert_eq!(status, 200, "{reply}");
    let seen = seeded.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "chat", "{seen}");
    assert_eq!(reply["owner"], false, "{reply}");
}

/// #13140: a client can name neither origin. An `origin` body field, `chat`
/// or `cli`, is refused before any dial, `client_surface` beside it or not;
/// and `client_surface` alone never moves the origin the console sets, for
/// a non-owner (`chat`) or for the owner (`cli`).
#[tokio::test]
async fn a_client_origin_or_surface_never_sets_the_forwarded_origin() {
    let refused = Seeded::new("forgecase");
    let file = TokenFile::new(0o600);
    for origin in ["chat", "cli"] {
        let state = refused.state().with_assistants_owner(Some(file.owner()));
        let body = json!({ "question": "send it", "origin": origin, "client_surface": "chat" })
            .to_string();
        let (status, _) = post_loopback(state, "forgecase", &body, &[]).await;
        assert_eq!(status, 400, "origin {origin}");
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!refused.daemon.is_finished(), "the daemon was dialled");
    refused.daemon.abort();

    let stranger = Seeded::new("surfacecase");
    let body = json!({ "question": "send it", "client_surface": "cli" }).to_string();
    let (status, reply) = post_loopback(stranger.state(), "surfacecase", &body, &[]).await;
    assert_eq!(status, 200, "{reply}");
    let seen = stranger.daemon.await.expect("daemon task");
    assert_eq!(
        (seen["origin"].clone(), seen["client_surface"].clone()),
        (json!("chat"), json!("cli")),
        "{seen}"
    );
    assert_eq!(reply["owner"], false, "{reply}");

    let owner = Seeded::new("ownersurface");
    let state = owner.state().with_assistants_owner(Some(file.owner()));
    let body = json!({ "question": "send it", "client_surface": "chat" });
    let (status, reply) = post_tailnet_body(state, "ownersurface", OWNER, Some(TOKEN), body).await;
    assert_eq!(status, 200, "{reply}");
    let seen = owner.daemon.await.expect("daemon task");
    assert_eq!(seen["origin"], "cli", "{seen}");
    assert_eq!(reply["owner"], true, "{reply}");
}

/// #13140: the per-ask log line's `owner` flag is `false` for a `chat` ask
/// and `true` only for the owner's `cli` ask.
#[tokio::test]
async fn the_ask_log_line_marks_only_the_owner_ask_as_owner() {
    capture_logs();
    let chat = Seeded::new("chatlogcase");
    let body = json!({ "question": "hello" }).to_string();
    assert_eq!(
        post_loopback(chat.state(), "chatlogcase", &body, &[])
            .await
            .0,
        200
    );
    assert_eq!(chat.daemon.await.expect("daemon task")["origin"], "chat");

    let owner = Seeded::new("ownerlogcase");
    let file = TokenFile::new(0o600);
    let state = owner.state().with_assistants_owner(Some(file.owner()));
    assert_eq!(
        post_tailnet(state, "ownerlogcase", OWNER, Some(TOKEN))
            .await
            .0,
        200
    );
    assert_eq!(owner.daemon.await.expect("daemon task")["origin"], "cli");

    let logs = logged();
    for (instance, flag) in [
        ("chatlogcase", "owner=false"),
        ("ownerlogcase", "owner=true"),
    ] {
        let line = logs
            .lines()
            .find(|l| {
                l.contains("assistants: ask") && l.contains(&format!("instance=\"{instance}\""))
            })
            .unwrap_or_else(|| panic!("no ask line for {instance} in:\n{logs}"));
        assert!(line.contains(flag), "`{flag}` missing from: {line}");
    }
}
