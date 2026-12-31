//! The owner-made project routes the native app calls (#14069).
//!
//! Why: the owner makes and curates projects by hand; `ta` keeps the one
//! owner list, and the console has no Cargo edge on trusty-assistants
//! (ruling Df0), so each route runs one `ta settings projects` verb.
//! What: [`routes`] mounts, on the static path
//! `/api/console/assistants/settings/projects` (never read as an instance
//! id): `GET` the list `{"projects": [...]}`, `POST {id}` one bare project,
//! and `PATCH {action, id?, revision?, ...}` one owner action answering the
//! full changed project. `PATCH` carries [`require_plan_writer`]; the gated
//! listener check and the owner rule on every method (#14320) are the
//! caller's (`config_routes::router`). Refusals map as
//! in `config_routes::refusal_status`: stale `409`, duplicate `409`, unknown
//! id or instance `404`, a bad root or body `400`.
//! Test: `tests/assistants_projects.rs`.

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::warn;

use super::config_routes::{MAX_CONFIG_BODY_BYTES, global_verb, log_write};
use super::write_guard::{PlanWriteGuard, require_plan_writer};
use crate::server::AppState;

/// The one path every owner project route serves.
pub const PROJECTS_PATH: &str = "/api/console/assistants/settings/projects";

/// The `PATCH` body keys taken as text, with their `ta` flags.
const TEXT_FIELDS: [(&str, &str); 6] = [
    ("action", "--action"),
    ("id", "--id"),
    ("revision", "--revision"),
    ("title", "--title"),
    ("path", "--path"),
    ("assistant", "--assistant"),
];

/// The project routes; `PATCH` behind the owner write guard.
/// Test: `the_list_is_served_and_settings_is_never_an_instance`,
/// `a_write_without_the_owner_is_403_and_runs_no_ta`.
pub(super) fn routes(guard: PlanWriteGuard) -> Router<AppState> {
    let limit = || DefaultBodyLimit::max(MAX_CONFIG_BODY_BYTES);
    Router::new().route(
        PROJECTS_PATH,
        get(list).merge(post(one).layer(limit())).merge(
            patch(update)
                .layer(limit())
                .route_layer(from_fn_with_state(guard, require_plan_writer)),
        ),
    )
}

/// `GET …/settings/projects` — `{"projects": [<project>, ...]}`, hidden
/// projects included and flagged.
///
/// What: an answer with no `projects` array is `502`, never an empty list.
/// Test: `the_list_is_served_and_settings_is_never_an_instance`,
/// `a_failed_list_is_502_never_an_empty_list`.
pub async fn list(State(state): State<AppState>) -> Response {
    match global_verb(&state, "projects", "list", &[]).await {
        Ok(value) if value.get("projects").is_some_and(Value::is_array) => {
            Json(value).into_response()
        }
        Ok(_) => {
            warn!("assistants: ta settings projects list answered no projects array");
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "ta settings projects failed; see the console log",
                    "kind": "ta_failed",
                    "instance": null,
                })),
            )
                .into_response()
        }
        Err(response) => response,
    }
}

/// The body of `POST …/settings/projects`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OneBody {
    id: String,
}

/// `POST …/settings/projects {id}` — the bare project.
///
/// What: a body other than `{"id": "<text>"}` is `400` before `ta` runs; an
/// unknown id is `404`.
/// Test: `one_project_is_read_by_id`, `an_unknown_id_is_404`,
/// `a_malformed_body_is_400_invalid_before_ta_runs`.
pub async fn one(State(state): State<AppState>, body: Bytes) -> Response {
    let parsed: OneBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(e) => return invalid(format!("the body must be {{\"id\": \"<text>\"}}: {e}")),
    };
    serve(global_verb(&state, "projects", "get", &[("--id", parsed.id.as_str())]).await)
}

/// `PATCH …/settings/projects {action, id?, revision?, ...}` — one owner
/// action; the full changed project with its new revision.
///
/// What: the body is a JSON object of [`TEXT_FIELDS`] strings and an
/// optional `roots` array of strings (for `create`); anything else is `400`
/// before `ta` runs. `ta` checks the action and its fields.
/// Test: `each_action_passes_its_flags`, `a_stale_revision_is_409`,
/// `a_duplicate_root_is_409`, `a_bad_root_is_400`,
/// `a_malformed_body_is_400_invalid_before_ta_runs`.
pub async fn update(State(state): State<AppState>, body: Bytes) -> Response {
    let fields: Map<String, Value> = match serde_json::from_slice(&body) {
        Ok(fields) => fields,
        Err(e) => return invalid(format!("the body must be a JSON object: {e}")),
    };
    let (texts, roots) = match patch_flags(&fields) {
        Ok(found) => found,
        Err(reason) => return invalid(reason),
    };
    let mut rest: Vec<(&str, &str)> = texts;
    if let Some(roots) = roots.as_deref() {
        rest.push(("--roots", roots));
    }
    let response = serve(global_verb(&state, "projects", "set", &rest).await);
    log_write(None, "projects", &response);
    response
}

/// A `PATCH` body's `--flag value` pairs and its `roots` as JSON text.
type PatchFlags<'a> = (Vec<(&'static str, &'a str)>, Option<String>);

/// The `--flag value` pairs of a `PATCH` body, and its `roots` as JSON text.
///
/// # Errors
///
/// A message for a missing `action`, an unknown key, a text field that is
/// not a string, or a `roots` that is not an array of strings.
fn patch_flags(fields: &Map<String, Value>) -> Result<PatchFlags<'_>, String> {
    if !fields.get("action").is_some_and(Value::is_string) {
        return Err("the body needs an `action` string".into());
    }
    for key in fields.keys() {
        if key != "roots" && !TEXT_FIELDS.iter().any(|(k, _)| *k == key.as_str()) {
            return Err(format!("`{key}` is not a project field"));
        }
    }
    let mut rest = Vec::new();
    for (key, flag) in TEXT_FIELDS {
        if let Some(value) = fields.get(key) {
            let value = value
                .as_str()
                .ok_or_else(|| format!("`{key}` must be a string"))?;
            rest.push((flag, value));
        }
    }
    let roots = match fields.get("roots") {
        None => None,
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            Some(Value::Array(items.clone()).to_string())
        }
        Some(_) => return Err("`roots` must be an array of path strings".into()),
    };
    Ok((rest, roots))
}

/// #14069: the `400` for a body refused before `ta` runs, with the
/// `{error, kind, instance}` shape every other refusal carries.
/// Test: `a_malformed_body_is_400_invalid_before_ta_runs`.
fn invalid(message: impl Into<String>) -> Response {
    let body = json!({ "error": message.into(), "kind": "invalid", "instance": null });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

/// Serve a verb's object, or its error response.
fn serve(result: Result<Value, Response>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(response) => response,
    }
}
