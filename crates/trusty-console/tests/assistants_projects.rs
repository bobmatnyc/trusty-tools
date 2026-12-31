//! The owner-made project routes, through the real router (#14069).
//!
//! Why: each route runs `ta settings projects` as a subprocess; these cases
//! prove the argument lists, the refusal mapping (`409`, `404`, `400`), the
//! owner write guard, and that a failed list is an error, never an empty
//! list, with no real `ta` and no user data.
//! What: the fake `ta` of `support/settings_ta.rs`; requests go through the
//! production loopback guard. The tailnet owner rule is
//! `plan_writer_tests::a_project_write_without_the_owner_is_403_on_the_tailnet`.
//! Test: this file IS the test.
#![cfg(unix)]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

#[path = "support/settings_ta.rs"]
mod settings_ta;

use axum::http::StatusCode;
use serde_json::{Value, json};
use settings_ta::{Case, PAGE, SELF, call, refuse, respond, words};

const PROJECTS: &str = "/api/console/assistants/settings/projects";

/// A project as `ta settings projects` prints one (synthetic values).
fn project(id: &str, revision: &str) -> Value {
    json!({"id": id, "title": "Trusty", "hidden": false, "roots": ["/work/trusty"],
           "assistants": ["izzie"], "revision": revision,
           "created_at": "2026-12-22T00:00:00Z", "updated_at": "2026-12-22T00:00:00Z"})
}

/// `PATCH` `body` as the console's own origin; status and body.
async fn patch(case: &Case, body: &Value) -> (StatusCode, Value) {
    call(
        case.state(),
        "PATCH",
        PROJECTS,
        Some(&body.to_string()),
        Some(SELF),
    )
    .await
}

/// `GET` serves the list unchanged, hidden entries included; a home named
/// `settings` is never read as an instance id.
#[tokio::test]
async fn the_list_is_served_and_settings_is_never_an_instance() {
    let mut hidden = project("prj_2", "r1");
    hidden["hidden"] = json!(true);
    let list = json!({"projects": [project("prj_1", "r1"), hidden]});
    let case = Case::new(&["settings"], &respond(&list));
    let (status, body) = call(case.state(), "GET", PROJECTS, None, Some(PAGE)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, list);
    assert_eq!(case.calls(), vec![words(&["settings", "projects", "list"])]);
}

#[tokio::test]
async fn one_project_is_read_by_id() {
    let one = project("prj_1", "r1");
    let case = Case::new(&[], &respond(&one));
    let request = json!({"id": "prj_1"}).to_string();
    let (status, body) = call(case.state(), "POST", PROJECTS, Some(&request), Some(SELF)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, one, "the bare project");
    assert_eq!(
        case.calls(),
        vec![words(&["settings", "projects", "get", "--id", "prj_1"])]
    );
}

/// Each action passes its fields as flags and serves the full project.
#[tokio::test]
async fn each_action_passes_its_flags() {
    let changed = project("prj_1", "r2");
    let cases = [
        (
            json!({"action": "create", "title": "Trusty", "roots": ["/work/trusty"]}),
            words(&[
                "settings",
                "projects",
                "set",
                "--action",
                "create",
                "--title",
                "Trusty",
                "--roots",
                r#"["/work/trusty"]"#,
            ]),
        ),
        (
            json!({"action": "rename", "id": "prj_1", "revision": "r1", "title": "New"}),
            words(&[
                "settings",
                "projects",
                "set",
                "--action",
                "rename",
                "--id",
                "prj_1",
                "--revision",
                "r1",
                "--title",
                "New",
            ]),
        ),
        (
            json!({"action": "add-root", "id": "prj_1", "revision": "r1", "path": "/work/x"}),
            words(&[
                "settings",
                "projects",
                "set",
                "--action",
                "add-root",
                "--id",
                "prj_1",
                "--revision",
                "r1",
                "--path",
                "/work/x",
            ]),
        ),
        (
            json!({"action": "link", "id": "prj_1", "revision": "r1", "assistant": "izzie"}),
            words(&[
                "settings",
                "projects",
                "set",
                "--action",
                "link",
                "--id",
                "prj_1",
                "--revision",
                "r1",
                "--assistant",
                "izzie",
            ]),
        ),
    ];
    for (request, expected) in cases {
        let case = Case::new(&["izzie"], &respond(&changed));
        let (status, body) = patch(&case, &request).await;
        assert_eq!(status, StatusCode::OK, "{request}: {body}");
        assert_eq!(body, changed, "{request}");
        assert_eq!(case.calls(), vec![expected], "{request}");
    }
}

/// A write with no `Origin`, or a foreign one, is `403` and runs no `ta`.
#[tokio::test]
async fn a_write_without_the_owner_is_403_and_runs_no_ta() {
    let case = Case::new(&[], &respond(&project("prj_1", "r1")));
    let body = json!({"action": "hide", "id": "prj_1", "revision": "r1"}).to_string();
    for origin in [None, Some("http://evil.example")] {
        let (status, reply) = call(case.state(), "PATCH", PROJECTS, Some(&body), origin).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin:?}: {reply}");
    }
    assert!(case.calls().is_empty(), "a refused write runs no ta");
}

#[tokio::test]
async fn a_stale_revision_is_409() {
    let case = Case::new(
        &[],
        &refuse(
            "stale_revision: the project list changed since it was read; reload it and try again",
        ),
    );
    let (status, body) = patch(
        &case,
        &json!({"action": "hide", "id": "prj_1", "revision": "old"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["kind"], "stale_revision");
}

#[tokio::test]
async fn a_duplicate_root_is_409() {
    let message = "`/work/x` is already a root of this project";
    let case = Case::new(&[], &refuse(&format!("duplicate: {message}")));
    let request = json!({"action": "add-root", "id": "prj_1", "revision": "r1", "path": "/work/x"});
    let (status, body) = patch(&case, &request).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["kind"], "duplicate");
    assert_eq!(body["error"], message);
}

/// An unknown project id (read or write) or an unknown instance is `404`.
#[tokio::test]
async fn an_unknown_id_is_404() {
    let case = Case::new(&[], &refuse("not_found: there is no project `prj_ghost`"));
    let read = json!({"id": "prj_ghost"}).to_string();
    let (status, body) = call(case.state(), "POST", PROJECTS, Some(&read), Some(SELF)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["kind"], "not_found");
    let case = Case::new(
        &[],
        &refuse("not_found: there is no assistant instance `ghost`"),
    );
    let request = json!({"action": "link", "id": "prj_1", "revision": "r1", "assistant": "ghost"});
    let (status, body) = patch(&case, &request).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_bad_root_is_400() {
    let case = Case::new(
        &[],
        &refuse("invalid: the root `/` is the filesystem root; pick a project folder inside it"),
    );
    let request = json!({"action": "add-root", "id": "prj_1", "revision": "r1", "path": "/"});
    let (status, body) = patch(&case, &request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["kind"], "invalid");
}

#[tokio::test]
async fn a_malformed_body_is_400_invalid_before_ta_runs() {
    let case = Case::new(&[], &respond(&project("prj_1", "r1")));
    for bad in [
        "not json",
        "{}",
        r#"{"id": 5}"#,
        r#"{"id": null}"#,
        r#"{"id": "p", "extra": 1}"#,
    ] {
        let (status, body) = call(case.state(), "POST", PROJECTS, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "POST {bad}: {body}");
        assert_eq!(body["kind"], "invalid", "POST {bad}: {body}");
    }
    for bad in [
        "[]",
        r#"{"id": "prj_1"}"#,
        r#"{"action": 1}"#,
        r#"{"action": null, "id": "prj_1"}"#,
        r#"{"action": "create", "title": "T", "roots": "/a"}"#,
        r#"{"action": "create", "title": "T", "roots": [1]}"#,
        r#"{"action": "hide", "id": "prj_1", "revision": "r", "delete": true}"#,
    ] {
        let (status, body) = call(case.state(), "PATCH", PROJECTS, Some(bad), Some(SELF)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "PATCH {bad}: {body}");
        assert_eq!(body["kind"], "invalid", "PATCH {bad}: {body}");
    }
    assert!(
        case.calls().is_empty(),
        "ta must not run on a malformed body"
    );
}

/// A failed read, a bare array and an object with no `projects` are each
/// `502` with an error body, never an empty list.
#[tokio::test]
async fn a_failed_list_is_502_never_an_empty_list() {
    for answer in [
        "printf 'store unreadable\\n' >&2\nexit 1\n",
        "printf '[]'\n",
        "printf '{}'\n",
    ] {
        let case = Case::new(&[], answer);
        let (status, body) = call(case.state(), "GET", PROJECTS, None, Some(PAGE)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{answer}: {body}");
        assert_eq!(body["kind"], "ta_failed", "{answer}");
        assert!(
            body.get("projects").is_none(),
            "no list on a failure: {body}"
        );
    }
}
