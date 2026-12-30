//! Every dashboard write route needs an allowed `Origin` (#14001).
//!
//! Why: the route table's guard checked `Origin` only when the header was
//! present, as the Python `_guard` does, so a client that sent none reached
//! the media archive, the attachment upload, the updates check and every
//! store write with no CSRF proof at all.
//! What: each write route, through `Dashboard::handle` over the production
//! `LiveViews` and a copy of the serve tree: no `Origin` is 403 (one test per
//! route), a foreign `Origin` is 403, and this page's own `Origin` (with the
//! CSRF token where the route also needs one) is not refused by a guard.
//! Every state is synthetic.

mod live_views_support;

use live_views_support::{live, options, serve_tree, sources};
use serde_json::Value;
use trusty_architect::dashboard::serve::{DashRequest, Dashboard};

const HOST: &str = "127.0.0.1:7890";
const ORIGIN: &str = "http://127.0.0.1:7890";
const FOREIGN: &str = "https://evil.example";

/// Each write route: method, target, body, and whether it also checks the
/// CSRF token.
const ROUTES: [(&str, &str, &str, bool); 15] = [
    ("POST", "/api/media-archive/B0001", "{}", false),
    ("POST", "/api/attach/D01?name=n.txt", "0123456789", false),
    ("POST", "/api/updates/check", r#"{"id": "D01"}"#, false),
    (
        "POST",
        "/api/batch",
        r#"{"ops": [{"op": "set", "collection": "notes", "id": "n1", "data": {"t": 1}}]}"#,
        false,
    ),
    ("POST", "/api/notes", r#"{"data": {"t": 2}}"#, false),
    ("PUT", "/api/notes/n9", r#"{"data": {"t": 1}}"#, false),
    (
        "PATCH",
        "/api/items/D01",
        r#"{"data": {"note": "x"}}"#,
        false,
    ),
    ("DELETE", "/api/notes/n9", "", false),
    ("PUT", "/doc/architect/notes/plan.md", "{}", false),
    ("POST", "/api/add", "{}", true),
    ("POST", "/api/remind", "{}", true),
    ("POST", "/api/projects/plan", "{}", true),
    ("POST", "/api/build/cancel", "{}", true),
    ("POST", "/api/share", "{}", true),
    ("POST", "/api/secrets/list", "{}", true),
];

/// A dashboard over a temp copy of the serve tree; the dir must outlive it.
fn rig() -> (tempfile::TempDir, Dashboard) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tree = serve_tree(&root);
    let opts = options(&tree, Vec::new(), root.join("inbox"));
    let views = live(&opts, sources(&root));
    let dash = Dashboard::new(opts, std::sync::Arc::new(views)).expect("handler builds");
    (dir, dash)
}

/// One request: `origin` in `Origin`, `token` in the CSRF header.
fn send(
    dash: &Dashboard,
    method: &str,
    target: &str,
    body: &str,
    origin: Option<&str>,
    token: Option<&str>,
) -> (u16, String) {
    let mut headers: Vec<(String, String)> = vec![
        ("Host".into(), HOST.into()),
        ("Content-Type".into(), "application/json".into()),
        ("Content-Length".into(), body.len().to_string()),
    ];
    if let Some(o) = origin {
        headers.push(("Origin".into(), o.into()));
    }
    if let Some(t) = token {
        headers.push(("X-Dash-Secrets-CSRF".into(), t.into()));
    }
    let req = DashRequest {
        method: method.into(),
        target: target.into(),
        headers,
    };
    let resp = dash.handle(req, body.as_bytes().to_vec());
    (
        resp.status,
        String::from_utf8_lossy(&resp.body).into_owned(),
    )
}

/// `POST /api/projects/session`: this instance's CSRF token.
fn token(dash: &Dashboard) -> String {
    let (status, text) = send(
        dash,
        "POST",
        "/api/projects/session",
        "{}",
        Some(ORIGIN),
        None,
    );
    assert_eq!(status, 200, "{text}");
    let v: Value = serde_json::from_str(&text).expect("session JSON");
    v["csrf"].as_str().expect("csrf").to_owned()
}

/// Asserts the write `method target` with no `Origin` is refused with 403.
fn refuses_without_origin(method: &str, target: &str, body: &str) {
    let (_dir, dash) = rig();
    let (status, text) = send(&dash, method, target, body, None, None);
    assert_eq!(status, 403, "{method} {target} with no Origin: {text}");
    assert!(
        text.ends_with(r#""code": "permission_denied"}"#),
        "{method} {target}: {text}"
    );
}

/// One no-Origin regression test per write route.
macro_rules! no_origin {
    ($($name:ident: $i:expr;)*) => {$(
        /// Why: #14001, a write with no Origin reached the route.
        /// What: the route's request with no `Origin` and no token is 403.
        /// Test: this one.
        #[test]
        fn $name() {
            let (m, t, b, _) = ROUTES[$i];
            refuses_without_origin(m, t, b);
        }
    )*};
}

no_origin! {
    no_origin_media_archive_is_refused: 0;
    no_origin_attach_is_refused: 1;
    no_origin_updates_check_is_refused: 2;
    no_origin_batch_is_refused: 3;
    no_origin_store_add_is_refused: 4;
    no_origin_store_put_is_refused: 5;
    no_origin_store_patch_is_refused: 6;
    no_origin_store_delete_is_refused: 7;
    no_origin_doc_put_is_refused: 8;
    no_origin_add_is_refused: 9;
    no_origin_remind_is_refused: 10;
    no_origin_projects_is_refused: 11;
    no_origin_build_cancel_is_refused: 12;
    no_origin_share_is_refused: 13;
    no_origin_secrets_is_refused: 14;
}

/// Why: #14001 route-table guard; a missing and an empty `Origin` are one case.
/// What: the store add with `Origin: ""` is 403 `same-origin Origin required`,
/// the message a missing one gets.
/// Test: this one.
#[test]
fn an_empty_origin_is_refused_as_a_missing_one() {
    let (_dir, dash) = rig();
    let want = r#"{"error": "same-origin Origin required", "code": "permission_denied"}"#;
    for origin in [None, Some("")] {
        let (status, text) = send(&dash, "POST", "/api/notes", "{}", origin, None);
        assert_eq!((status, text.as_str()), (403, want), "Origin {origin:?}");
    }
}

/// Why: the fix must keep refusing a write from another site.
/// What: every route with a foreign `Origin` (and a valid token) is 403.
/// Test: this one.
#[test]
fn every_write_route_refuses_a_foreign_origin() {
    let (_dir, dash) = rig();
    let tok = token(&dash);
    for (m, t, b, _) in ROUTES {
        let (status, text) = send(&dash, m, t, b, Some(FOREIGN), Some(&tok));
        assert_eq!(
            (status, text.as_str()),
            (
                403,
                r#"{"error": "cross-origin write refused", "code": "permission_denied"}"#
            ),
            "{m} {t}"
        );
    }
}

/// Why: a write from this page's own origin must still reach its handler.
/// What: every route with `Origin: http://127.0.0.1:7890` (plus the token
/// where the route checks one) is not a guard's 403; the store add and the
/// batch succeed. The tailnet origin is the parity case
/// `guard-origin-tailnet-write`.
/// Test: this one.
#[test]
fn every_write_route_admits_its_own_origin() {
    let (_dir, dash) = rig();
    let tok = token(&dash);
    for (m, t, b, csrf) in ROUTES {
        let tok = csrf.then_some(tok.as_str());
        let (status, text) = send(&dash, m, t, b, Some(ORIGIN), tok);
        assert_ne!(status, 403, "{m} {t}: {text}");
    }
    let (status, text) = send(&dash, "POST", "/api/notes", ROUTES[4].2, Some(ORIGIN), None);
    assert_eq!(status, 201, "store add: {text}");
    let (status, text) = send(&dash, "POST", "/api/batch", ROUTES[3].2, Some(ORIGIN), None);
    assert_eq!(status, 200, "batch: {text}");
}
