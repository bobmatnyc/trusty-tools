//! The memory browser of one assistant (#14068): list and read, no write.
//!
//! Why: the owner reads what an assistant remembers. `ta` decides which
//! palace is the assistant's own and which drawers may be shown; the console
//! has no Cargo edge on trusty-assistants (ruling Df0), so each route runs
//! one `ta settings memory` verb.
//! What: [`routes`] mounts `GET …/{id}/memory` and `GET
//! …/{id}/memory/{drawer_id}`. The gated-listener check and the owner rule
//! are the caller's (`config_routes::router`). The list's `state` is `ok`,
//! `truncated` or `empty`; a missing palace is `404` with kind
//! `palace_missing`, a palace that is not the assistant's own `409`
//! `palace_refused`, no answer from memory `503`, a slow one `504`. An answer
//! without its fields is `502`, never an empty list.
//! Test: `tests/assistants_memory.rs`, `config_access_tests.rs`.

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tracing::warn;

use super::config_routes::instance_value;
use crate::server::AppState;

/// The memory routes; `config_routes::router` puts the owner rule over them.
/// Test: `config_access_tests::every_assistants_route_is_classified`.
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/console/assistants/{id}/memory", get(list))
        .route("/api/console/assistants/{id}/memory/{drawer_id}", get(one))
}

/// `GET /api/console/assistants/{id}/memory` — `{instance, palace, state,
/// limit, drawers: [{drawer_id, preview, created_at, drawer_type, tags}]}`.
/// Test: `each_list_state_is_served`, `each_failure_has_its_own_status_and_no_list`,
/// `an_answer_without_its_fields_is_502`.
pub async fn list(State(state): State<AppState>, AxumPath(raw_id): AxumPath<String>) -> Response {
    match instance_value(&state, &raw_id, "memory", "list", &[]).await {
        Ok(value) if is_list(&value) => Json(value).into_response(),
        Ok(_) => unusable(&raw_id),
        Err(response) => response,
    }
}

/// `GET /api/console/assistants/{id}/memory/{drawer_id}` — `{instance,
/// palace, drawer}`, the drawer's text in full.
///
/// What: an id that is not a hyphenated UUID is `400` before `ta` runs; an id
/// the palace does not show is `404` with kind `not_found`.
/// Test: `a_drawer_opens_by_id`, `a_bad_drawer_id_is_400_and_runs_no_ta`,
/// `an_answer_without_its_fields_is_502`.
pub async fn one(
    State(state): State<AppState>,
    AxumPath((raw_id, drawer_id)): AxumPath<(String, String)>,
) -> Response {
    if !is_drawer_id(&drawer_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "the drawer id is not valid", "kind": "invalid", "instance": raw_id,
            })),
        )
            .into_response();
    }
    let rest = [("--drawer", drawer_id.as_str())];
    match instance_value(&state, &raw_id, "memory", "get", &rest).await {
        Ok(value) if value["drawer"]["content"].is_string() => Json(value).into_response(),
        Ok(_) => unusable(&raw_id),
        Err(response) => response,
    }
}

/// Whether `value` is a list whose state agrees with its rows.
fn is_list(value: &Value) -> bool {
    let Some(rows) = value["drawers"].as_array() else {
        return false;
    };
    match value["state"].as_str() {
        Some("empty") => rows.is_empty(),
        Some("ok") => !rows.is_empty(),
        Some("truncated") => true,
        _ => false,
    }
}

/// 36 characters, hyphens at a UUID's places and hex digits elsewhere.
fn is_drawer_id(raw: &str) -> bool {
    raw.len() == 36
        && raw.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The `502` for an answer of `ta` that lacks its fields.
fn unusable(raw_id: &str) -> Response {
    // #14068: the answer may hold memory text, so it is not logged.
    warn!(
        instance = raw_id,
        "assistants: ta settings memory answered without its fields"
    );
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": "ta settings memory failed; see the console log",
            "kind": "ta_failed",
            "instance": raw_id,
        })),
    )
        .into_response()
}
