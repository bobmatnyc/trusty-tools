//! The Architect dashboard's guarded writes through the console mount
//! (#12717 PR3b).
//!
//! Why: the write guard must hold where the page is really served: behind
//! the console's listener and same-origin guards, under `/api/architect/`.
//! What: the architect crate's serve fixture tree as a temp Architect
//! directory with a synthetic IL state and lifecycle files, the mount built
//! with `build_named` and an env naming only temp paths, driven by
//! `oneshot`. A POST without the session token to add, remind,
//! projects/run and build/cancel is 403 and leaves the IL state, the store
//! and the lifecycle state and ledger byte-identical; with a valid token
//! build/cancel passes the guard to its body check (#12717 PR3c-1).

#![cfg(feature = "architect-dashboard")]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_architect::dashboard::serve::live_views::EnvFn;
use trusty_console::architect_dashboard::mount::{Mount, MountConfig, build_named};
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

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

/// Every file under `dir`, by path, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.map(|e| e.expect("entry")) {
            let p = e.path();
            if e.file_type().expect("type").is_dir() {
                todo.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).expect("read"));
            }
        }
    }
    out
}

/// The console with the dashboard mounted over a temp Architect directory;
/// its `Host` and the Architect directory.
async fn console(dir: &Path) -> (Router, String, PathBuf) {
    let checkout = dir.join("architect");
    copy_tree(&fixture_tree(), &checkout);
    let local = checkout.join("local");
    std::fs::write(local.join("cli-profiles.json"), "{\"tools\": {}}").expect("profiles");
    let datg = local.join("il/.trusty-mpm/datg");
    std::fs::create_dir_all(&datg).expect("il");
    std::fs::write(
        datg.join("state.json"),
        r#"{"goals": [], "tasks": [{"id": "tt-T01", "title": "Fixture", "status": "open",
  "reminders": [{"n": 1, "at": "2026-11-28T09:00Z", "note": "n", "state": "fired", "every": null}]}]}"#,
    )
    .expect("state");
    std::fs::write(
        local.join("project-lifecycle.json"),
        "{\n  \"projects\": {}\n}\n",
    )
    .expect("lifecycle state");
    std::fs::write(local.join("project-lifecycle.jsonl"), "").expect("lifecycle ledger");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let cfg = MountConfig {
        store_root: checkout.join("store"),
        checkout: checkout.clone(),
    };
    let page_dir = dir.join("page");
    let home = dir.join("home").to_string_lossy().into_owned();
    let mpm = dir.join("mpm").to_string_lossy().into_owned();
    let env: EnvFn = Arc::new(move |k: &str| match k {
        "HOME" => Some(home.clone()),
        "TRUSTY_MPM_ROOT" => Some(mpm.clone()),
        _ => None,
    });
    let port = addr.port();
    let built =
        tokio::task::spawn_blocking(move || build_named(&cfg, &page_dir, port, env, Vec::new()))
            .await
            .expect("build task");
    let state = AppState::new(Vec::new()).with_architect_dashboard(Mount::from(built));
    let app = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    (app, addr.to_string(), checkout)
}

/// A same-origin JSON POST; `token` goes in the CSRF header.
async fn post(
    app: Router,
    host: &str,
    path: &str,
    body: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", host)
        .header("origin", format!("http://{host}"))
        .header("content-type", "application/json")
        .header("content-length", body.len().to_string());
    if let Some(t) = token {
        req = req.header("x-dash-secrets-csrf", t);
    }
    let req = req.body(Body::from(body.to_owned())).expect("request");
    let resp = app.oneshot(req).await.expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// AC1: no token, every write 403 and no file changes. #12717 PR3c-1: with
/// this console's own token build/cancel reaches its body check (400; a
/// malformed run id needs no lookup and no gh).
#[tokio::test]
async fn writes_without_a_token_are_403_and_change_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, host, checkout) = console(dir.path()).await;
    let local = checkout.join("local");
    let watched = [local.join("il"), checkout.join("store")];
    let lifecycle = [
        local.join("project-lifecycle.json"),
        local.join("project-lifecycle.jsonl"),
    ];
    let before: Vec<_> = watched.iter().map(|d| snapshot(d.as_path())).collect();
    let files: Vec<Vec<u8>> = lifecycle
        .iter()
        .map(|f| std::fs::read(f).expect("file"))
        .collect();
    let writes = [
        (
            "/api/architect/add",
            r#"{"kind": "task", "title": "T", "done_when": "D"}"#,
        ),
        (
            "/api/architect/remind",
            r#"{"id": "tt-T01", "n": 1, "action": "done"}"#,
        ),
        (
            "/api/architect/projects/run",
            r#"{"action": "archive", "project": "o/proj", "token": "t"}"#,
        ),
        (
            "/api/architect/build/cancel",
            r#"{"repo": "org-a/alpha", "id": "1"}"#,
        ),
    ];
    for (path, body) in writes {
        let (status, text) = post(app.clone(), &host, path, body, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {text}");
    }
    let (status, text) = post(
        app.clone(),
        &host,
        "/api/architect/projects/session",
        "{}",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "session: {text}");
    let v: Value = serde_json::from_str(&text).expect("session JSON");
    let token = v["csrf"].as_str().expect("csrf").to_owned();
    let (cancel, _) = writes[3];
    let bad = r#"{"repo": "org-a/alpha", "id": "1a"}"#;
    let (status, text) = post(app, &host, cancel, bad, Some(&token)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cancel with a token: {text}"
    );

    let after: Vec<_> = watched.iter().map(|d| snapshot(d.as_path())).collect();
    assert_eq!(after, before, "the IL or the store changed");
    for (f, want) in lifecycle.iter().zip(files) {
        assert_eq!(std::fs::read(f).expect("file"), want, "{}", f.display());
    }
}
