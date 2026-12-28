//! The plan writes on the tailnet listener (#13133).
//!
//! What: the production `serve_tailnet` and its peer gate in front of the
//! real router, with a scripted whois as in `owner_origin_tests.rs`, and a
//! fake `ta` that records every call, as in `tests/assistants_plans.rs`. "The
//! store is unchanged" means `ta` ran no write verb. The loopback rules stay
//! in `tests/assistants_plans.rs`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{Next, from_fn};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::owner_config::{OwnerConfig, OwnerSettings};
use crate::server::{AppState, build_router};
use crate::tailnet_peer::{
    AdmittedBy, PeerIdentity, PeerResolver, TailnetPeerGate, WhoisError, serve_tailnet,
};

pub(super) const OWNER: &str = "owner@example.com";
pub(super) const OTHER: &str = "other@example.com";
const HOST_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
const PLANS: &str = "/api/console/assistants/izzie/plans";
const PLAN_ID: &str = "a1b2c3d4e5f6";

/// The fake `ta`, written once before any case spawns it (`ETXTBSY`).
fn fake_ta() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("ta");
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             d=\"$TA_ASSISTANTS_DIR/.fake-ta\"\n\
             n=$(ls \"$d/calls\" | wc -l | tr -d ' ')\n\
             printf '%s\\0' \"$@\" > \"$d/calls/$n\"\n\
             if [ -f \"$d/respond.sh\" ]; then . \"$d/respond.sh\"; exit; fi\n\
             case \"$2\" in\n list) printf '%s' \"$(cat \"$d/list.json\")\" ;;\n \
             *) printf '%s' \"$(cat \"$d/one.json\")\" ;;\nesac\n",
        )
        .expect("write fake ta");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, bin)
    })
    .1
}

/// One case: an assistants root holding `izzie` with one plan.
pub(super) struct Case {
    _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
}

impl Case {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("assistants");
        std::fs::create_dir_all(root.join("izzie")).expect("mkdir");
        std::fs::write(root.join("izzie/instructions.md"), "be helpful\n").expect("write");
        let fake = root.join(".fake-ta");
        std::fs::create_dir_all(fake.join("calls")).expect("mkdir");
        let plan = json!({"id": PLAN_ID, "assistant": "izzie", "state": "active"});
        let list = json!({ "plans": [plan.clone()] });
        std::fs::write(fake.join("list.json"), list.to_string()).expect("write");
        std::fs::write(fake.join("one.json"), plan.to_string()).expect("write");
        Self { _dir: dir, root }
    }

    /// The state, with `owner` as the configured owner login.
    fn base(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_ta_bin(fake_ta().to_path_buf())
    }

    /// The state, with `owner` as the configured owner login and token file.
    pub(super) fn state(&self, owner: Option<&str>) -> AppState {
        self.base().with_owner_settings(OwnerSettings {
            ask: owner.map(|login| OwnerConfig {
                login: login.to_owned(),
                token_file: self.root.join("no-token-needed"),
            }),
            plan_login: owner.map(str::to_owned),
        })
    }

    /// The state as startup builds it from a `config.yaml` naming only the
    /// owner login: no token file.
    fn login_only_state(&self) -> AppState {
        let config = self.root.with_file_name("config.yaml");
        std::fs::write(&config, format!("assistants:\n  owner_login: {OWNER}\n")).expect("write");
        self.base()
            .with_owner_settings(OwnerConfig::load_settings_at(&config, None, None, None))
    }

    /// The verb (`list`, `add`, `pause`, …) of every `ta` call, in order.
    pub(super) fn verbs(&self) -> Vec<String> {
        let dir = self.root.join(".fake-ta/calls");
        let mut calls: Vec<(usize, String)> = std::fs::read_dir(&dir)
            .expect("read calls")
            .map(|e| {
                let path = e.expect("entry").path();
                let n = path.file_name().and_then(|n| n.to_str()).expect("name");
                let raw = std::fs::read(&path).expect("read call");
                let verb = raw.split(|b| *b == 0).nth(1).expect("a verb");
                (
                    n.parse().expect("number"),
                    String::from_utf8_lossy(verb).into_owned(),
                )
            })
            .collect();
        calls.sort();
        calls.into_iter().map(|(_, verb)| verb).collect()
    }

    /// Whether `ta` ran any verb other than `list`.
    fn wrote(&self) -> bool {
        self.verbs().iter().any(|v| v != "list")
    }
}

/// Answers the host and every peer as one untagged `login`, or fails.
pub(super) struct Whois(pub(super) Option<&'static str>);

impl PeerResolver for Whois {
    fn whois(&self, _ip: IpAddr) -> BoxFuture<'_, Result<PeerIdentity, WhoisError>> {
        let login = self.0;
        Box::pin(async move {
            login
                .map(|login| PeerIdentity {
                    login: login.to_owned(),
                    tagged: false,
                    node_name: Some("node.example.test".to_owned()),
                })
                .ok_or(WhoisError::NoLogin)
        })
    }
}

/// Serve `state` through the production tailnet gate with `whois`; the base URL.
pub(super) async fn spawn_tailnet(state: AppState, whois: Whois) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let gate = Arc::new(TailnetPeerGate::new(Arc::new(whois), HOST_IP));
    tokio::spawn(serve_tailnet(
        listener,
        build_router(state),
        gate,
        std::future::pending(),
    ));
    format!("http://{addr}")
}

/// The five plan writes: method, path, body.
fn writes() -> [(&'static str, String, Option<String>); 5] {
    let create = json!({"instruction": "x", "tz": "UTC", "rule": {"kind": "hourly"}});
    [
        ("POST", PLANS.to_owned(), Some(create.to_string())),
        ("POST", format!("{PLANS}/{PLAN_ID}/pause"), None),
        ("POST", format!("{PLANS}/{PLAN_ID}/resume"), None),
        (
            "POST",
            format!("{PLANS}/{PLAN_ID}/edit"),
            Some(json!({"selection": ["INBOX"]}).to_string()),
        ),
        ("DELETE", format!("{PLANS}/{PLAN_ID}"), None),
    ]
}

/// `method base+path` with `body`, and `origin` when given; the status.
async fn send(base: &str, method: &str, path: &str, body: Option<&str>, origin: bool) -> u16 {
    let mut req = reqwest::Client::new()
        .request(method.parse().expect("method"), format!("{base}{path}"))
        .header("content-type", "application/json");
    if origin {
        req = req.header("origin", base);
    }
    if let Some(body) = body {
        req = req.body(body.to_owned());
    }
    req.send().await.expect("send").status().as_u16()
}

/// Criterion 1: the configured owner's login on the tailnet listener creates,
/// pauses, resumes and deletes a plan with no `Origin` (a non-browser
/// client), and with the listener's own `Origin` (the Scheduled Tasks page).
#[tokio::test]
async fn the_tailnet_owner_creates_updates_and_deletes_without_an_origin() {
    for origin in [false, true] {
        let case = Case::new();
        let base = spawn_tailnet(case.state(Some(OWNER)), Whois(Some(OWNER))).await;
        for (method, path, body) in writes() {
            let status = send(&base, method, &path, body.as_deref(), origin).await;
            assert!(
                (200..300).contains(&status),
                "{method} {path} (origin {origin}) was {status}"
            );
        }
        let verbs = case.verbs();
        for verb in ["add", "pause", "resume", "edit", "delete"] {
            assert!(verbs.iter().any(|v| v == verb), "no `{verb}` in {verbs:?}");
        }
    }
}

/// #13133 fix round: a `config.yaml` with the owner login and no token file
/// admits the owner's tailnet plan writes and still refuses another login.
#[tokio::test]
async fn the_owner_login_alone_admits_tailnet_plan_writes() {
    for login in [OWNER, OTHER] {
        let case = Case::new();
        let base = spawn_tailnet(case.login_only_state(), Whois(Some(login))).await;
        for (method, path, body) in writes() {
            let status = send(&base, method, &path, body.as_deref(), false).await;
            if login == OWNER {
                assert!((200..300).contains(&status), "{method} {path} was {status}");
            } else {
                assert_eq!(status, 403, "{method} {path} as {login}");
            }
        }
        assert_eq!(case.wrote(), login == OWNER, "{login}: {:?}", case.verbs());
    }
}

/// Criterion 2: another login, or no configured owner, is `403` on every
/// write even with the listener's own `Origin`, and `ta` writes nothing.
/// #12800: the plan list takes the same owner rule.
#[tokio::test]
async fn another_tailnet_login_is_403_and_writes_nothing() {
    for (login, owner) in [(OTHER, Some(OWNER)), (OWNER, None)] {
        let case = Case::new();
        let base = spawn_tailnet(case.state(owner), Whois(Some(login))).await;
        for (method, path, body) in writes() {
            let status = send(&base, method, &path, body.as_deref(), true).await;
            assert_eq!(status, 403, "{method} {path} as {login}, owner {owner:?}");
        }
        assert!(!case.wrote(), "a refused write ran ta: {:?}", case.verbs());
        assert_eq!(send(&base, "GET", PLANS, None, true).await, 403);
    }
}

/// Criterion 2: a failed whois, a whois with an empty login, and a tailnet
/// mark with no identity are each `403`, and `ta` writes nothing. No whois
/// failure falls through to the `Origin` rule.
#[tokio::test]
async fn a_plan_write_without_a_whois_identity_is_403_and_writes_nothing() {
    for whois in [Whois(None), Whois(Some(""))] {
        let case = Case::new();
        let base = spawn_tailnet(case.state(Some(OWNER)), whois).await;
        for (method, path, body) in writes() {
            assert_eq!(send(&base, method, &path, body.as_deref(), true).await, 403);
        }
        assert!(!case.wrote(), "a refused write ran ta: {:?}", case.verbs());
    }
    // The gate admitted the peer but holds no whois result for it.
    let case = Case::new();
    let peer: SocketAddr = "192.0.2.9:5555".parse().expect("addr");
    let router = build_router(case.state(Some(OWNER))).layer(from_fn(
        move |mut req: Request, next: Next| async move {
            req.extensions_mut().insert(AdmittedBy::Tailnet {
                peer,
                identity: None,
            });
            next.run(req).await
        },
    ));
    for (method, path, body) in writes() {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(&path)
            .header("origin", "http://127.0.0.1:7788")
            .header("content-type", "application/json")
            .body(Body::from(body.unwrap_or_default()))
            .expect("request");
        let resp = router.clone().oneshot(req).await.expect("response");
        assert_eq!(resp.status().as_u16(), 403, "{method} {path}");
    }
    assert!(!case.wrote(), "a refused write ran ta: {:?}", case.verbs());
}

/// Criterion 4: the relaxation is plan writes only. The ask POST, guarded
/// since #11748 and given its owner rule by #13070, still refuses the tailnet
/// owner's login when the `Origin` is missing.
#[tokio::test]
async fn the_tailnet_owner_still_needs_an_origin_to_ask() {
    let case = Case::new();
    let base = spawn_tailnet(case.state(Some(OWNER)), Whois(Some(OWNER))).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/console/assistants/izzie/ask"))
        .json(&json!({ "question": "hello" }))
        .send()
        .await
        .expect("ask");
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body["error"],
        "a write needs the console's own Origin header"
    );
}

/// #14069: an owner project write on the tailnet from another login, or with
/// no configured owner, is `403` even with the listener's own `Origin`, and
/// `ta` never runs.
#[tokio::test]
async fn a_project_write_without_the_owner_is_403_on_the_tailnet() {
    let path = "/api/console/assistants/settings/projects";
    let body = json!({"action": "create", "title": "Trusty"}).to_string();
    for (login, owner) in [(OTHER, Some(OWNER)), (OWNER, None)] {
        let case = Case::new();
        let base = spawn_tailnet(case.state(owner), Whois(Some(login))).await;
        let status = send(&base, "PATCH", path, Some(body.as_str()), true).await;
        assert_eq!(status, 403, "PATCH as {login}, owner {owner:?}");
        assert!(
            case.verbs().is_empty(),
            "a refused write ran ta: {:?}",
            case.verbs()
        );
    }
}
