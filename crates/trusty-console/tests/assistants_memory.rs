//! The memory browser routes through the real router, over a fake `ta`
//! (#14068).
//!
//! Why: the page must tell an empty memory from a cut list and from each
//! failure, so every state has its own status or `state`.
//! What: the fake `ta` of `support/settings_ta.rs`. The owner rule on these
//! routes is in `config_access_tests.rs`; which palace and which drawers are
//! shown is `ta`'s (`trusty-assistants/src/settings/memory.rs`).
//! Test: this file IS the test.
#![cfg(unix)]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

#[path = "support/settings_ta.rs"]
mod settings_ta;

use axum::http::StatusCode;
use serde_json::{Value, json};
use settings_ta::{Case, PAGE, call, refuse, respond, words};

const LIST: &str = "/api/console/assistants/izzie/memory";
const DRAWER: &str = "7b0c1f2e-0000-4000-8000-000000000001";

async fn get(case: &Case, uri: &str) -> (StatusCode, Value) {
    call(case.state(), "GET", uri, None, Some(PAGE)).await
}

fn one() -> String {
    format!("{LIST}/{DRAWER}")
}

#[tokio::test]
async fn each_list_state_is_served() {
    let row = json!({"drawer_id": DRAWER, "preview": "Prefers short replies"});
    for (state, drawers) in [
        ("ok", json!([row])),
        ("truncated", json!([row])),
        ("empty", json!([])),
    ] {
        let answer = json!({"instance": "izzie", "palace": "p", "state": state,
                            "limit": 200, "drawers": drawers});
        let case = Case::new(&["izzie"], &respond(&answer));
        let (status, body) = get(&case, LIST).await;
        assert_eq!(status, StatusCode::OK, "{state}: {body}");
        assert_eq!(body, answer, "{state}");
        let want = words(&["settings", "memory", "list", "--assistant", "izzie"]);
        assert_eq!(case.calls(), vec![want], "{state}");
    }
}

#[tokio::test]
async fn a_drawer_opens_by_id() {
    let answer = json!({"instance": "izzie", "palace": "p",
                        "drawer": {"drawer_id": DRAWER, "content": "Prefers short replies"}});
    let case = Case::new(&["izzie"], &respond(&answer));
    let (status, body) = get(&case, &one()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, answer);
    let args = [
        "settings",
        "memory",
        "get",
        "--assistant",
        "izzie",
        "--drawer",
        DRAWER,
    ];
    assert_eq!(case.calls(), vec![words(&args)]);
}

/// The kinds are those of `SettingsError` in trusty-assistants.
#[tokio::test]
async fn each_failure_has_its_own_status_and_no_list() {
    for (answer, status, kind) in [
        (
            refuse("palace_missing: no palace yet"),
            404,
            "palace_missing",
        ),
        (refuse("palace_refused: not its own"), 409, "palace_refused"),
        (refuse("unavailable: no answer"), 503, "unavailable"),
        (refuse("timeout: no answer in time"), 504, "timeout"),
        (refuse("not_found: no such drawer"), 404, "not_found"),
        ("printf 'x' >&2\nexit 1\n".to_owned(), 502, "ta_failed"),
    ] {
        for uri in [LIST.to_owned(), one()] {
            let case = Case::new(&["izzie"], &answer);
            let (got, body) = get(&case, &uri).await;
            assert_eq!(got.as_u16(), status, "{uri} {kind}: {body}");
            assert_eq!(body["kind"], kind, "{uri}: {body}");
            assert!(body.get("drawers").is_none(), "{uri} {kind}: {body}");
            assert!(body.get("drawer").is_none(), "{uri} {kind}: {body}");
        }
    }
}

#[tokio::test]
async fn an_answer_without_its_fields_is_502() {
    for answer in [
        json!({}),
        json!({"state": "ok"}),
        json!({"drawers": []}),
        json!({"state": "ok", "drawers": []}),
        json!({"state": "empty", "drawers": [{"preview": "x"}]}),
        json!({"drawer": null}),
    ] {
        for uri in [LIST.to_owned(), one()] {
            let case = Case::new(&["izzie"], &respond(&answer));
            let (status, body) = get(&case, &uri).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri} {answer}: {body}");
            assert_eq!(body["kind"], "ta_failed", "{uri} {answer}");
        }
    }
}

#[tokio::test]
async fn a_bad_drawer_id_is_400_and_runs_no_ta() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    for bad in ["--help", "nope", "7b0c1f2e00004000800000000000000001"] {
        let (status, body) = get(&case, &format!("{LIST}/{bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    assert!(case.calls().is_empty(), "ta must not run on a bad id");
}

#[tokio::test]
async fn an_unknown_instance_is_404_and_runs_no_ta() {
    let case = Case::new(&["izzie"], &respond(&json!({})));
    let ghost = "/api/console/assistants/ghost/memory";
    for uri in [ghost.to_owned(), format!("{ghost}/{DRAWER}")] {
        let (status, body) = get(&case, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    assert!(case.calls().is_empty(), "an unknown instance runs no ta");
}
