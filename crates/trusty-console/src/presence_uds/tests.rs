//! The presence page's guard, dial and page (#13963 slice 1).
//!
//! Why: the https `tailscale serve` front is a loopback request carrying the
//! MagicDNS name, and the tailnet listener is crate-private, so the cases
//! that need either live here, beside the module.
//! What: the production router behind the production loopback guard (with a
//! recorded MagicDNS name) and behind `serve_tailnet`, a fake tm on a
//! hardened temp socket that records each method it is called with, and
//! string checks on the embedded page.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener};
use tower::ServiceExt;
use trusty_secrets::ancestry::OsProcessTable;

use super::dial::{DialError, Verb};
use super::peer_uid::{PeerUid, UidOf, decide, own_euid};
use super::routes::{PAGE_HTML, dial_error_response};
use super::{CSRF_HEADER, NEEDS_HTTPS, PAGE_PATH, PresenceBridge, USER_LOGIN_HEADER};
use crate::secrets_uds::verdict::{AcceptedPeer, PeerLookup, PidResolver};
use crate::server::{AppState, build_router};
use crate::tailnet_peer::{
    OwnMagicDns, PeerIdentity, PeerResolver, TailnetPeerGate, WhoisError, guard_loopback,
    serve_tailnet,
};

const NAME: &str = "console.example.invalid";
const OWNER: &str = "owner@example.com";
const LISTEN: &str = "127.0.0.1:7788";

/// A fake tm: answers each call with `reply(method)` and records the method.
struct FakeTm {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
}

/// What the fake tm sends back for one call.
#[derive(Clone, Copy)]
enum Answer {
    /// `{"result": {"method": <method>}}`.
    Echo,
    /// An error frame with `data.exit` 1.
    Refuse,
    /// Close the connection without a reply.
    HangUp,
}

impl FakeTm {
    fn start(answer: Answer) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod dir");
        let socket = dir.path().join("trusty-mpm.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .expect("chmod socket");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if BufReader::new(read).read_line(&mut line).await.is_err() {
                    continue;
                }
                let request: Value = serde_json::from_str(&line).expect("request frame");
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                record.lock().expect("lock").push(method.clone());
                let reply = match answer {
                    Answer::Echo => {
                        json!({"jsonrpc": "2.0", "id": 1, "result": {"method": method}})
                    }
                    Answer::Refuse => json!({"jsonrpc": "2.0", "id": 1, "error": {
                        "code": -32010, "message": "no such request", "data": {"exit": 1}}}),
                    Answer::HangUp => continue,
                };
                let mut bytes = reply.to_string().into_bytes();
                bytes.push(b'\n');
                let _ = write.write_all(&bytes).await;
            }
        });
        Self {
            _dir: dir,
            socket,
            seen,
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }
}

/// A state dialling `socket`, with `owner` as the configured login, that
/// reads every client socket as owned by this test's own uid.
fn state(socket: PathBuf, owner: Option<&str>) -> AppState {
    state_uid(socket, owner, |_, _| Some(own_euid()))
}

/// [`state`], reading client socket owners with `uid_of` (#13963).
fn state_uid(socket: PathBuf, owner: Option<&str>, uid_of: UidOf) -> AppState {
    AppState::new(vec![])
        .with_presence(PresenceBridge::with_socket(socket).with_uid_of(uid_of))
        .with_assistants_plan_owner_login(owner.map(str::to_owned))
}

fn token(state: &AppState) -> String {
    state
        .presence_state()
        .bridge
        .token()
        .expect("token minted")
        .to_hex()
}

/// The router as the loopback listener serves it, with `magic` recorded.
fn loopback(state: AppState, magic: bool) -> Router {
    let dns = OwnMagicDns::default();
    if magic {
        assert!(dns.set(NAME));
    }
    guard_loopback(build_router(state), LISTEN.parse().expect("addr"), dns)
}

/// A request as the https `tailscale serve` front delivers it, naming the
/// configured login in the tailnet login header.
fn front(method: &str, path: &str, csrf: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", NAME)
        .header("origin", format!("https://{NAME}"))
        .header(USER_LOGIN_HEADER, OWNER)
        .header(CSRF_HEADER, csrf)
        .header("content-type", "application/json")
}

/// The connect info of a loopback connection, with both ends recorded.
fn connection() -> Option<PeerLookup> {
    let local = LISTEN.parse().expect("addr");
    let peer = "127.0.0.1:50000".parse().expect("addr");
    Some(PeerLookup::ready(AcceptedPeer::Unfound).with_ends(local, peer))
}

async fn send(router: Router, request: axum::http::request::Builder, body: &str) -> (u16, Value) {
    send_from(router, request, body, connection()).await
}

/// [`send`] with `lookup` as the connection's connect info; `None` sends
/// none at all.
async fn send_from(
    router: Router,
    request: axum::http::request::Builder,
    body: &str,
    lookup: Option<PeerLookup>,
) -> (u16, Value) {
    let mut request = request.body(Body::from(body.to_owned())).expect("request");
    if let Some(lookup) = lookup {
        request.extensions_mut().insert(ConnectInfo(lookup));
    }
    let resp = router.oneshot(request).await.expect("response");
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

/// Answers every peer as the host's own untagged login.
struct SameLogin;

impl PeerResolver for SameLogin {
    fn whois(&self, _ip: IpAddr) -> BoxFuture<'_, Result<PeerIdentity, WhoisError>> {
        Box::pin(async move {
            Ok(PeerIdentity {
                login: OWNER.to_owned(),
                tagged: false,
                node_name: Some(NAME.to_owned()),
            })
        })
    }
}

/// The plain-HTTP tailnet listener, the owner's own node included, is
/// refused with the https message and never dials tm.
#[tokio::test]
async fn plain_http_tailnet_listener_is_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let host_ip = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
    let gate = Arc::new(TailnetPeerGate::new(Arc::new(SameLogin), host_ip));
    tokio::spawn(serve_tailnet(
        listener,
        build_router(state),
        gate,
        std::future::pending(),
    ));
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let page = client
        .get(format!("{base}{PAGE_PATH}"))
        .header(USER_LOGIN_HEADER, OWNER)
        .send()
        .await
        .expect("page");
    assert_eq!(page.status().as_u16(), 403);
    let resp = client
        .post(format!("{base}/api/presence/status"))
        .header("origin", base.clone())
        .header(USER_LOGIN_HEADER, OWNER)
        .header(CSRF_HEADER, csrf)
        .body("{}")
        .send()
        .await
        .expect("status");
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(body["error"], NEEDS_HTTPS, "{body}");
    assert_eq!(body["approved"], false);
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
}

/// Plain loopback (`127.0.0.1:PORT`, `localhost:PORT`) is refused with the
/// https message on the page and the API, even with a MagicDNS name known;
/// with no name known the https front itself is refused.
#[tokio::test]
async fn plain_loopback_is_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    for host in [LISTEN, "localhost:7788"] {
        for (method, path) in [("GET", PAGE_PATH), ("POST", "/api/presence/status")] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("host", host)
                .header("origin", format!("http://{host}"))
                .header(USER_LOGIN_HEADER, OWNER)
                .header(CSRF_HEADER, &csrf);
            let (status, body) = send(loopback(state.clone(), true), request, "{}").await;
            assert_eq!(status, 403, "{host} {path}");
            assert_eq!(body["error"], NEEDS_HTTPS, "{host} {path}: {body}");
        }
    }
    let (status, body) = send(
        loopback(state.clone(), false),
        front("POST", "/api/presence/status", &csrf),
        "{}",
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
}

/// Another login, no login, a repeated login header and an unconfigured
/// owner are each refused before any dial.
#[tokio::test]
async fn foreign_login_is_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let owned = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&owned);
    let base = || {
        Request::builder()
            .method("POST")
            .uri("/api/presence/status")
            .header("host", NAME)
            .header("origin", format!("https://{NAME}"))
            .header(CSRF_HEADER, &csrf)
    };
    let cases = [
        base().header(USER_LOGIN_HEADER, "intruder@example.com"),
        base(),
        base()
            .header(USER_LOGIN_HEADER, OWNER)
            .header(USER_LOGIN_HEADER, OWNER),
    ];
    for request in cases {
        let (status, body) = send(loopback(owned.clone(), true), request, "{}").await;
        assert_eq!(status, 403, "{body}");
        assert_eq!(body["approved"], false);
    }
    let unowned = state(tm.socket.clone(), None);
    let csrf2 = token(&unowned);
    let (status, _) = send(
        loopback(unowned, true),
        front("POST", "/api/presence/status", &csrf2),
        "{}",
    )
    .await;
    assert_eq!(status, 403);
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
}

/// A `POST` with no `Origin`, or without the page token, is refused; the
/// page itself may be fetched without one (a navigation sends none).
#[tokio::test]
async fn missing_origin_is_refused_on_post() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    let no_origin = Request::builder()
        .method("POST")
        .uri("/api/presence/approve")
        .header("host", NAME)
        .header(USER_LOGIN_HEADER, OWNER)
        .header(CSRF_HEADER, &csrf);
    let (status, body) = send(
        loopback(state.clone(), true),
        no_origin,
        r#"{"request_id":"r"}"#,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, _) = send(
        loopback(state.clone(), true),
        front("POST", "/api/presence/approve", "0".repeat(64).as_str()),
        r#"{"request_id":"r"}"#,
    )
    .await;
    assert_eq!(status, 403, "a stale token");
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
    let page = Request::builder()
        .uri(PAGE_PATH)
        .header("host", NAME)
        .header(USER_LOGIN_HEADER, OWNER);
    let (status, _) = send(loopback(state, true), page, "").await;
    assert_eq!(status, 200);
}

/// tm absent: 503 with `approved: false`, never 200.
#[tokio::test]
async fn tm_unreachable_is_503_not_ok() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = state(dir.path().join("absent.sock"), Some(OWNER));
    let csrf = token(&state);
    for path in ["/api/presence/status", "/api/presence/verify"] {
        let (status, body) = send(
            loopback(state.clone(), true),
            front("POST", path, &csrf),
            r#"{"request_id":"r","credential_id":"c","action_hash":"h","credential":{}}"#,
        )
        .await;
        assert_eq!(status, 503, "{path}: {body}");
        assert_eq!(body["approved"], false, "{path}: {body}");
    }
}

/// Every dial failure maps to a non-2xx status with `approved: false`, and a
/// tm refusal or hang-up on `verify` does too, end to end.
#[tokio::test]
async fn dial_error_never_reads_as_approved() {
    let errors = [
        DialError::Unavailable,
        DialError::Transport,
        DialError::Refused {
            exit: None,
            message: "x".into(),
        },
        DialError::Refused {
            exit: Some(1),
            message: "x".into(),
        },
        DialError::Refused {
            exit: Some(2),
            message: "x".into(),
        },
        DialError::Refused {
            exit: Some(3),
            message: "x".into(),
        },
    ];
    for e in errors {
        let resp = dial_error_response(&e);
        assert!(
            !resp.status().is_success(),
            "{e:?} answered {}",
            resp.status()
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body["approved"], false, "{e:?}: {body}");
    }
    let verify = r#"{"request_id":"r","credential_id":"c","action_hash":"h","credential":{}}"#;
    for (answer, want) in [(Answer::Refuse, 422), (Answer::HangUp, 502)] {
        let tm = FakeTm::start(answer);
        let state = state(tm.socket.clone(), Some(OWNER));
        let csrf = token(&state);
        let (status, body) = send(
            loopback(state, true),
            front("POST", "/api/presence/verify", &csrf),
            verify,
        )
        .await;
        assert_eq!(status, want, "{body}");
        assert_eq!(body["approved"], false, "{body}");
        assert_eq!(tm.seen(), ["mpm.presence.verify"]);
    }
}

/// The page checks the secure context and the served origin before every
/// WebAuthn call, and is served with the https origin as its config.
#[tokio::test]
async fn page_refuses_off_a_secure_origin() {
    assert!(PAGE_HTML.contains("window.isSecureContext === true"));
    assert!(PAGE_HTML.contains("location.origin === config.rp_origin"));
    let calls = PAGE_HTML.matches("navigator.credentials.").count();
    assert_eq!(calls, 2, "one get, one create");
    // Each WebAuthn call sits in a function that checks the origin first.
    for call in ["navigator.credentials.get", "navigator.credentials.create"] {
        let at = PAGE_HTML.find(call).expect("call");
        let func = PAGE_HTML[..at].rfind("async function").expect("function");
        let check = PAGE_HTML[func..at].matches("if (!secureOrigin()) return refuseInsecure();");
        assert!(check.count() >= 1, "{call} is not behind the origin check");
    }
    assert!(
        PAGE_HTML.contains(NEEDS_HTTPS),
        "the page shows the refusal text"
    );

    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    let (status, body) = send(loopback(state, true), front("GET", PAGE_PATH, &csrf), "").await;
    assert_eq!(status, 200);
    let html = body.as_str().expect("html");
    assert!(
        html.contains(&format!(r#""rp_origin":"https://{NAME}""#)),
        "{html}"
    );
    assert!(!html.contains("__PRESENCE_CONFIG__"));
}

/// The page picks its renderer by the reply's `kind` field and never reads
/// the action text to choose.
#[test]
fn page_branch_follows_kind_not_action_text() {
    assert!(PAGE_HTML.contains("RENDERERS[item.kind]"));
    assert!(PAGE_HTML.contains("computer_grant(list, item)"));
    assert!(PAGE_HTML.contains("claude(list, item)"));
    assert!(PAGE_HTML.contains("unknown request kind"));
    for forbidden in [
        "action.startsWith",
        "action.includes",
        "action.match",
        "action.indexOf",
        "action.split",
        ".test(item.action",
    ] {
        assert!(
            !PAGE_HTML.contains(forbidden),
            "page branches on action text: {forbidden}"
        );
    }
}

/// Each route dials its literal tm method, once.
#[tokio::test]
async fn routes_dial_the_literal_method_names() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    let cases = [
        ("status", "mpm.presence.status"),
        ("pending", "mpm.presence.pending"),
        ("enrol/begin", "mpm.presence.register.start"),
        ("enrol/finish", "mpm.presence.register.finish"),
        ("approve", "mpm.presence.approve"),
        ("verify", "mpm.presence.verify"),
    ];
    for (route, method) in cases {
        let path = format!("/api/presence/{route}");
        let (status, body) = send(
            loopback(state.clone(), true),
            front("POST", &path, &csrf),
            "{}",
        )
        .await;
        assert_eq!(status, 200, "{route}: {body}");
        assert_eq!(body["method"], method, "{route}");
    }
    let want: Vec<&str> = cases.iter().map(|(_, m)| *m).collect();
    assert_eq!(tm.seen(), want);
    assert_eq!(Verb::Verify.method(), "mpm.presence.verify");
}

/// The broker's verbs and any other path are 404 and never dial.
#[tokio::test]
async fn unknown_presence_paths_never_dial() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    for path in [
        "/api/presence/computer/take",
        "/api/presence/computer.take",
        "/api/presence/computer/request",
        "/api/presence",
        "/tools/presence/x.js",
    ] {
        let method = if path.starts_with("/tools") {
            "GET"
        } else {
            "POST"
        };
        let (status, _) = send(
            loopback(state.clone(), true),
            front(method, path, &csrf),
            "{}",
        )
        .await;
        assert_eq!(status, 404, "{path}");
    }
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
}

/// The wrong method is refused: `POST` on the page, `GET` on a verb.
#[tokio::test]
async fn wrong_methods_are_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state(tm.socket.clone(), Some(OWNER));
    let csrf = token(&state);
    for (method, path) in [("POST", PAGE_PATH), ("GET", "/api/presence/status")] {
        let (status, _) = send(
            loopback(state.clone(), true),
            front(method, path, &csrf),
            "{}",
        )
        .await;
        assert_eq!(status, 405, "{method} {path}");
    }
    let (status, _) = send(
        loopback(state, true),
        front("OPTIONS", "/api/presence/status", &csrf),
        "",
    )
    .await;
    assert_eq!(status, 403);
    assert!(tm.seen().is_empty());
}

/// A uid that is neither this test's nor root's.
const FOREIGN_UID: u32 = 4242;

/// #13963: a client socket of another uid (neither this user nor root),
/// with every serve header valid (Host, Origin, login header, CSRF token),
/// is refused with the uid named, before any dial. The foreign uid is
/// injected: no reliable non-root socket of another uid exists on a test
/// host.
#[tokio::test]
async fn a_foreign_uid_peer_with_valid_serve_headers_is_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let foreign = state_uid(tm.socket.clone(), Some(OWNER), |_, _| Some(FOREIGN_UID));
    let csrf = token(&foreign);
    assert_ne!(own_euid(), FOREIGN_UID);
    for path in ["/api/presence/pending", "/api/presence/approve", PAGE_PATH] {
        let method = if path == PAGE_PATH { "GET" } else { "POST" };
        let (status, body) = send(
            loopback(foreign.clone(), true),
            front(method, path, &csrf),
            r#"{"request_id":"r"}"#,
        )
        .await;
        assert_eq!(status, 403, "{path}: {body}");
        assert_eq!(
            body["error"], "peer uid 4242 is not this console's user or root",
            "{path}"
        );
    }
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
    // The same headers from this process's own uid are served.
    let own = state(tm.socket.clone(), Some(OWNER));
    let own_csrf = token(&own);
    let (status, _) = send(
        loopback(own, true),
        front("POST", "/api/presence/pending", &own_csrf),
        "{}",
    )
    .await;
    assert_eq!(status, 200);
}

/// A reader that answers after the 2 s verdict bound.
fn slow_uid(_: SocketAddr, _: SocketAddr) -> Option<u32> {
    std::thread::sleep(std::time::Duration::from_millis(2_500));
    Some(own_euid())
}

/// #13963: an owner that cannot be read refuses the request before any
/// dial: no matching socket, a connection with no recorded ends, no connect
/// info at all, and a lookup slower than the bound.
#[tokio::test]
async fn an_unreadable_peer_is_refused() {
    let tm = FakeTm::start(Answer::Echo);
    let none = state_uid(tm.socket.clone(), Some(OWNER), |_, _| None);
    let own = state(tm.socket.clone(), Some(OWNER));
    let slow = state_uid(tm.socket.clone(), Some(OWNER), slow_uid);
    let no_ends = Some(PeerLookup::ready(AcceptedPeer::Unfound));
    let cases = [
        ("no socket", none, connection()),
        ("no ends", own.clone(), no_ends),
        ("no connect info", own, None),
        ("slower than the bound", slow, connection()),
    ];
    for (case, state, lookup) in cases {
        let csrf = token(&state);
        let (status, body) = send_from(
            loopback(state, true),
            front("POST", "/api/presence/pending", &csrf),
            "{}",
            lookup,
        )
        .await;
        assert_eq!(status, 403, "{case}: {body}");
        assert_eq!(body["error"], "peer uid unreadable", "{case}");
        assert_eq!(body["approved"], false, "{case}");
    }
    assert!(tm.seen().is_empty(), "tm was dialled: {:?}", tm.seen());
}

/// The client end of [`connection`].
const CLIENT: &str = "127.0.0.1:50000";

/// A uid reader that answers this uid only for the (console, client) order
/// and a foreign uid for the swapped order, so a swap anywhere in the wiring
/// is refused.
fn ordered_uid(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    let console: SocketAddr = LISTEN.parse().expect("addr");
    let client: SocketAddr = CLIENT.parse().expect("addr");
    if (local, peer) == (console, client) {
        Some(own_euid())
    } else if (local, peer) == (client, console) {
        Some(FOREIGN_UID)
    } else {
        None
    }
}

/// A pid resolver that finds nothing; the presence routes never read pids.
struct NoPid;

impl PidResolver for NoPid {
    fn pid_of(&self, _local: SocketAddr, _peer: SocketAddr) -> Option<u32> {
        None
    }
}

/// #13963 (critic MEDIUM): the ends recorded by `PeerLookup::start` reach
/// the uid reader as (console, client) through the full guard. The reader
/// names a foreign uid for the swapped pair, so a swap in `start` or in
/// `peer_uid` turns this 403.
#[tokio::test]
async fn the_accepted_ends_reach_the_uid_reader_in_order() {
    let tm = FakeTm::start(Answer::Echo);
    let state = state_uid(tm.socket.clone(), Some(OWNER), ordered_uid);
    let csrf = token(&state);
    let lookup = PeerLookup::start(
        NoPid,
        Arc::new(OsProcessTable),
        LISTEN.parse().expect("addr"),
        CLIENT.parse().expect("addr"),
    );
    let (status, body) = send_from(
        loopback(state, true),
        front("POST", "/api/presence/pending", &csrf),
        "{}",
        Some(lookup),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(tm.seen(), ["mpm.presence.pending"]);
}

/// The client behind `tailscale serve` is tailscaled, which runs as root: a
/// root client socket with valid serve headers is served (injected uid 0).
#[tokio::test]
async fn a_root_peer_with_valid_serve_headers_is_admitted() {
    let tm = FakeTm::start(Answer::Echo);
    let root = state_uid(tm.socket.clone(), Some(OWNER), |_, _| Some(0));
    let csrf = token(&root);
    let (status, body) = send(
        loopback(root.clone(), true),
        front("POST", "/api/presence/pending", &csrf),
        "{}",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, _) = send(loopback(root, true), front("GET", PAGE_PATH, &csrf), "").await;
    assert_eq!(status, 200);
    assert_eq!(tm.seen(), ["mpm.presence.pending"]);
}

/// Order proof: a foreign uid that also names a wrong login gets the uid
/// refusal, never the login one, so it learns nothing about the login.
#[tokio::test]
async fn a_foreign_uid_with_a_wrong_login_gets_the_uid_refusal() {
    let tm = FakeTm::start(Answer::Echo);
    let foreign = state_uid(tm.socket.clone(), Some(OWNER), |_, _| Some(FOREIGN_UID));
    let csrf = token(&foreign);
    let request = Request::builder()
        .method("POST")
        .uri("/api/presence/pending")
        .header("host", NAME)
        .header("origin", format!("https://{NAME}"))
        .header(USER_LOGIN_HEADER, "intruder@example.com")
        .header(CSRF_HEADER, &csrf);
    let (status, body) = send(loopback(foreign, true), request, "{}").await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        body["error"],
        "peer uid 4242 is not this console's user or root"
    );
    assert!(tm.seen().is_empty());
}

/// The uid decision: this uid and root are admitted, any other uid is
/// foreign, and no uid is unreadable.
#[test]
fn the_uid_decision_admits_only_this_uid_or_root() {
    assert_eq!(decide(Some(501), 501), PeerUid::Admitted, "own");
    assert_eq!(decide(Some(0), 501), PeerUid::Admitted, "root");
    assert_eq!(decide(Some(502), 501), PeerUid::Foreign(502), "other");
    assert_eq!(decide(None, 501), PeerUid::Unreadable, "none");
}
