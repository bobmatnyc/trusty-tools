//! What the okg read routes leave in the log (#14392).
//!
//! Why: the query, the titles and the entry ids are the owner's content, and
//! `ta`'s own error text can name a file of the tree.
//! What: every kind of outcome through the real router, trace layer included,
//! under the crate's TRACE capture (`test_log_capture`).
//! Test: this file IS the test.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

use super::plan_writer_tests::Case;
use crate::server::{AppState, build_router, guard_loopback_listener};

/// Stands for the owner's content; no other test uses this word.
const MARK: &str = "okgmark7431";

async fn post(state: AppState, path: &str, body: String) -> (StatusCode, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("guard");
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, host.clone())
        .header(header::ORIGIN, format!("http://{host}"))
        .body(Body::from(body))
        .expect("request");
    let resp = router.oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A served answer, a refusal, a failed run, bad output, a body that does not
/// parse: none leaves the query, the type, the id, a title or `ta`'s text in
/// a line, and each run leaves its own line.
#[tokio::test]
async fn no_content_reaches_the_log() {
    crate::test_log_capture::capture_logs();
    let case = Case::new();
    let served = json!({"version": 1, "instance": "izzie", "items": [{"title": MARK}]});
    let refused = json!({"version": 1, "error": {"kind": "not_found", "message": MARK}});
    let runs = [
        (format!("printf '%s' '{served}'"), 200),
        (format!("printf '%s' '{refused}'; exit 2"), 404),
        (format!("echo 'Error: {MARK}' >&2; exit 2"), 503),
        (format!("echo 'Error: {MARK}' >&2; exit 7"), 502),
        (format!("echo '{MARK}'"), 502),
    ];
    let reads = [
        ("list", json!({"type": MARK})),
        ("suggest", json!({"query": MARK})),
        ("show", json!({"id": MARK})),
    ];
    for (script, expected) in &runs {
        std::fs::write(case.root.join(".fake-ta/respond.sh"), script).expect("write");
        for (verb, body) in &reads {
            let path = format!("/api/console/assistants/izzie/okg/{verb}");
            let (status, reply) = post(case.state(None), &path, body.to_string()).await;
            assert_eq!(status.as_u16(), *expected, "{verb}: {script}: {reply}");
        }
    }
    let list = "/api/console/assistants/izzie/okg/list";
    let (status, reply) = post(case.state(None), list, format!(r#"{{"{MARK}": 1}}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    let log = crate::test_log_capture::logged();
    assert!(log.contains("okg/suggest"), "no request line: {log}");
    assert!(log.contains("assistants: okg read"), "no read line");
    assert!(log.contains("assistants: ta okg failed"), "no failure line");
    let leaks: Vec<_> = log.lines().filter(|l| l.contains(MARK)).collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
}
