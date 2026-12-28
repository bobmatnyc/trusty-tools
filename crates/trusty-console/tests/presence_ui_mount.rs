//! The presence page mount at `/tools/presence/` (#13963 slice 1).
//!
//! Why: the page and its API must be mounted in the real router, ahead of
//! the generic `/api/{service}/*` proxy, and must refuse a plain loopback
//! request — the only listener an outside test can reach.
//! What: the production router behind the production loopback guard on a
//! real socket, driven with reqwest; the https front and the tailnet cases
//! live in `src/presence_uds/tests.rs`.
//! Test: this file IS the test.

#![cfg(unix)]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use trusty_console::server::presence_uds::{NEEDS_HTTPS, PAGE_PATH};
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Plain loopback reaches the presence routes, which refuse it with the
/// https message; no path falls through to the proxy.
#[tokio::test]
async fn plain_loopback_reaches_the_mount_and_is_refused() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = guard_loopback_listener(build_router(AppState::new(vec![])), &listener)
        .expect("loopback guard");
    tokio::spawn(async move { axum::serve(listener, router).await });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    for (post, path) in [
        (false, PAGE_PATH),
        (true, "/api/presence/status"),
        (true, "/api/presence/verify"),
        (true, "/api/presence/computer/take"),
    ] {
        let request = if post {
            client
                .post(format!("{base}{path}"))
                .header("origin", base.clone())
                .body("{}")
        } else {
            client.get(format!("{base}{path}"))
        };
        let resp = request.send().await.expect("response");
        assert_eq!(resp.status().as_u16(), 403, "{path}");
        let body: serde_json::Value = resp.json().await.expect("json");
        assert_eq!(body["error"], NEEDS_HTTPS, "{path}: {body}");
        assert_eq!(body["approved"], false, "{path}: {body}");
    }
}
