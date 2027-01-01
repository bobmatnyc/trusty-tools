//! The owner rule on every assistant configuration and history route (#14320).
//!
//! What: [`CONFIG_READS`] drives every configuration read through the
//! production loopback guard or tailnet gate, with the fake `ta` and whois of
//! `plan_writer_tests.rs`; [`HISTORY_READS`] does the same for the turns and
//! the handoffs, over seeded stores. [`every_assistants_route_is_classified`] fails on a
//! route path in no table here.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware::{Next, from_fn};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::plan_writer_tests::{Case, OTHER, OWNER, Whois, spawn_tailnet};
use crate::routes::origin_guard::WriteOrigins;
use crate::server::{build_router, build_router_with_self_origins};
use crate::tailnet_peer::{AdmittedBy, OwnMagicDns, guard_loopback};

/// Every configuration read: method, route path, body.
const CONFIG_READS: [(&str, &str, &str); 16] = [
    ("GET", "/api/console/assistants/{id}/project", ""),
    ("GET", "/api/console/assistants/{id}/channels", ""), // #14066
    ("GET", "/api/console/assistants/{id}/search-indexes", ""),
    ("GET", "/api/console/assistants/{id}/skills", ""),
    ("GET", "/api/console/assistants/{id}/sign-ins", ""),
    ("GET", "/api/console/assistants/{id}/memory", ""),
    ("GET", "/api/console/assistants/{id}/memory/{drawer_id}", ""),
    ("GET", "/api/console/assistants/settings/profile", ""),
    ("GET", "/api/console/assistants/settings/projects", ""),
    (
        "POST",
        "/api/console/assistants/settings/projects",
        r#"{"id":"prj_1"}"#,
    ),
    // #14392
    ("POST", "/api/console/assistants/{id}/okg/types", "{}"),
    (
        "POST",
        "/api/console/assistants/{id}/okg/list",
        r#"{"type":"person"}"#,
    ),
    (
        "POST",
        "/api/console/assistants/{id}/okg/suggest",
        r#"{"query":"ca"}"#,
    ),
    (
        "POST",
        "/api/console/assistants/{id}/okg/search",
        r#"{"query":"harbour"}"#,
    ),
    (
        "POST",
        "/api/console/assistants/{id}/okg/neighbours",
        r#"{"id":"people/one"}"#,
    ),
    (
        "POST",
        "/api/console/assistants/{id}/okg/show",
        r#"{"id":"people/one"}"#,
    ),
];

/// The history reads and the plan list (#12800). Each answer to
/// [`history_case`] holds [`HISTORY_MARK`].
const HISTORY_READS: [&str; 3] = [
    "/api/console/assistants/{id}/turns",
    "/api/console/assistants/{id}/handoffs",
    "/api/console/assistants/{id}/plans",
];

/// The assistants paths with their own rules (`ask_route::router`): the ask,
/// the plan writes and the instance list. #14462: and the contacts, which the
/// tailnet owner does not reach (`contacts_routes_tests.rs`). #14811: and
/// the daemon status, which dials a socket, not `ta`; its owner guard is
/// proven in `tests/assistants_routes.rs`.
const OTHER_ROUTES: [&str; 11] = [
    "/api/console/assistants",
    "/api/console/assistants/{id}/ask",
    "/api/console/assistants/{id}/plans/{plan_id}",
    "/api/console/assistants/{id}/plans/{plan_id}/edit",
    "/api/console/assistants/{id}/plans/{plan_id}/pause",
    "/api/console/assistants/{id}/plans/{plan_id}/resume",
    "/api/console/assistants/settings/contacts/state",
    "/api/console/assistants/settings/contacts/preview",
    "/api/console/assistants/settings/contacts/apply",
    "/api/console/assistants/settings/contacts/undo",
    "/api/console/assistants/{id}/status",
];

/// The path of `route` for instance `id` and one drawer.
fn fill(route: &str, id: &str) -> String {
    route
        .replace("{id}", id)
        .replace("{drawer_id}", "7b0c1f2e-0000-4000-8000-000000000001")
}

const HOST: &str = "127.0.0.1:7788";
const NAME: &str = "node.example.test";
const PAGE: (&str, &str) = ("x-ta-console-read", "1");

/// A case whose fake `ta` answers every read with an object.
fn case() -> Case {
    let case = Case::new();
    // #14068: `state`, `drawers` and `drawer` make it a memory answer too.
    // #14392: the okg routes check the version and the instance of an answer.
    let answer = json!({
        "projects": [], "marker": "fixture", "version": 1, "instance": "izzie",
        "state": "empty", "drawers": [], "drawer": {"content": "fixture"},
    });
    // The fake `ta` prints `list.json` for `okg list` and `one.json` otherwise.
    for file in ["one.json", "list.json"] {
        std::fs::write(case.root.join(".fake-ta").join(file), answer.to_string()).expect("write");
    }
    case
}

/// One request on a loopback listener that knows its MagicDNS name: status,
/// whether any CORS header came back, and the body.
async fn send(
    case: &Case,
    method: &str,
    path: &str,
    body: &str,
    host: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, bool, Value) {
    let listen: SocketAddr = HOST.parse().expect("addr");
    let name = OwnMagicDns::default();
    assert!(name.set(NAME), "the name is recorded");
    let origins = WriteOrigins::from_bind_addrs(&[listen], Some(name.clone()));
    let router = build_router_with_self_origins(case.state(Some(OWNER)), origins);
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    for (key, value) in headers {
        req = req.header(*key, *value);
    }
    let req = req.body(Body::from(body.to_owned())).expect("request");
    let resp = guard_loopback(router, listen, name)
        .oneshot(req)
        .await
        .expect("response");
    let status = resp.status();
    let cors = resp
        .headers()
        .keys()
        .any(|k| k.as_str().starts_with("access-control-"));
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cors, body)
}

/// Assert every configuration read with `host` and `headers` is the same
/// `403` for a listed and an unlisted instance, with one `error` key, and
/// that no `ta` ran.
async fn assert_reads_refused(host: &str, headers: &[(&str, &str)]) {
    let case = case();
    for (method, route, body) in CONFIG_READS {
        let mut answers = Vec::new();
        for id in ["izzie", "ghost"] {
            let path = fill(route, id);
            let (status, cors, reply) = send(&case, method, &path, body, host, headers).await;
            let what = format!("{method} {path} Host {host} {headers:?}: {reply}");
            assert_eq!(status, StatusCode::FORBIDDEN, "{what}");
            assert!(!cors, "a CORS header: {what}");
            let keys: Vec<_> = reply.as_object().expect("an object").keys().collect();
            assert_eq!(keys, ["error"], "{what}");
            answers.push(reply);
        }
        assert_eq!(answers[0], answers[1], "{method} {route}");
    }
    assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
}

/// Assert every configuration read with `host` and `headers` is served.
async fn assert_reads_served(host: &str, headers: &[(&str, &str)]) {
    let case = case();
    for (method, route, body) in CONFIG_READS {
        let path = fill(route, "izzie");
        let (status, cors, reply) = send(&case, method, &path, body, host, headers).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{method} {path} {headers:?}: {reply}"
        );
        assert_eq!(reply["marker"], "fixture", "{method} {path}");
        assert!(!cors, "{method} {path} carried a CORS header");
    }
    assert_eq!(case.verbs().len(), CONFIG_READS.len());
}

#[tokio::test]
async fn a_read_without_the_header_or_an_origin_is_refused() {
    assert_reads_refused(HOST, &[]).await;
    assert_reads_refused(HOST, &[(PAGE.0, "0")]).await;
    assert_reads_refused(HOST, &[PAGE, PAGE]).await;
}

/// The header does not outweigh a wrong `Origin`.
#[tokio::test]
async fn a_read_with_a_wrong_origin_is_refused() {
    for origin in ["http://evil.example", "http://127.0.0.1:9999", "null"] {
        assert_reads_refused(HOST, &[("origin", origin), PAGE]).await;
    }
}

/// A `Host` that is not the listener's is refused with either proof.
#[tokio::test]
async fn a_read_with_a_wrong_host_is_refused() {
    for host in ["evil.example:7788", "evil.example", "127.0.0.1:9999"] {
        let own = format!("http://{host}");
        assert_reads_refused(host, &[PAGE]).await;
        assert_reads_refused(host, &[("origin", own.as_str()), PAGE]).await;
    }
}

/// The page header counts on plain loopback only: a request through the https
/// serve front or a proxy needs an `Origin`, as a write does.
#[tokio::test]
async fn a_proxied_read_needs_an_origin() {
    assert_reads_refused(NAME, &[PAGE]).await;
    for mark in [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "tailscale-user-login",
    ] {
        assert_reads_refused(HOST, &[PAGE, (mark, "192.0.2.9")]).await;
    }
}

/// A cross-origin preflight that asks for the page header gets no permission.
#[tokio::test]
async fn a_cross_origin_preflight_is_refused() {
    let case = case();
    for (method, route, _) in CONFIG_READS {
        let path = fill(route, "izzie");
        for origin in ["https://evil.example", "null"] {
            let headers = [
                ("origin", origin),
                ("access-control-request-method", method),
                ("access-control-request-headers", PAGE.0),
            ];
            let (status, cors, reply) = send(&case, "OPTIONS", &path, "", HOST, &headers).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} {origin}: {reply}");
            assert!(!cors, "{path} {origin} carried a CORS header");
        }
    }
    assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
}

/// A read refused for its `Origin` is answered as a write refused for it.
#[tokio::test]
async fn a_refused_read_answers_as_a_refused_write() {
    let case = case();
    let path = "/api/console/assistants/izzie/project";
    let read = send(&case, "GET", path, "", HOST, &[]).await;
    let write = send(&case, "PUT", path, "{}", HOST, &[]).await;
    assert_eq!(read.0, StatusCode::FORBIDDEN);
    assert_eq!(read, write);
}

/// The page header admits no write.
#[tokio::test]
async fn the_page_header_admits_no_write() {
    let case = case();
    for (method, path) in [
        ("PUT", "/api/console/assistants/izzie/project"),
        ("PATCH", "/api/console/assistants/settings/profile"),
        ("PATCH", "/api/console/assistants/settings/projects"),
    ] {
        let (status, _, reply) = send(&case, method, path, "{}", HOST, &[PAGE]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {reply}");
    }
    assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
}

/// A console page (the header, or its `Origin` on a `POST`) and the native
/// app's gateway (the listener's `Origin`) are served, by each own name.
#[tokio::test]
async fn the_consoles_own_reads_are_served() {
    assert_reads_served(HOST, &[PAGE]).await;
    assert_reads_served("localhost:7788", &[PAGE]).await;
    assert_reads_served(HOST, &[("origin", "http://127.0.0.1:7788")]).await;
    assert_reads_served(
        "localhost:7788",
        &[("origin", "http://localhost:7788"), PAGE],
    )
    .await;
    let https = format!("https://{NAME}");
    assert_reads_served(NAME, &[("origin", https.as_str())]).await;
}

/// `method path` on the tailnet listener at `base`, with both the listener's
/// `Origin` and the page header when `proofs`; status and body.
async fn tailnet_send(
    base: &str,
    method: &str,
    path: &str,
    body: &str,
    proofs: bool,
) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .request(method.parse().expect("method"), format!("{base}{path}"))
        .header("content-type", "application/json")
        .body(body.to_owned());
    if proofs {
        req = req.header("origin", base).header(PAGE.0, PAGE.1);
    }
    let resp = req.send().await.expect("send");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

/// On the tailnet neither the header nor the `Origin` replaces the login.
#[tokio::test]
async fn a_tailnet_read_by_another_login_is_refused() {
    for (login, owner) in [(OTHER, Some(OWNER)), (OWNER, None)] {
        let case = case();
        let base = spawn_tailnet(case.state(owner), Whois(Some(login))).await;
        for (method, route, body) in CONFIG_READS {
            for proofs in [false, true] {
                let mut answers = Vec::new();
                for id in ["izzie", "ghost"] {
                    let path = fill(route, id);
                    let (status, reply) = tailnet_send(&base, method, &path, body, proofs).await;
                    assert_eq!(status, 403, "{method} {path} as {login}: {reply}");
                    answers.push(reply);
                }
                assert_eq!(answers[0], answers[1], "{method} {route}");
            }
        }
        assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
    }
}

/// The configured owner's login reads on the tailnet with no other proof.
#[tokio::test]
async fn the_tailnet_owner_reads_the_configuration() {
    let case = case();
    let base = spawn_tailnet(case.state(Some(OWNER)), Whois(Some(OWNER))).await;
    for (method, route, body) in CONFIG_READS {
        let path = fill(route, "izzie");
        let (status, reply) = tailnet_send(&base, method, &path, body, false).await;
        assert_eq!(status, 200, "{method} {path}: {reply}");
        assert_eq!(reply["marker"], "fixture", "{method} {path}");
    }
}

/// The text every served history in [`history_case`] holds.
const HISTORY_MARK: &str = "history-fixture";

/// A case whose `izzie` has one turn, one handoff and one plan.
fn history_case() -> Case {
    let case = Case::new();
    let stores = case.root.join("izzie/stores");
    std::fs::create_dir_all(&stores).expect("mkdir");
    let at = "2026-12-01T10:00:00+00:00";
    let turn = json!({"v": 1, "at": at, "question": HISTORY_MARK, "answer": "a"});
    std::fs::write(stores.join("ask-turns.jsonl"), format!("{turn}\n")).expect("write");
    let intent = json!({
        "kind": "intent", "v": 1, "key": "k1", "at": at, "target": "tc", "task": HISTORY_MARK,
    });
    std::fs::write(stores.join("handoffs.jsonl"), format!("{intent}\n")).expect("write");
    let list = json!({"plans": [{"id": "p1", "title": HISTORY_MARK}]});
    std::fs::write(case.root.join(".fake-ta/list.json"), list.to_string()).expect("write");
    case
}

/// Assert each history read with `host` and `headers` is the refusal a
/// configuration read gets, the same for a listed, an unlisted and an invalid
/// instance.
async fn assert_histories_refused(host: &str, headers: &[(&str, &str)]) {
    let case = history_case();
    let mut answers = Vec::new();
    for route in HISTORY_READS {
        for id in ["izzie", "ghost", "NOT-AN-ID"] {
            let path = fill(route, id);
            let got = send(&case, "GET", &path, "", host, headers).await;
            let what = format!("{path} Host {host} {headers:?}: {}", got.2);
            assert_eq!(got.0, StatusCode::FORBIDDEN, "{what}");
            answers.push((what, got));
        }
    }
    let config = "/api/console/assistants/izzie/project";
    let want = send(&case, "GET", config, "", host, headers).await;
    for (what, got) in answers {
        assert_eq!(got, want, "{what}");
    }
    assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
}

/// Assert each history read with `host` and `headers` is served.
async fn assert_histories_served(host: &str, headers: &[(&str, &str)]) {
    let case = history_case();
    for route in HISTORY_READS {
        let path = fill(route, "izzie");
        let (status, cors, reply) = send(&case, "GET", &path, "", host, headers).await;
        assert_eq!(status, StatusCode::OK, "{path} {headers:?}: {reply}");
        assert!(reply.to_string().contains(HISTORY_MARK), "{path}: {reply}");
        assert!(!cors, "{path} carried a CORS header");
    }
}

#[tokio::test]
async fn a_history_read_without_the_header_or_an_origin_is_refused() {
    assert_histories_refused(HOST, &[]).await;
    assert_histories_refused(HOST, &[(PAGE.0, "0")]).await;
    assert_histories_refused(HOST, &[PAGE, PAGE]).await;
}

#[tokio::test]
async fn a_history_read_with_a_wrong_origin_is_refused() {
    for origin in ["http://evil.example", "http://127.0.0.1:9999", "null"] {
        assert_histories_refused(HOST, &[("origin", origin), PAGE]).await;
    }
}

#[tokio::test]
async fn a_proxied_history_read_needs_an_origin() {
    assert_histories_refused(NAME, &[PAGE]).await;
    for mark in [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "tailscale-user-login",
    ] {
        assert_histories_refused(HOST, &[PAGE, (mark, "192.0.2.9")]).await;
    }
}

/// The console page (its header) and the chat server (the listener's
/// `Origin`) read the histories, as does a page `Origin` on the https front.
#[tokio::test]
async fn the_consoles_own_history_reads_are_served() {
    assert_histories_served(HOST, &[PAGE]).await;
    assert_histories_served(HOST, &[("origin", "http://127.0.0.1:7788")]).await;
    let https = format!("https://{NAME}");
    assert_histories_served(NAME, &[("origin", https.as_str())]).await;
}

/// Another login and an unset owner are refused with either proof present.
#[tokio::test]
async fn a_tailnet_history_read_by_another_login_is_refused() {
    for (login, owner) in [(OTHER, Some(OWNER)), (OWNER, None)] {
        let case = history_case();
        let base = spawn_tailnet(case.state(owner), Whois(Some(login))).await;
        let config = "/api/console/assistants/izzie/project";
        for proofs in [false, true] {
            let mut answers = Vec::new();
            for route in HISTORY_READS {
                for id in ["izzie", "ghost"] {
                    let path = fill(route, id);
                    let got = tailnet_send(&base, "GET", &path, "", proofs).await;
                    assert_eq!(got.0, 403, "{path} as {login}: {}", got.1);
                    answers.push(got);
                }
            }
            let want = tailnet_send(&base, "GET", config, "", proofs).await;
            for got in answers {
                assert_eq!(got, want, "as {login}");
            }
        }
    }
}

/// A tailnet request with no whois result is refused, never judged by its
/// `Origin` or page header.
#[tokio::test]
async fn a_history_read_without_a_whois_identity_is_refused() {
    let case = history_case();
    let peer: SocketAddr = "192.0.2.9:5555".parse().expect("addr");
    let router = build_router(case.state(Some(OWNER))).layer(from_fn(
        move |mut req: Request<Body>, next: Next| async move {
            req.extensions_mut().insert(AdmittedBy::Tailnet {
                peer,
                identity: None,
            });
            next.run(req).await
        },
    ));
    for route in HISTORY_READS {
        let req = Request::builder()
            .uri(fill(route, "izzie"))
            .header("origin", "http://127.0.0.1:7788")
            .header(PAGE.0, PAGE.1)
            .body(Body::empty())
            .expect("request");
        let resp = router.clone().oneshot(req).await.expect("response");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{route}");
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(HISTORY_MARK), "{route}: {text}");
    }
}

/// The configured owner's login reads the histories with no other proof.
#[tokio::test]
async fn the_tailnet_owner_reads_the_histories() {
    let case = history_case();
    let base = spawn_tailnet(case.state(Some(OWNER)), Whois(Some(OWNER))).await;
    for route in HISTORY_READS {
        let path = fill(route, "izzie");
        let (status, reply) = tailnet_send(&base, "GET", &path, "", false).await;
        assert_eq!(status, 200, "{path}: {reply}");
        assert!(reply.to_string().contains(HISTORY_MARK), "{path}: {reply}");
    }
}

/// Collect every `"/api/console/assistants…"` literal of the production
/// sources under `dir`.
fn collect_paths(dir: &Path, found: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        if path.is_dir() {
            collect_paths(&path, found);
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            let text = std::fs::read_to_string(&path).expect("read source");
            for (at, _) in text.match_indices("\"/api/console/assistants") {
                let rest = &text[at + 1..];
                let end = rest.find('"').expect("a closed literal");
                found.insert(rest[..end].to_owned());
            }
        }
    }
}

/// A new assistants path belongs in [`CONFIG_READS`] or [`HISTORY_READS`],
/// whose cases then prove its rule, or in [`OTHER_ROUTES`].
#[test]
fn every_assistants_route_is_classified() {
    let mut found = BTreeSet::new();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    collect_paths(&src, &mut found);
    let known: BTreeSet<String> = CONFIG_READS
        .iter()
        .map(|(_, path, _)| *path)
        .chain(HISTORY_READS)
        .chain(OTHER_ROUTES)
        .map(str::to_owned)
        .collect();
    assert_eq!(found, known);
}
