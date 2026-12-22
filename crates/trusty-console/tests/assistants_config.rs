//! The configuration routes the native app calls, through the real router
//! (#14063).
//!
//! Why: each route runs `ta settings` as a subprocess; these cases prove the
//! argument lists, the refusal-kind mapping (`409`, `404`), the write guard
//! and that a failed read is an error, with no real `ta` and no user data.
//! What: the fake `ta` of `tests/assistants_plans.rs`: it records its
//! arguments under `$TA_ASSISTANTS_DIR/.fake-ta/calls/<n>` and sources that
//! case's `respond.sh`. Requests go through the production loopback guard.
//! Test: this file IS the test.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Stands for the listener's own origin.
const SELF: &str = "self";

/// The fake `ta`, written once before any case spawns a process.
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
             . \"$d/respond.sh\"\n",
        )
        .expect("write fake ta");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, bin)
    })
    .1
}

/// One case: a temp assistants root with instance homes and a responder.
struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// Homes `ids` and `respond`, a shell fragment run with `ta`'s arguments.
    fn new(ids: &[&str], respond: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("assistants");
        for id in ids {
            std::fs::create_dir_all(root.join(id)).expect("mkdir");
            std::fs::write(root.join(id).join("instructions.md"), "be helpful\n").expect("write");
        }
        let fake = root.join(".fake-ta");
        std::fs::create_dir_all(fake.join("calls")).expect("mkdir");
        std::fs::write(fake.join("respond.sh"), respond).expect("write respond");
        Self { _dir: dir, root }
    }

    fn state(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_ta_bin(fake_ta().to_path_buf())
    }

    /// Every `ta` call's arguments, in call order.
    fn calls(&self) -> Vec<Vec<String>> {
        let dir = self.root.join(".fake-ta/calls");
        let mut found: Vec<(usize, Vec<String>)> = std::fs::read_dir(&dir)
            .expect("read calls")
            .map(|e| {
                let path = e.expect("entry").path();
                let n = path.file_name().and_then(|n| n.to_str()).expect("name");
                let raw = std::fs::read(&path).expect("read call");
                let args = raw
                    .split(|b| *b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8(a.to_vec()).expect("utf8"))
                    .collect();
                (n.parse().expect("number"), args)
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, args)| args).collect()
    }
}

/// `method uri` with `body` and `origin` on the loopback listener.
async fn call(
    state: AppState,
    method: &str,
    uri: &str,
    body: Option<&str>,
    origin: Option<&str>,
) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host.clone())
        .header("content-type", "application/json");
    if let Some(origin) = origin {
        let origin = if origin == SELF {
            format!("http://{host}")
        } else {
            origin.to_owned()
        };
        req = req.header("origin", origin);
    }
    let resp = router
        .oneshot(
            req.body(Body::from(body.unwrap_or_default().to_owned()))
                .expect("request"),
        )
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{status}: not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

const PROJECT: &str = "/api/console/assistants/izzie/project";
const PROFILE: &str = "/api/console/assistants/settings/profile";

/// A responder printing `answer` for every call.
fn respond(answer: &Value) -> String {
    format!("printf '%s' '{answer}'\n")
}

/// A responder that refuses with `message`, as `ta` does on exit 2.
fn refuse(message: &str) -> String {
    format!("printf 'Error: %s\\n' '{message}' >&2\nexit 2\n")
}

/// A project view as `ta settings project get` prints one (synthetic values).
fn project_view(dir: &str, revision: &str) -> Value {
    json!({"revision": revision, "instance": "izzie", "project_dir": dir,
           "state": "ok", "claimed_by": null})
}

fn words(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|w| (*w).to_owned()).collect()
}

#[tokio::test]
async fn project_get_serves_what_ta_prints() {
    let view = project_view("/work/izzie", "r1");
    let case = Case::new(&["izzie"], &respond(&view));
    let (status, body) = call(case.state(), "GET", PROJECT, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, view);
    assert_eq!(
        case.calls(),
        vec![words(&[
            "settings",
            "project",
            "get",
            "--assistant",
            "izzie"
        ])]
    );
}

#[tokio::test]
async fn project_put_passes_the_dir_and_revision() {
    let view = project_view("/work/new", "r2");
    let case = Case::new(&["izzie"], &respond(&view));
    let request = json!({"project_dir": "/work/new", "revision": "r1"});
    let (status, body) = call(
        case.state(),
        "PUT",
        PROJECT,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, view);
    assert_eq!(
        case.calls(),
        vec![words(&[
            "settings",
            "project",
            "set",
            "--assistant",
            "izzie",
            "--project-dir",
            "/work/new",
            "--revision",
            "r1",
        ])]
    );
}

/// Every read route runs its own verb and serves the object unchanged.
#[tokio::test]
async fn each_read_runs_its_ta_verb() {
    let answer = json!({"instance": "izzie", "marker": "fixture"});
    for (uri, expected) in [
        (
            "/api/console/assistants/izzie/search-indexes",
            words(&["settings", "search-indexes", "get", "--assistant", "izzie"]),
        ),
        (
            "/api/console/assistants/izzie/skills",
            words(&["settings", "skills", "get", "--assistant", "izzie"]),
        ),
        (
            "/api/console/assistants/izzie/sign-ins",
            words(&["settings", "sign-ins", "get", "--assistant", "izzie"]),
        ),
        (PROFILE, words(&["settings", "profile", "get"])),
    ] {
        let case = Case::new(&["izzie"], &respond(&answer));
        let (status, body) = call(case.state(), "GET", uri, None, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body, answer, "{uri}");
        assert_eq!(case.calls(), vec![expected], "{uri}");
    }
}

#[tokio::test]
async fn profile_patch_passes_only_the_given_fields() {
    let saved = json!({"revision": "p2", "name": "Sam", "email": null, "timezone": null,
                       "location": null, "preferred_model": null, "created_at": "x"});
    let case = Case::new(&["izzie"], &respond(&saved));
    let request = json!({"revision": "p1", "name": "Sam", "timezone": "UTC"});
    let (status, body) = call(
        case.state(),
        "PATCH",
        PROFILE,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, saved);
    assert_eq!(
        case.calls(),
        vec![words(&[
            "settings",
            "profile",
            "set",
            "--revision",
            "p1",
            "--name",
            "Sam",
            "--timezone",
            "UTC",
        ])]
    );
}

/// A write with no `Origin`, or a foreign one, is `403` and runs no `ta`.
#[tokio::test]
async fn a_write_without_the_consoles_origin_is_403_and_runs_no_ta() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    let put = json!({"project_dir": "/work/new", "revision": "r1"}).to_string();
    let patch = json!({"revision": "p1", "name": "Sam"}).to_string();
    for origin in [None, Some("http://evil.example")] {
        for (method, uri, body) in [("PUT", PROJECT, &put), ("PATCH", PROFILE, &patch)] {
            let (status, reply) =
                call(case.state(), method, uri, Some(body.as_str()), origin).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{method} {origin:?}: {reply}"
            );
        }
    }
    assert!(case.calls().is_empty(), "a refused write runs no ta");
}

#[tokio::test]
async fn a_stale_revision_is_409() {
    let case = Case::new(
        &["izzie"],
        &refuse("stale_revision: the project changed since it was read; reload it and try again"),
    );
    let request = json!({"project_dir": "/work/new", "revision": "old"});
    let (status, body) = call(
        case.state(),
        "PUT",
        PROJECT,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({"error": "the project changed since it was read; reload it and try again",
               "kind": "stale_revision", "instance": "izzie"})
    );
    let case = Case::new(
        &["izzie"],
        &refuse("stale_revision: the profile changed since it was read; reload it and try again"),
    );
    let request = json!({"revision": "old", "name": "Sam"});
    let (status, body) = call(
        case.state(),
        "PATCH",
        PROFILE,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["kind"], "stale_revision");
}

#[tokio::test]
async fn a_claimed_folder_is_409() {
    let message = "assistants `cto` and `izzie` both claim project directory `/work/x`; remove `project_dir` from one of their config.toml files";
    let case = Case::new(&["izzie"], &refuse(&format!("claimed: {message}")));
    let request = json!({"project_dir": "/work/x", "revision": "r1"});
    let (status, body) = call(
        case.state(),
        "PUT",
        PROJECT,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["kind"], "claimed");
    assert_eq!(body["error"], message);
}

/// An instance `ta list` does not name is `404` before `ta settings` runs.
#[tokio::test]
async fn an_unknown_instance_is_404_and_runs_no_ta() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    for uri in [
        "/api/console/assistants/ghost/project",
        "/api/console/assistants/ghost/search-indexes",
        "/api/console/assistants/ghost/skills",
        "/api/console/assistants/ghost/sign-ins",
    ] {
        let (status, body) = call(case.state(), "GET", uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    assert!(case.calls().is_empty(), "an unknown instance runs no ta");
}

/// A `not_found` refusal from `ta` (no user profile) is `404`.
#[tokio::test]
async fn a_missing_profile_is_404() {
    let case = Case::new(
        &[],
        &refuse("not_found: no user profile is set; run `ta config profile set --name <name>`"),
    );
    let (status, body) = call(case.state(), "GET", PROFILE, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["kind"], "not_found");
}

/// A failed read is `502` with an error body, never `{}` or `[]`.
#[tokio::test]
async fn a_failed_read_is_502_not_an_empty_answer() {
    for answer in [
        "printf 'store unreadable\\n' >&2\nexit 1\n",
        "printf '[]'\n",
    ] {
        let case = Case::new(&["izzie"], answer);
        let (status, body) = call(
            case.state(),
            "GET",
            "/api/console/assistants/izzie/skills",
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{answer}: {body}");
        assert_eq!(body["kind"], "ta_failed", "{answer}");
        assert!(body.get("skills").is_none(), "no list on a failure: {body}");
    }
}

#[tokio::test]
async fn a_malformed_put_is_400_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    for bad in [
        "not json",
        r#"{"project_dir": "/work/x"}"#,
        r#"{"project_dir": "/work/x", "revision": "r", "extra": 1}"#,
    ] {
        let (status, body) = call(case.state(), "PUT", PROJECT, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    assert!(
        case.calls().is_empty(),
        "ta must not run on a malformed body"
    );
}

#[tokio::test]
async fn a_malformed_patch_is_400_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    for bad in [
        "[]",
        r#"{"name": "Sam"}"#,
        r#"{"revision": "r"}"#,
        r#"{"revision": "r", "name": 5}"#,
        r#"{"revision": "r", "created_at": "x"}"#,
    ] {
        let (status, body) = call(case.state(), "PATCH", PROFILE, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    assert!(
        case.calls().is_empty(),
        "ta must not run on a malformed body"
    );
}

/// Status, content type and body of `GET uri`, with no JSON parse, so a
/// text/plain proxy refusal is a failed assertion, not a panic.
async fn raw_get(state: AppState, uri: &str) -> (StatusCode, String, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", host)
        .body(Body::empty())
        .expect("request");
    let resp = router.oneshot(req).await.expect("router response");
    let status = resp.status();
    let kind = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, kind, String::from_utf8_lossy(&bytes).into_owned())
}

/// #14063 acceptance case: on 0.14.4 these paths had no route, so matchit fell
/// through to `/api/{service}/{*path}` with `service = "console"` and the
/// proxy answered `400 text/plain "reserved service key"`. Each must now reach
/// its `ta settings` verb and answer JSON.
#[tokio::test]
async fn the_native_app_paths_are_not_the_proxys_reserved_key_refusal() {
    let answer = json!({"instance": "izzie", "marker": "fixture"});
    for (uri, expected) in [
        (PROFILE, words(&["settings", "profile", "get"])),
        (
            "/api/console/assistants/izzie/sign-ins",
            words(&["settings", "sign-ins", "get", "--assistant", "izzie"]),
        ),
        // A second assistant, named like a proxied service key.
        (
            "/api/console/assistants/search/sign-ins",
            words(&["settings", "sign-ins", "get", "--assistant", "search"]),
        ),
    ] {
        let case = Case::new(&["izzie", "search"], &respond(&answer));
        let (status, kind, body) = raw_get(case.state(), uri).await;
        assert!(!body.contains("reserved service key"), "{uri}: {body}");
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert!(kind.starts_with("application/json"), "{uri}: {kind}");
        assert_eq!(case.calls(), vec![expected], "{uri}");
    }
}

/// `settings/profile` is a global route, never an instance: even with a home
/// named `settings`, it runs `ta settings profile get` with no `--assistant`.
#[tokio::test]
async fn settings_profile_is_never_read_as_an_instance_id() {
    let case = Case::new(&["settings"], &respond(&json!({"revision": "p1"})));
    let (status, _, body) = raw_get(case.state(), PROFILE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(case.calls(), vec![words(&["settings", "profile", "get"])]);
}
