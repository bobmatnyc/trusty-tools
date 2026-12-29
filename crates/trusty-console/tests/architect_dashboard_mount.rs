//! The Architect dashboard mount (#12302) through the real loopback guard.
//!
//! Why: the dashboard port binds nothing; the console serves its routes, so
//! the console's guards are the dashboard's only protection.
//! What: builds a `Dashboard` over a temp copy of the architect parity
//! fixture store with views that fail when reached, mounts
//! `architect_dashboard::router`, and drives it with `oneshot`: ungated is
//! 403, a write with no or a foreign `Origin` is 403, a same-origin write
//! reaches the dashboard, `GET /api/architect/user` answers the frozen
//! Python's golden body, and a failing view is a 500 with a body (#12717).

#![cfg(feature = "architect-dashboard")]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_architect::SystemClock;
use trusty_architect::dashboard::serve::{
    Attachment, Dashboard, DiskSwr, Exchange, OwnRoute, PaneOutcome, ServeOptions, ViewError, Views,
};
use trusty_console::architect_dashboard::router;
use trusty_console::routes::origin_guard::WriteOrigins;
use trusty_console::server::{AppState, guard_loopback_listener};

/// Views no tested route calls; each answers a failure.
struct NoViews;

fn unused() -> ViewError {
    ViewError::Failed("not used by this test".into())
}

impl Views for NoViews {
    fn il(&self) -> Result<String, ViewError> {
        Err(unused())
    }
    fn architect_ctx(&self, _: &Path, _: Option<&str>) -> Result<String, ViewError> {
        Err(unused())
    }
    fn pane(&self, _: &str, _: Option<&str>) -> Result<PaneOutcome, ViewError> {
        Err(unused())
    }
    fn fleet_il(&self, _: &str) -> Result<String, ViewError> {
        Err(unused())
    }
    fn projects(&self, _: &str) -> Result<String, ViewError> {
        Err(unused())
    }
    fn key_names(&self, _: bool) -> Result<String, ViewError> {
        Err(unused())
    }
    fn cli_profiles(&self, _: bool) -> Result<Result<String, String>, ViewError> {
        Err(unused())
    }
    fn build(&self, _: i64) -> Result<String, ViewError> {
        Err(unused())
    }
    fn build_items(&self) -> Result<String, ViewError> {
        Err(unused())
    }
    fn cancel_run(&self, _: &str, _: &str) -> (bool, String) {
        (false, String::new())
    }
    fn write_refusal(
        &self,
        _: &str,
        _: &str,
        _: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        None
    }
    fn tasks_stream(&self, _: Option<f64>) -> Result<String, ViewError> {
        Err(unused())
    }
    fn tasks(&self, _: i64) -> Result<String, ViewError> {
        Err(unused())
    }
    fn viz(&self, _: &DiskSwr, _: i64) -> Result<String, ViewError> {
        Err(unused())
    }
    fn annotate_items(&self, docs: String) -> Result<String, ViewError> {
        Ok(docs)
    }
    fn media_rows(&self, _: &[String]) -> Result<String, ViewError> {
        Err(unused())
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        Err(unused())
    }
    fn resolve_media(&self, _: &str, _: &[String]) -> Option<(PathBuf, String)> {
        None
    }
    fn archive_roots(&self, _: &str, _: &[String]) -> Vec<PathBuf> {
        Vec::new()
    }
    fn archive_media(&self, _: &str) -> Result<String, ViewError> {
        Err(unused())
    }
    fn doc_sync(&self, _: &Path, _: bool) -> Result<Option<String>, ViewError> {
        Err(unused())
    }
    fn attachment(&self, _: &str, _: &str) -> Result<Attachment, ViewError> {
        Err(unused())
    }
    fn attach_max_bytes(&self) -> u64 {
        0
    }
    fn attach_upload(&self, _: &str, _: &str, _: &[u8], _: &str) -> Result<String, ViewError> {
        Err(unused())
    }
    fn check_updates(&self, _: &str) -> Result<String, ViewError> {
        Err(unused())
    }
    fn handle(&self, _: OwnRoute, _: &[String], _: &mut dyn Exchange) -> io::Result<()> {
        Err(io::Error::other("not used by this test"))
    }
}

/// The architect crate's server parity fixtures.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-architect/tests/fixtures/serve")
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

/// The frozen Python's body for golden case `name`.
fn golden_body(name: &str) -> String {
    let text = std::fs::read_to_string(fixtures().join("expected.json")).expect("goldens");
    let v: Value = serde_json::from_str(&text).expect("golden JSON");
    v["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .and_then(|c| c["body"].as_str())
        .expect("golden case")
        .to_owned()
}

/// A dashboard over a temp copy of the fixture store; `port` is the origin
/// port it is told it is served on.
fn dashboard(dir: &Path, port: u16) -> Arc<Dashboard> {
    let store = dir.join("store");
    copy_tree(&fixtures().join("tree/store"), &store);
    let opts = ServeOptions {
        port,
        store_root: store,
        store_format: "dir".into(),
        schema_dir: dir.join("schemas"),
        page: dir.join("index.html"),
        live_page: dir.join("live.html"),
        static_dir: dir.to_owned(),
        vendor_dir: dir.join("vendor"),
        vendor_fallback: None,
        briefs: dir.join("briefs"),
        ledger: dir.join("ledger.jsonl"),
        nav_file: dir.join("nav.json"),
        inbox: dir.join("inbox"),
        config: vec![("mode".into(), "architect".into())],
        projects: Arc::new(Vec::new),
        tailnet_names: Vec::new(),
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: dir.join("claude"),
        tmux: Arc::new(|| None),
        harness_clock: Arc::new(SystemClock),
    };
    Arc::new(Dashboard::new(opts, Arc::new(NoViews)).expect("dashboard"))
}

/// The mounted routes behind the production loopback guard, and its `Host`.
async fn gated(dir: &Path) -> (Router, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let routes = router(dashboard(dir, addr.port()), WriteOrigins::default())
        .with_state(AppState::new(Vec::new()));
    let app = guard_loopback_listener(routes, &listener).expect("loopback guard");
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

fn put(host: &str, origin: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method("PUT")
        .uri("/api/architect/items/D01")
        .header("host", host)
        .header("content-type", "application/json");
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    b.body(Body::from(r#"{"data": {"title": "x"}, "if_version": 7}"#))
        .expect("request")
}

/// No gated listener admitted the request: every route is 403.
#[tokio::test]
async fn ungated_listener_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let app: Router = router(dashboard(dir.path(), 7788), WriteOrigins::default())
        .with_state(AppState::new(Vec::new()));
    for path in ["/api/architect/user", "/tools/architect/"] {
        let (status, body) = call(app.clone(), get("127.0.0.1:7788", path)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert!(body.contains("gated listener"), "{path}: {body}");
    }
}

/// A write with no `Origin` or a foreign one is 403; the console's own
/// `Origin` reaches the dashboard (here its version-conflict 409).
#[tokio::test]
async fn write_without_same_origin_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = gated(dir.path()).await;
    let (status, body) = call(app.clone(), put(&host, None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no Origin: {body}");
    assert!(body.contains("own Origin"), "no Origin: {body}");
    let (status, body) = call(app.clone(), put(&host, Some("http://evil.example"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "foreign Origin: {body}");
    let own = format!("http://{host}");
    let (status, body) = call(app, put(&host, Some(&own))).await;
    assert_eq!(status, StatusCode::CONFLICT, "own Origin: {body}");
    assert!(
        body.contains("\"code\": \"conflict\""),
        "own Origin: {body}"
    );
}

/// `GET /api/architect/user` is the dashboard's `/api/user`, byte for byte
/// the frozen Python's `store-user` golden.
#[tokio::test]
async fn read_path_serves_the_golden_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = gated(dir.path()).await;
    let (status, body) = call(app, get(&host, "/api/architect/user")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, golden_body("store-user"));
}

/// #13508: the SSE route answers 200 and opens with the frozen Python's
/// `api-events` bytes; its body stays open, so only the first frame is read.
#[tokio::test]
async fn events_path_opens_with_the_golden_frames() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = gated(dir.path()).await;
    let resp = app
        .oneshot(get(&host, "/api/architect/events"))
        .await
        .expect("router response");
    assert_eq!(resp.status(), StatusCode::OK);
    let frame = resp.into_body().frame().await.expect("a frame");
    let data = frame.expect("no error").into_data().expect("data");
    assert_eq!(
        String::from_utf8_lossy(&data),
        golden_body("api-events"),
        "the opening frames"
    );
}

/// #12717 PR2: a view error is the dashboard's `500` with a body, never an
/// empty 200 (here `NoViews::il` fails).
#[tokio::test]
async fn view_error_is_a_500_with_a_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host) = gated(dir.path()).await;
    let (status, body) = call(app, get(&host, "/api/architect/il")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.contains("internal"), "{body}");
}
