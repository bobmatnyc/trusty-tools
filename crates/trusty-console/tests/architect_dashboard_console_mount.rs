//! The production Architect dashboard mounted in the console (#12717 PR2).
//!
//! Why: PR2's criteria are about the console's own router: the page and the
//! store JSON with the feature on and config present, the listener and
//! write guards, precedence over the `/api/{service}` proxy, and a failed
//! build that answers an error instead of taking the console down.
//! What: copies the architect crate's checkout-shaped serve fixture tree to
//! a temp Architect directory, builds the mount with
//! `architect_dashboard::mount::build` (PR1's production views, the embedded
//! repo page) and an env naming only temp paths, and drives `build_router`
//! behind the production loopback guard with `oneshot`.

#![cfg(feature = "architect-dashboard")]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_architect::dashboard::serve::live_views::EnvFn;
use trusty_console::architect_dashboard::mount::{Mount, MountConfig, build, build_named};
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// The architect crate's checkout-shaped server fixture tree.
fn fixture_tree() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-architect/tests/fixtures/serve/tree")
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for entry in std::fs::read_dir(src).expect("read_dir") {
        let entry = entry.expect("entry");
        let to = dst.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).expect("copy");
        }
    }
}

/// An environment naming only paths under `dir`: no host config is read.
fn env(dir: &Path) -> EnvFn {
    let home = dir.join("home").to_string_lossy().into_owned();
    let mpm = dir.join("mpm").to_string_lossy().into_owned();
    Arc::new(move |k: &str| match k {
        "HOME" => Some(home.clone()),
        "TRUSTY_MPM_ROOT" => Some(mpm.clone()),
        _ => None,
    })
}

/// The console router with the mount `store` yields, behind the loopback
/// guard; its `Host`. `store` is relative to the temp Architect directory.
async fn console(dir: &Path, store: &str) -> (Router, String) {
    console_named(dir, store, Vec::new()).await
}

/// [`console`] with the tailnet guard names `names` (fixture names only).
async fn console_named(dir: &Path, store: &str, names: Vec<String>) -> (Router, String) {
    let checkout = dir.join("architect");
    copy_tree(&fixture_tree(), &checkout);
    // #12717: PR3a-1, an empty CLI profile table: a valid file, no checks run.
    std::fs::write(checkout.join("local/cli-profiles.json"), "{\"tools\": {}}")
        .expect("profile table");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let cfg = MountConfig {
        store_root: checkout.join(store),
        checkout,
    };
    let page_dir = dir.join("page");
    let (port, env) = (addr.port(), env(dir));
    let built = tokio::task::spawn_blocking(move || build_named(&cfg, &page_dir, port, env, names))
        .await
        .expect("build task");
    let state = AppState::new(Vec::new()).with_architect_dashboard(Mount::from(built));
    let app = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    (app, addr.to_string())
}

async fn call(app: Router, req: Request<Body>) -> (StatusCode, String) {
    let resp = app.oneshot(req).await.expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn get(host: &str, path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("host", host)
        .body(Body::empty())
        .expect("request")
}

/// Criterion 1 and 3: `/tools/architect/` is the embedded repo page (not
/// the fixture checkout's own page), and `items?view=decisions` is the
/// store's open decisions as JSON, answered by the dashboard, not the proxy.
#[tokio::test]
async fn mounted_console_serves_the_repo_page_and_the_store_decisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = console(dir.path(), "store").await;

    let (status, body) = call(app.clone(), get(&host, "/tools/architect/")).await;
    assert_eq!(status, StatusCode::OK, "page: {body}");
    assert!(
        body.contains("<title>Architect Dashboard</title>"),
        "page is not the repo copy"
    );
    assert!(
        !body.contains("Fixture Dashboard"),
        "page is the checkout's"
    );

    let path = "/api/architect/items?view=decisions";
    let (status, body) = call(app, get(&host, path)).await;
    assert_eq!(status, StatusCode::OK, "decisions: {body}");
    assert!(
        !body.contains("unknown daemon"),
        "reached the proxy: {body}"
    );
    let v: Value = serde_json::from_str(&body).expect("decisions JSON");
    let docs = v["docs"].as_array().expect("docs array");
    let mut ids: Vec<&str> = docs.iter().filter_map(|d| d["id"].as_str()).collect();
    ids.sort_unstable();
    // D02 is answered and relayed, so closed; D01 and D03 are open.
    assert_eq!(ids, ["D01", "D03"], "{body}");
    let d01 = docs.iter().find(|d| d["id"] == "D01").expect("D01");
    assert_eq!(d01["data"]["title"], "Pick a fixture name", "{body}");
}

/// Criterion 2: an ungated listener is 403 on every path; through the gated
/// listener a write without the console's `Origin` is 403.
#[tokio::test]
async fn mounted_console_refuses_ungated_and_cross_origin_requests() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (gated_app, host) = console(dir.path(), "store").await;

    let dir2 = tempfile::tempdir().expect("tempdir");
    let checkout = dir2.path().join("architect");
    copy_tree(&fixture_tree(), &checkout);
    let cfg = MountConfig {
        store_root: checkout.join("store"),
        checkout,
    };
    let (page_dir, env) = (dir2.path().join("page"), env(dir2.path()));
    let built = tokio::task::spawn_blocking(move || build(&cfg, &page_dir, 7788, env))
        .await
        .expect("build task");
    let state = AppState::new(Vec::new()).with_architect_dashboard(Mount::from(built));
    let ungated = build_router(state);
    for path in ["/api/architect/items?view=decisions", "/tools/architect/"] {
        let (status, body) = call(ungated.clone(), get("127.0.0.1:7788", path)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert!(body.contains("gated listener"), "{path}: {body}");
    }

    let put = Request::builder()
        .method("PUT")
        .uri("/api/architect/items/D01")
        .header("host", &host)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"data": {"title": "x"}, "if_version": 1}"#))
        .expect("request");
    let (status, body) = call(gated_app, put).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no Origin: {body}");
    assert!(body.contains("own Origin"), "no Origin: {body}");
}

/// Error path: a build that fails (here, no store root) answers `503` with
/// the reason on every dashboard path, never an empty 200, and the rest of
/// the console keeps serving.
#[tokio::test]
async fn failed_build_is_a_503_with_a_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = console(dir.path(), "no-such-store").await;
    for path in ["/api/architect/items?view=decisions", "/tools/architect/"] {
        let (status, body) = call(app.clone(), get(&host, path)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).expect("error JSON");
        let msg = v["error"].as_str().expect("error field");
        assert!(msg.contains("store root"), "{path}: {body}");
    }
    let (status, body) = call(app, get(&host, "/health")).await;
    assert_eq!(status, StatusCode::OK, "health: {body}");
}

/// #12717 PR3a-1: a page request under the prefix gets the prefix-adapted
/// page: its links and script literals resolve below `/tools/architect/`, the
/// shim maps `/api/...` to `/api/architect/...`, and the assets it names are
/// served at those paths.
#[tokio::test]
async fn mounted_console_serves_the_prefix_adapted_page() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = console(dir.path(), "store").await;

    let (status, page) = call(app.clone(), get(&host, "/tools/architect/")).await;
    assert_eq!(status, StatusCode::OK, "page: {page}");
    assert!(
        page.contains("href=\"/tools/architect/static/tokens.css"),
        "tokens link is not prefixed"
    );
    assert!(page.contains("UI = \"/tools/architect\", API = \"/api/architect\""));
    assert!(page.contains("href=\"/tools/architect/live\""), "nav link");
    assert!(
        page.contains("href=\"http://127.0.0.1:7788/\""),
        "a cross-origin link is never rewritten"
    );
    assert!(
        !page.contains("href=\"/static/") && !page.contains("src=\"/vendor/"),
        "an unprefixed static reference remains"
    );

    let (status, live) = call(app.clone(), get(&host, "/tools/architect/live")).await;
    assert_eq!(status, StatusCode::OK, "live: {live}");
    assert!(
        live.contains("href=\"/tools/architect/live/kiosk\""),
        "kiosk link"
    );
    assert!(live.contains("location.pathname === \"/tools/architect/live/kiosk\""));

    for asset in [
        "/tools/architect/static/tokens.css",
        "/tools/architect/vendor/marked.umd.js",
    ] {
        let (status, _) = call(app.clone(), get(&host, asset)).await;
        assert_eq!(status, StatusCode::OK, "{asset}");
    }
}

/// #12717 PR3a-1: `/config.json` reports what the mount serves, and each
/// newly served view answers through the prefix (not the old 404).
#[tokio::test]
async fn mounted_console_serves_features_and_the_first_deferred_views() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = console(dir.path(), "store").await;

    let (status, body) = call(app.clone(), get(&host, "/tools/architect/config.json")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cfg: Value = serde_json::from_str(&body).expect("config JSON");
    assert_eq!(
        cfg["features"],
        serde_json::json!({"secrets": false, "cli_profiles": true, "project_lifecycle": true}),
        "{body}"
    );

    let (status, body) = call(app.clone(), get(&host, "/api/architect/projects/key-names")).await;
    assert_eq!(status, StatusCode::OK, "key-names: {body}");
    let names: Value = serde_json::from_str(&body).expect("key-names JSON");
    assert!(names["owners"].is_array(), "{body}");

    let (status, body) = call(app.clone(), get(&host, "/api/architect/cli-profiles")).await;
    assert_eq!(status, StatusCode::OK, "cli-profiles: {body}");
    let prof: Value = serde_json::from_str(&body).expect("profiles JSON");
    assert_eq!(prof["tools"], serde_json::json!({}), "{body}");

    let doc_sync = "/tools/architect/doc-sync/architect/notes/plan.md";
    let (status, body) = call(app.clone(), get(&host, doc_sync)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "{\"share\": false}")
    );
    let (status, body) = call(app, get(&host, &format!("{doc_sync}?refresh=1"))).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "{\"share\": false}"),
        "refresh=1"
    );
}

/// #12717 PR3a-1: fixture tailnet names reach `/config.json` as the tailnet
/// and console origins, and no name means neither.
#[tokio::test]
async fn tailnet_names_reach_config_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let names = vec!["host-one.tail1234.example.net".to_owned()];
    let (app, host) = console_named(dir.path(), "store", names).await;
    let (status, body) = call(app, get(&host, "/tools/architect/config.json")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cfg: Value = serde_json::from_str(&body).expect("config JSON");
    assert_eq!(
        cfg["tailnet"], "https://host-one.tail1234.example.net:7890/",
        "{body}"
    );
    assert_eq!(
        cfg["console"], "https://host-one.tail1234.example.net/",
        "{body}"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = console(dir.path(), "store").await;
    let (_, body) = call(app, get(&host, "/tools/architect/config.json")).await;
    let cfg: Value = serde_json::from_str(&body).expect("config JSON");
    assert_eq!(
        (cfg["tailnet"].as_str(), cfg["console"].as_str()),
        (Some(""), Some(""))
    );
}
