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

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

// #14069: the fake `ta` and `call` moved to `support/settings_ta.rs`.
#[path = "support/settings_ta.rs"]
mod settings_ta;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use settings_ta::{Case, PAGE, SELF, call, refuse, respond, words};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

const PROJECT: &str = "/api/console/assistants/izzie/project";
const PROFILE: &str = "/api/console/assistants/settings/profile";

/// A project view as `ta settings project get` prints one (synthetic values).
fn project_view(dir: &str, revision: &str) -> Value {
    json!({"revision": revision, "instance": "izzie", "project_dir": dir,
           "state": "ok", "claimed_by": null})
}

#[tokio::test]
async fn project_get_serves_what_ta_prints() {
    let view = project_view("/work/izzie", "r1");
    let case = Case::new(&["izzie"], &respond(&view));
    let (status, body) = call(case.state(), "GET", PROJECT, None, Some(PAGE)).await;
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
        let (status, body) = call(case.state(), "GET", uri, None, Some(PAGE)).await;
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
        let (status, body) = call(case.state(), "GET", uri, None, Some(PAGE)).await;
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
    let (status, body) = call(case.state(), "GET", PROFILE, None, Some(PAGE)).await;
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
            Some(PAGE),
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
        .header("x-ta-console-read", "1")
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

const CHANNELS: &str = "/api/console/assistants/izzie/channels";

/// A responder that keeps its stdin as the `stdin` note, then prints `answer`.
fn respond_keeping_stdin(answer: &Value) -> String {
    format!("{{ cat; echo; }} > \"$d/stdin\"\n{}", respond(answer))
}

/// #14066: the channels read and save run `ta settings channels get|set`;
/// the save passes the revision as an argument and the bindings on stdin.
#[tokio::test]
async fn channels_get_and_put_run_their_ta_verbs() {
    let view = json!({"instance": "izzie", "revision": "c1", "entries": [],
                      "bindings": [], "inert_overlays": []});
    let case = Case::new(&["izzie"], &respond_keeping_stdin(&view));
    let (status, body) = call(case.state(), "GET", CHANNELS, None, Some(PAGE)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, view);
    let bindings = json!([{"id": "team", "name": "Team", "provider": "slack",
                           "target": "C123456", "enabled": true}]);
    let request = json!({"revision": "c1", "bindings": bindings});
    let (status, body) = call(
        case.state(),
        "PUT",
        CHANNELS,
        Some(&request.to_string()),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        case.calls(),
        vec![
            words(&["settings", "channels", "get", "--assistant", "izzie"]),
            words(&[
                "settings",
                "channels",
                "set",
                "--assistant",
                "izzie",
                "--revision",
                "c1",
            ]),
        ]
    );
    assert_eq!(case.note("stdin"), Some(bindings.to_string()));
}

/// #14066 critic HIGH: a list near the largest `ta` validates (~7.8 MB) is
/// served by the get and saved back unchanged by the put, on stdin.
#[tokio::test]
async fn a_near_limit_list_the_get_serves_saves_back() {
    let long = "a".repeat(243_000);
    let bindings: Vec<Value> = (0..32)
        .map(|n| {
            json!({"id": format!("c{n}"), "name": format!("C{n}"), "provider": "slack",
                   "target": "C123456", "enabled": true, "instructions": long})
        })
        .collect();
    let view = json!({"instance": "izzie", "revision": "c1", "entries": [],
                      "bindings": bindings, "inert_overlays": []});
    let case = Case::new(&["izzie"], &respond_keeping_stdin(&view));
    let (status, served) = call(case.state(), "GET", CHANNELS, None, Some(PAGE)).await;
    assert_eq!(status, StatusCode::OK);
    let request = json!({"revision": served["revision"], "bindings": served["bindings"]});
    let request = request.to_string();
    assert!(
        request.len() > 7_700_000,
        "near the limit: {}",
        request.len()
    );
    let (status, body) = call(case.state(), "PUT", CHANNELS, Some(&request), Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{}", body["error"]);
    assert_eq!(case.note("stdin"), Some(served["bindings"].to_string()));
    assert!(
        case.calls()[1].iter().all(|arg| arg.len() < 1024),
        "no binding is passed as an argument"
    );
}

/// #14066: a body that is not `{revision, bindings: [...]}` is `400` and runs
/// no `ta`; a save `ta` refuses (the generic `assistant`) is `400` with its
/// reason; a write without the console's origin is `403`.
#[tokio::test]
async fn a_malformed_channels_put_is_400_before_ta_runs() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    for bad in [
        "not json",
        r#"{"bindings": []}"#,
        r#"{"revision": "r", "bindings": {}}"#,
        r#"{"revision": "r", "bindings": [], "send": "hi"}"#,
    ] {
        let (status, body) = call(case.state(), "PUT", CHANNELS, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let good = json!({"revision": "r", "bindings": []}).to_string();
    let (status, body) = call(case.state(), "PUT", CHANNELS, Some(&good), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(case.calls().is_empty(), "ta must not run on a refused body");

    let message =
        "the generic `assistant` holds no custom channels; set channels on a named assistant";
    let case = Case::new(&["assistant"], &refuse(&format!("invalid: {message}")));
    let (status, body) = call(
        case.state(),
        "PUT",
        "/api/console/assistants/assistant/channels",
        Some(&good),
        Some(SELF),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["kind"], "invalid");
    assert_eq!(body["error"], message);
}
