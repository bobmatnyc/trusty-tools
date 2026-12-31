//! The contacts routes (#14462): who gets in, what `ta` is given, and what
//! stays out of the log. Every contact is invented.
//!
//! What: the real router behind the loopback guard or the tailnet gate, with
//! the fake `ta` of `plan_writer_tests.rs`.
//! Test: this file IS the test.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::contacts_routes::MAX_BODY_BYTES;
use super::plan_writer_tests::{Case, OWNER, Whois, spawn_tailnet};
use crate::routes::origin_guard::WriteOrigins;
use crate::server::build_router_with_self_origins;
use crate::tailnet_peer::{OwnMagicDns, guard_loopback};

const VERBS: [&str; 4] = ["state", "preview", "apply", "undo"];
const HOST: &str = "127.0.0.1:7788";
const ORIGIN: (&str, &str) = ("origin", "http://127.0.0.1:7788");
const NAME: &str = "node.example.test";
/// Stands for a contact; no other test uses this word.
const MARK: &str = "contactmark5512";

/// A case whose `ta` keeps its stdin and then runs `script`.
fn case(script: &str) -> Case {
    let case = Case::new();
    let respond = format!("cat > \"$d/stdin\"\n{script}\n");
    std::fs::write(case.root.join(".fake-ta/respond.sh"), respond).expect("write");
    case
}

/// The router of a loopback listener that knows its MagicDNS name.
fn router(case: &Case) -> Router {
    let listen: SocketAddr = HOST.parse().expect("addr");
    let name = OwnMagicDns::default();
    assert!(name.set(NAME), "the name is recorded");
    let origins = WriteOrigins::from_bind_addrs(&[listen], Some(name.clone()));
    let router = build_router_with_self_origins(case.state(Some(OWNER)), origins);
    guard_loopback(router, listen, name)
}

fn path(verb: &str) -> String {
    format!("/api/console/assistants/settings/contacts/{verb}")
}

async fn send(
    router: Router,
    verb: &str,
    body: String,
    host: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri(path(verb))
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    for (key, value) in headers {
        req = req.header(*key, *value);
    }
    let req = req.body(Body::from(body)).expect("request");
    let resp = router.oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn body() -> String {
    json!({"contacts": [{"id": "c1", "name": MARK}]}).to_string()
}

#[tokio::test]
async fn the_body_goes_to_ta_on_stdin_only() {
    let case = case("printf '{\"version\":1,\"new\":1}'");
    for verb in VERBS {
        let (status, reply) = send(router(&case), verb, body(), HOST, &[ORIGIN]).await;
        assert_eq!((status, reply["new"].clone()), (StatusCode::OK, json!(1)));
        let stdin = std::fs::read_to_string(case.root.join(".fake-ta/stdin")).expect("stdin");
        assert_eq!(stdin, body(), "{verb}");
    }
    let mut calls: Vec<String> = std::fs::read_dir(case.root.join(".fake-ta/calls"))
        .expect("calls")
        .map(|e| std::fs::read_to_string(e.expect("entry").path()).expect("call"))
        .collect();
    calls.sort();
    let want =
        ["apply", "preview", "state", "undo"].map(|v| format!("okg\0import-contacts\0{v}\0"));
    assert_eq!(calls, want);
}

/// A whole address book fits, more than a pipe holds; past the limit the
/// answer is 413 and `ta` does not start.
#[tokio::test]
async fn a_large_book_fits_up_to_the_limit() {
    let case = case("wc -c < \"$d/stdin\" > \"$d/size\"\nprintf '{\"version\":1}'");
    let large = "x".repeat(MAX_BODY_BYTES);
    let (status, _) = send(router(&case), "preview", large.clone(), HOST, &[ORIGIN]).await;
    assert_eq!(status, StatusCode::OK);
    let size = std::fs::read_to_string(case.root.join(".fake-ta/size")).expect("size");
    assert_eq!(size.trim(), MAX_BODY_BYTES.to_string());
    let more = large + "x";
    let (status, reply) = send(router(&case), "preview", more, HOST, &[ORIGIN]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply["kind"], "too_large");
    assert_eq!(case.verbs().len(), 1);
}

#[tokio::test]
async fn only_this_mac_reaches_the_contacts() {
    let case = case("printf '{\"version\":1}'");
    let https = format!("https://{NAME}");
    let mut from: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (HOST, vec![]),
        (HOST, vec![("x-ta-console-read", "1")]),
        (HOST, vec![("origin", "http://evil.example")]),
        // The https front is how a phone would come in.
        (NAME, vec![("origin", https.as_str())]),
    ];
    for mark in [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "tailscale-user-login",
    ] {
        from.push((HOST, vec![ORIGIN, (mark, "192.0.2.9")]));
    }
    for verb in VERBS {
        for (host, headers) in &from {
            let (status, reply) = send(router(&case), verb, body(), host, headers).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{verb} {headers:?}: {reply}");
        }
    }
    // The owner's own login on the tailnet, as from the owner's phone.
    let base = spawn_tailnet(case.state(Some(OWNER)), Whois(Some(OWNER))).await;
    for verb in VERBS {
        let resp = reqwest::Client::new()
            .post(format!("{base}{}", path(verb)))
            .header("origin", base.as_str())
            .body(body())
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status().as_u16(), 403, "{verb}");
    }
    assert!(case.verbs().is_empty(), "ta ran: {:?}", case.verbs());
}

#[tokio::test]
async fn each_refusal_has_its_status() {
    let refuse = |said: &str| format!("printf 'Error: {said}\\n' >&2\nexit 2");
    for (script, status, kind) in [
        (refuse("invalid: a"), 400, "invalid"),
        (refuse("not_allowed: a"), 403, "not_allowed"),
        (refuse("not_found: a"), 404, "not_found"),
        (refuse("not_set: a"), 409, "not_set"),
        (refuse("taken: a"), 409, "taken"),
        (refuse("changed: a"), 409, "changed"),
        // A `ta` from before this verb.
        (refuse("unrecognized subcommand"), 502, "ta_failed"),
        ("echo 'Error: a' >&2; exit 1".into(), 502, "ta_failed"),
        ("echo odd".into(), 502, "ta_failed"),
    ] {
        let case = case(&script);
        let (got, reply) = send(router(&case), "apply", body(), HOST, &[ORIGIN]).await;
        assert_eq!((got.as_u16(), &reply["kind"]), (status, &json!(kind)));
        let keys: Vec<_> = reply.as_object().expect("an object").keys().collect();
        assert_eq!(keys, ["error", "kind"]);
        if got != StatusCode::BAD_GATEWAY {
            assert_eq!(reply["error"], "a");
        }
    }
}

#[tokio::test]
async fn a_second_request_at_the_same_time_is_429() {
    let case = case("until [ -f \"$d/go\" ]; do sleep 0.05; done\nprintf '{\"version\":1}'");
    let router = router(&case);
    let first = tokio::spawn(send_owned(router.clone()));
    // The fake `ta` makes this file after it has noted its call.
    let stdin = case.root.join(".fake-ta/stdin");
    let started = async {
        while !stdin.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), started)
        .await
        .expect("the first run starts");
    let (status, reply) = send(router.clone(), "undo", body(), HOST, &[ORIGIN]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply["kind"], "busy");
    assert_eq!(case.verbs().len(), 1);
    std::fs::write(case.root.join(".fake-ta/go"), "").expect("write");
    assert_eq!(first.await.expect("join").0, StatusCode::OK);
    let (status, _) = send(router, "undo", body(), HOST, &[ORIGIN]).await;
    assert_eq!(status, StatusCode::OK);
}

async fn send_owned(router: Router) -> (StatusCode, Value) {
    send(router, "apply", body(), HOST, &[ORIGIN]).await
}

/// A served answer, a refusal, a failed run and odd output: no line of the
/// log holds a part of the body or of `ta`'s text.
#[tokio::test]
async fn no_contact_reaches_the_log() {
    crate::test_log_capture::capture_logs();
    for script in [
        "printf '{\"version\":1}'".to_owned(),
        format!("echo 'Error: invalid: {MARK}' >&2; exit 2"),
        format!("echo 'Error: {MARK}' >&2; exit 2"),
        format!("echo 'Error: {MARK}' >&2; exit 7"),
        format!("echo '{MARK}'"),
    ] {
        let case = case(&script);
        for verb in VERBS {
            send(router(&case), verb, body(), HOST, &[ORIGIN]).await;
        }
    }
    let log = crate::test_log_capture::logged();
    assert!(log.contains("assistants: contacts"), "no request line");
    assert!(log.contains("import-contacts failed"), "no failure line");
    let leaks = log.lines().filter(|l| l.contains(MARK)).count();
    assert_eq!(leaks, 0);
}
