//! The Architect dashboard paths on a console with no dashboard mounted
//! (#12717 PR2): the feature off, or the feature on with no config.
//!
//! Why: the plan answers these paths 404 and leaves discovery unchanged.
//! Without the console's own 404 routes, `/api/architect/*` would fall to
//! the `/api/{service}` proxy, which answers `400 unknown daemon`.
//! What: drives `build_router` behind the production loopback guard with an
//! `AppState` that carries no mount. Not feature-gated: a default build runs
//! it as the feature-off case, an `architect-dashboard` build as the
//! no-config case.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

async fn gated() -> (Router, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let app = guard_loopback_listener(build_router(AppState::new(Vec::new())), &listener)
        .expect("loopback guard");
    (app, host)
}

async fn get(app: Router, host: &str, path: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .uri(path)
        .header("host", host)
        .body(Body::empty())
        .expect("request");
    let resp = app.oneshot(req).await.expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Every dashboard path is the console's JSON 404, never the proxy's 400;
/// discovery still answers 200 with its `url` field.
#[tokio::test]
async fn unmounted_dashboard_paths_are_404_not_the_proxy() {
    let (app, host) = gated().await;
    for path in [
        "/api/architect/items?view=decisions",
        "/api/architect/user",
        "/tools/architect/",
        "/tools/architect/live",
    ] {
        let (status, body) = get(app.clone(), &host, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(body.contains("not mounted"), "{path}: {body}");
    }
    let (status, body) = get(app, &host, "/api/console/architect-dashboard").await;
    assert_eq!(status, StatusCode::OK, "discovery: {body}");
    let v: Value = serde_json::from_str(&body).expect("discovery JSON");
    assert!(v.get("url").is_some(), "discovery: {body}");
}
