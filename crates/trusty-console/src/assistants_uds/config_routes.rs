//! The configuration routes the native app calls (#14063).
//!
//! Why: the native Mac app reads and edits an instance's project folder, its
//! search indexes, project skills and sign-ins, and the user profile, through
//! these routes; without them each answers `404`. `ta` owns that data and the
//! console has no Cargo edge on trusty-assistants (ruling Df0), so each route
//! runs one `ta settings` verb, as the plan routes run `ta plan`.
//! #14068 adds the memory browser (`memory_routes`); #14066 the channels.
//! What: [`router`] mounts `GET`/`PUT …/{id}/project`, `GET …/{id}/search-indexes`,
//! `GET …/{id}/skills`, `GET …/{id}/sign-ins`, `GET`/`PUT …/{id}/channels`
//! and `GET`/`PATCH …/assistants/settings/profile`, all behind a gated listener and
//! [`require_owner_access`] (#14320), the writes also behind
//! [`require_plan_writer`]. An instance route first checks the id is
//! listed ([`listed_instance`]). A refusal's message leads with its kind,
//! which [`refusal_status`] maps to a status.
//! Test: `tests/assistants_config.rs`, `config_access_tests.rs`.

use std::ffi::OsString;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use super::InstanceId;
use super::plans::listed_instance;
use super::plans_cli::{TaFailure, run_ta, run_ta_with};
use super::routes::error;
use super::write_guard::{PlanWriteGuard, require_owner_access, require_plan_writer};
use crate::routes::origin_guard::WriteOrigins;
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

/// Largest write body read; past it the request is `413`.
pub const MAX_CONFIG_BODY_BYTES: usize = 16 * 1024;

/// Largest channels save read (#14066): a list the get serves must save back
/// unchanged, and the largest list `ta` validates is about 7.8 MB. `ta`
/// reads at most the same from stdin (`settings::channels::MAX_BINDINGS_BYTES`).
pub const MAX_CHANNELS_BODY_BYTES: usize = 8 * 1024 * 1024;

/// The profile fields a `PATCH` may change, as `ta settings profile set` flags.
const PROFILE_FLAGS: [(&str, &str); 5] = [
    ("name", "--name"),
    ("email", "--email"),
    ("timezone", "--timezone"),
    ("location", "--location"),
    ("preferred_model", "--preferred-model"),
];

/// The configuration routes, each refused on an ungated listener.
///
/// What: every route, reads included, carries [`require_owner_access`]
/// (#14320): the owner's whois login on the tailnet, the console's own
/// `Origin` or its page's read header elsewhere. It is a layer over the
/// router, so a route added here has it. `PUT …/project` and the `PATCH`es
/// also carry [`require_plan_writer`], which takes no read header.
/// #14063: unrouted, these paths fell through to `/api/{service}/{*path}` and
/// the proxy answered `400 "reserved service key"` (`proxy/routes.rs`).
/// Test: `a_write_without_the_consoles_origin_is_403_and_runs_no_ta`,
/// `the_native_app_paths_are_not_the_proxys_reserved_key_refusal`,
/// `settings_profile_is_never_read_as_an_instance_id`,
/// `config_access_tests::every_assistants_route_is_classified`.
pub(crate) fn router(
    self_origins: WriteOrigins,
    owner_login: Option<Arc<str>>,
) -> Router<AppState> {
    let guard = PlanWriteGuard {
        origins: self_origins,
        owner_login,
    };
    let write = || from_fn_with_state(guard.clone(), require_plan_writer);
    let limit = || DefaultBodyLimit::max(MAX_CONFIG_BODY_BYTES);
    Router::new()
        .route(
            "/api/console/assistants/{id}/project",
            get(project_get).merge(
                axum::routing::put(project_put)
                    .layer(limit())
                    .route_layer(write()),
            ),
        )
        .route(
            "/api/console/assistants/{id}/search-indexes",
            get(indexes_get),
        )
        .route("/api/console/assistants/{id}/skills", get(skills_get))
        .route("/api/console/assistants/{id}/sign-ins", get(sign_ins_get))
        .route(
            "/api/console/assistants/{id}/channels",
            get(channels_get).merge(
                axum::routing::put(channels_put)
                    .layer(DefaultBodyLimit::max(MAX_CHANNELS_BODY_BYTES))
                    .route_layer(write()),
            ),
        )
        .route(
            "/api/console/assistants/settings/profile",
            get(profile_get).merge(
                axum::routing::patch(profile_patch)
                    .layer(limit())
                    .route_layer(write()),
            ),
        )
        .merge(super::project_routes::routes(guard.clone())) // #14069
        .merge(super::memory_routes::routes()) // #14068
        .merge(super::okg_routes::routes()) // #14392
        .merge(super::contacts_routes::routes(guard.clone())) // #14462
        // #14320: one rule over every route above.
        .route_layer(from_fn_with_state(guard.clone(), require_owner_access))
        .route_layer(from_fn(require_gated_listener))
}

/// Refuse with `403` a request no gated listener admitted.
// #14063: the check `ask_route::require_gated_listener` makes; that file is at its cap.
async fn require_gated_listener(req: Request, next: Next) -> Response {
    if req.extensions().get::<AdmittedBy>().is_none() {
        warn!(
            path = req.uri().path(),
            "assistants: refused a config request no gated listener admitted"
        );
        return error(
            StatusCode::FORBIDDEN,
            "the assistants routes are served only on the loopback or tailnet-gated listener",
        );
    }
    next.run(req).await
}

/// `ta settings <family> <verb>` arguments, with `--assistant <id>` when given.
fn settings_args(
    family: &str,
    verb: &str,
    id: Option<&InstanceId>,
    rest: &[(&str, &str)],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["settings", family, verb]
        .into_iter()
        .map(OsString::from)
        .collect();
    if let Some(id) = id {
        args.extend([OsString::from("--assistant"), OsString::from(id.as_str())]);
    }
    for (flag, value) in rest {
        args.extend([OsString::from(*flag), OsString::from(*value)]);
    }
    args
}

/// Run one verb for a listed instance; its JSON object.
// #14068: apart from `instance_verb`, for the memory routes' answer check.
pub(super) async fn instance_value(
    state: &AppState,
    raw_id: &str,
    family: &str,
    verb: &str,
    rest: &[(&str, &str)],
) -> Result<Value, Response> {
    instance_value_with(state, raw_id, family, verb, rest, None).await
}

/// [`instance_value`] with `input` on `ta`'s stdin (#14066).
async fn instance_value_with(
    state: &AppState,
    raw_id: &str,
    family: &str,
    verb: &str,
    rest: &[(&str, &str)],
    input: Option<Bytes>,
) -> Result<Value, Response> {
    let (id, root) = listed_instance(state, raw_id).await?;
    let args = settings_args(family, verb, Some(&id), rest);
    let bin = state.assistants_ta_bin();
    run_ta_with(bin.as_deref(), &root, &args, input)
        .await
        .map_err(|failure| failure_response(Some(&id), family, failure))
}

/// Run one verb for a listed instance and serve its JSON object.
async fn instance_verb(
    state: &AppState,
    raw_id: &str,
    family: &str,
    verb: &str,
    rest: &[(&str, &str)],
) -> Response {
    serve(instance_value(state, raw_id, family, verb, rest).await)
}

/// A verb's JSON object, or its error response.
fn serve(answer: Result<Value, Response>) -> Response {
    match answer {
        Ok(value) => Json(value).into_response(),
        Err(response) => response,
    }
}

/// `GET /api/console/assistants/{id}/project` — `{revision, instance,
/// project_dir, state, claimed_by}`.
/// Test: `project_get_serves_what_ta_prints`.
pub async fn project_get(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    instance_verb(&state, &raw_id, "project", "get", &[]).await
}

/// The body of `PUT …/{id}/project`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectBody {
    project_dir: String,
    revision: String,
}

/// `PUT /api/console/assistants/{id}/project` — set the project folder.
///
/// What: the body is `{project_dir, revision}`; a malformed one is `400`
/// before `ta` runs. `200` with the new view; a stale revision or a folder
/// another instance claims is `409`.
/// Test: `project_put_passes_the_dir_and_revision`, `a_stale_revision_is_409`,
/// `a_claimed_folder_is_409`, `a_malformed_put_is_400_before_ta_runs`.
pub async fn project_put(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let parsed: ProjectBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("the body must be {{\"project_dir\", \"revision\"}}: {e}"),
            );
        }
    };
    let rest = [
        ("--project-dir", parsed.project_dir.as_str()),
        ("--revision", parsed.revision.as_str()),
    ];
    let response = instance_verb(&state, &raw_id, "project", "set", &rest).await;
    log_write(Some(raw_id.as_str()), "project", &response);
    response
}

/// `GET /api/console/assistants/{id}/search-indexes` — `{instance,
/// project_dir, indexes: [{index_id, root_path, state, pinned, chunk_count}]}`.
/// Test: `each_read_runs_its_ta_verb`.
pub async fn indexes_get(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    instance_verb(&state, &raw_id, "search-indexes", "get", &[]).await
}

/// `GET /api/console/assistants/{id}/skills` — `{instance, project_dir,
/// skills: [{name, description, source, path}]}`.
/// Test: `each_read_runs_its_ta_verb`.
pub async fn skills_get(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    instance_verb(&state, &raw_id, "skills", "get", &[]).await
}

/// `GET /api/console/assistants/{id}/sign-ins` — `{instance, accounts:
/// [{provider, identity, state, cause}]}`.
/// Test: `each_read_runs_its_ta_verb`.
pub async fn sign_ins_get(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    instance_verb(&state, &raw_id, "sign-ins", "get", &[]).await
}

/// `GET /api/console/assistants/{id}/channels` — `{instance, revision,
/// entries: [{id, title, detail, enabled, send_enabled, receive_enabled}],
/// bindings, inert_overlays}` (#14066).
/// Test: `channels_get_and_put_run_their_ta_verbs`.
pub async fn channels_get(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    instance_verb(&state, &raw_id, "channels", "get", &[]).await
}

/// The body of `PUT …/{id}/channels`: the whole list, as the get served it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelsBody {
    revision: String,
    bindings: Vec<Value>,
}

/// `PUT /api/console/assistants/{id}/channels` — replace the bindings.
///
/// What: the body is `{revision, bindings: [...]}`, at most
/// [`MAX_CHANNELS_BODY_BYTES`]; a malformed one is `400` before `ta` runs.
/// The bindings go to `ta` on stdin, never as an argument. `ta` checks each
/// binding and the revision: `200` with
/// the new view, `400` for a binding it refuses or the generic `assistant`,
/// `409` for a stale revision. Nothing is sent and no grant is made.
/// Test: `channels_get_and_put_run_their_ta_verbs`,
/// `a_malformed_channels_put_is_400_before_ta_runs`,
/// `a_near_limit_list_the_get_serves_saves_back`.
pub async fn channels_put(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let parsed: ChannelsBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("the body must be {{\"revision\", \"bindings\": [...]}}: {e}"),
            );
        }
    };
    let bindings = Bytes::from(Value::Array(parsed.bindings).to_string());
    let rest = [("--revision", parsed.revision.as_str())];
    let answer =
        instance_value_with(&state, &raw_id, "channels", "set", &rest, Some(bindings)).await;
    let response = serve(answer);
    log_write(Some(raw_id.as_str()), "channels", &response);
    response
}

/// Run one instance-free `ta settings <family>` verb; its JSON object.
// #14069: shared by the profile and the owner project routes.
pub(super) async fn global_verb(
    state: &AppState,
    family: &str,
    verb: &str,
    rest: &[(&str, &str)],
) -> Result<Value, Response> {
    let root = state
        .assistants_root()
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let bin = state.assistants_ta_bin();
    let args = settings_args(family, verb, None, rest);
    run_ta(bin.as_deref(), &root, &args)
        .await
        .map_err(|failure| failure_response(None, family, failure))
}

/// Run one `ta settings profile` verb and serve its JSON object.
async fn profile_verb(state: &AppState, verb: &str, rest: &[(&str, &str)]) -> Response {
    match global_verb(state, "profile", verb, rest).await {
        Ok(value) => Json(value).into_response(),
        Err(response) => response,
    }
}

/// `GET /api/console/assistants/settings/profile` — `{revision, name, email,
/// timezone, location, preferred_model, created_at}`.
/// Test: `each_read_runs_its_ta_verb`.
pub async fn profile_get(State(state): State<AppState>) -> Response {
    profile_verb(&state, "get", &[]).await
}

/// `PATCH /api/console/assistants/settings/profile` — change some fields.
///
/// What: the body is a JSON object of string values: `revision` and one or
/// more of [`PROFILE_FLAGS`]; anything else is `400` before `ta` runs. Only
/// the fields given are passed. `200` with the new profile; a stale revision
/// is `409`.
/// Test: `profile_patch_passes_only_the_given_fields`,
/// `a_malformed_patch_is_400_before_ta_runs`.
pub async fn profile_patch(State(state): State<AppState>, body: Bytes) -> Response {
    let fields: Map<String, Value> = match serde_json::from_slice(&body) {
        Ok(fields) => fields,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("the body must be a JSON object: {e}"),
            );
        }
    };
    let rest = match patch_flags(&fields) {
        Ok(rest) => rest,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    let response = profile_verb(&state, "set", &rest).await;
    log_write(None, "profile", &response);
    response
}

/// The `--flag value` pairs of a profile patch body, `--revision` first.
///
/// # Errors
///
/// A message for a missing revision, an unknown key, a value that is not a
/// string, or a body that changes nothing.
fn patch_flags(fields: &Map<String, Value>) -> Result<Vec<(&'static str, &str)>, String> {
    let revision = text(fields, "revision").ok_or("the body needs a `revision`")??;
    let mut rest = vec![("--revision", revision)];
    for key in fields.keys() {
        if key != "revision" && !PROFILE_FLAGS.iter().any(|(k, _)| *k == key.as_str()) {
            return Err(format!("`{key}` is not a profile field"));
        }
    }
    for (key, flag) in PROFILE_FLAGS {
        if let Some(value) = text(fields, key) {
            rest.push((flag, value?));
        }
    }
    if rest.len() == 1 {
        return Err("the body changes no profile field".into());
    }
    Ok(rest)
}

/// The string at `key`, `None` when absent, or why it is not a string.
fn text<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<Result<&'a str, String>> {
    fields.get(key).map(|v| {
        v.as_str()
            .ok_or_else(|| format!("`{key}` must be a string"))
    })
}

/// The status of a refusal whose message leads with `kind: `, and the
/// message without it.
///
/// What: `stale_revision`, `claimed` and `duplicate` are `409`, `not_found` `404`,
/// `unavailable` `503`; #14068: `palace_missing` is `404`, `palace_refused`
/// `409`, `timeout` `504`; `invalid`, and a message with no known kind, `400`
/// (`trusty-assistants/src/settings/mod.rs` `SettingsError`).
/// Test: `a_stale_revision_is_409`, `a_claimed_folder_is_409`.
fn refusal_status(message: &str) -> (StatusCode, &'static str, &str) {
    let (kind, rest) = message.split_once(": ").unwrap_or(("", message));
    match kind {
        "stale_revision" => (StatusCode::CONFLICT, "stale_revision", rest),
        "claimed" => (StatusCode::CONFLICT, "claimed", rest),
        "duplicate" => (StatusCode::CONFLICT, "duplicate", rest), // #14069
        "not_found" => (StatusCode::NOT_FOUND, "not_found", rest),
        "unavailable" => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", rest),
        // #14068: the memory verbs' refusals.
        "palace_missing" => (StatusCode::NOT_FOUND, "palace_missing", rest),
        "palace_refused" => (StatusCode::CONFLICT, "palace_refused", rest),
        "timeout" => (StatusCode::GATEWAY_TIMEOUT, "timeout", rest),
        "invalid" => (StatusCode::BAD_REQUEST, "invalid", rest),
        _ => (StatusCode::BAD_REQUEST, "refused", message),
    }
}

/// What the log says of `failure`.
///
/// What: the memory family's exit status only (#14068): its stderr is not
/// logged, so no memory text can be.
/// Test: `tests::a_memory_failure_is_logged_without_its_stderr`.
fn log_detail(family: &str, failure: &TaFailure) -> String {
    match failure {
        TaFailure::Failed { code, .. } if family == "memory" => {
            format!("exit {code:?}, stderr withheld")
        }
        other => format!("{other:?}"),
    }
}

/// Map a [`TaFailure`] to a status and a body naming no path.
///
/// What: no binary `503`; a refusal per [`refusal_status`]; a timeout `504`;
/// a failed start, a failed run or bad output `502`. A failed read is never
/// an empty answer. Details that may name a path go to the log.
/// Test: `a_failed_read_is_502_not_an_empty_answer`.
fn failure_response(id: Option<&InstanceId>, family: &str, failure: TaFailure) -> Response {
    let instance = id.map(InstanceId::as_str);
    let (status, kind, message) = match &failure {
        TaFailure::Missing => (
            StatusCode::SERVICE_UNAVAILABLE,
            "ta_missing",
            "the ta binary was not found beside the console or on PATH".to_owned(),
        ),
        TaFailure::Refused(message) => {
            let (status, kind, rest) = refusal_status(message);
            (status, kind, rest.to_owned())
        }
        TaFailure::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "ta did not finish in time".to_owned(),
        ),
        TaFailure::Spawn(_) | TaFailure::Failed { .. } | TaFailure::BadOutput(_) => {
            warn!(instance = instance.unwrap_or("-"), family, failure = %log_detail(family, &failure), "assistants: ta settings failed");
            (
                StatusCode::BAD_GATEWAY,
                "ta_failed",
                format!("ta settings {family} failed; see the console log"),
            )
        }
    };
    (
        status,
        Json(json!({ "error": message, "kind": kind, "instance": instance })),
    )
        .into_response()
}

/// One `info!` line per config write: instance, family, status. Never a value.
pub(super) fn log_write(raw_id: Option<&str>, family: &str, response: &Response) {
    info!(
        instance = raw_id.unwrap_or("-"),
        family,
        status = response.status().as_u16(),
        "assistants: config write"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memory_failure_is_logged_without_its_stderr() {
        let failure = TaFailure::Failed {
            code: Some(1),
            stderr: "remembered text".into(),
        };
        let logged = log_detail("memory", &failure);
        assert!(!logged.contains("remembered"), "{logged}");
        assert!(log_detail("skills", &failure).contains("remembered"));
    }
}
