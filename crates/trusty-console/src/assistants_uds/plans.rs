//! The plan routes under `/api/console/assistants/{id}/plans` (#12865).
//!
//! Why: the Scheduled Tasks page (#12866) and the chat prototype's drawer
//! list, add, pause, resume and delete an assistant's plans. `ta` owns the
//! plan store, so every route runs a `ta plan` verb as a subprocess.
//! What: `GET` lists, `POST` creates, `DELETE …/{plan_id}` deletes, and
//! `POST …/{plan_id}/pause|resume|edit` change one plan. Each validates the
//! instance id and refuses an id `ta list` does not name, as `/turns` does.
//! A verb on one plan first checks, through `ta plan list`, that the plan
//! belongs to this assistant. `ask_route::router` mounts them behind the
//! gated-listener layer and puts the writes behind the same-origin guard.
//! Test: `tests/assistants_plans.rs`.

use std::ffi::OsString;
use std::path::PathBuf;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tracing::{info, warn};

use super::InstanceId;
use super::plans_cli::{
    CreateBody, EditBody, TaFailure, add_args, edit_args, hide_error_paths, resolve_ta, run_ta,
    valid_plan_id,
};
use super::routes::{blocking, error, instances_or_500, unknown_instance};
use crate::server::AppState;

/// Largest create or edit body read; past it the request is `413`.
pub const MAX_PLAN_BODY_BYTES: usize = 64 * 1024;

/// The instance and the assistants root, once the id is valid and listed.
// #14063: also the config routes' instance check.
pub(super) async fn listed_instance(
    state: &AppState,
    raw_id: &str,
) -> Result<(InstanceId, PathBuf), Response> {
    let id = InstanceId::parse(raw_id).map_err(|reason| error(StatusCode::BAD_REQUEST, reason))?;
    let root = state
        .assistants_root()
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let (work_id, work_root) = (id.clone(), root.clone());
    blocking(move || {
        let available = instances_or_500(&work_root)?;
        if available.contains(&work_id) {
            Ok(())
        } else {
            Err(unknown_instance(&work_id, &available))
        }
    })
    .await?;
    Ok((id, root))
}

/// Run one `ta` verb for `id`; the JSON object, its stored errors with no
/// local path (#12800), or the mapped error response.
async fn ta(
    state: &AppState,
    id: &InstanceId,
    root: &std::path::Path,
    verb: &'static str,
    args: &[OsString],
) -> Result<Value, Response> {
    let bin = state.assistants_ta_bin();
    let mut answer = run_ta(bin.as_deref(), root, args)
        .await
        .map_err(|failure| failure_response(id, verb, failure))?;
    hide_error_paths(&mut answer, root);
    Ok(answer)
}

/// The arguments of `ta plan list --assistant <id> --json`.
fn list_args(id: &InstanceId) -> Vec<OsString> {
    ["plan", "list", "--assistant", id.as_str(), "--json"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

/// The `plans` array of a `ta plan list --json` object.
fn plans_of(id: &InstanceId, listed: &Value) -> Result<Vec<Value>, Response> {
    listed
        .get("plans")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            failure_response(id, "list", TaFailure::BadOutput("no `plans` array".into()))
        })
}

/// `GET /api/console/assistants/{id}/plans` — the assistant's live plans.
///
/// What: `200 {"plans":[…]}`, each plan as `ta plan list --json` prints it
/// (id, title, next_run, next_run_local, cadence, tz, state, …), by next run.
/// Errors as [`failure_response`]; `400`/`404` for a bad or unlisted id.
/// Test: `plans_lists_what_ta_prints_for_this_assistant`,
/// `the_plan_list_names_no_local_path`,
/// `plans_with_no_ta_binary_is_503_naming_no_path`.
pub async fn list_handler(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    let (id, root) = match listed_instance(&state, &raw_id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let result = match ta(&state, &id, &root, "list", &list_args(&id)).await {
        Ok(listed) => {
            plans_of(&id, &listed).map(|plans| Json(json!({ "plans": plans })).into_response())
        }
        Err(resp) => Err(resp),
    };
    result.unwrap_or_else(|resp| resp)
}

/// `POST /api/console/assistants/{id}/plans` — create one plan.
///
/// What: the body is a [`CreateBody`]; it becomes `ta plan add` arguments
/// ([`add_args`]). `201 {"plan":{…}}` on success. A malformed body is `400`
/// from the console; a bad rule, zone or instruction, or no zone at all, is
/// `400` with the CLI's message and `"kind":"refused"`.
/// Test: `create_runs_ta_plan_add_with_an_argument_list`,
/// `create_with_a_bad_zone_is_400_with_the_cli_message`,
/// `create_with_a_malformed_body_is_400_before_ta_runs`.
pub async fn create_handler(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let (id, root) = match listed_instance(&state, &raw_id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let parsed: CreateBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "the body must be {{\"instruction\", \"rule\": {{\"kind\", …}}, \"tz\"?, \
                     \"title\"?, \"monitor\"?, \"origin_thread\"?, \"check\"?: \
                     {{\"source\", \"account\", \"selection\"?}}}}: {e}"
                ),
            );
        }
    };
    let args = match add_args(&id, &parsed) {
        Ok(args) => args,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    let response = match ta(&state, &id, &root, "add", &args).await {
        Ok(plan) => (StatusCode::CREATED, Json(json!({ "plan": plan }))).into_response(),
        Err(resp) => resp,
    };
    log_write(&id, "add", None, &response);
    response
}

/// `DELETE /api/console/assistants/{id}/plans/{plan_id}`.
/// Test: `delete_pause_and_resume_run_their_verb_on_this_assistants_plan`.
pub async fn delete_handler(
    State(state): State<AppState>,
    AxumPath((raw_id, plan_id)): AxumPath<(String, String)>,
) -> Response {
    change(&state, &raw_id, &plan_id, "delete", &[]).await
}

/// `POST /api/console/assistants/{id}/plans/{plan_id}/pause`.
/// Test: `delete_pause_and_resume_run_their_verb_on_this_assistants_plan`.
pub async fn pause_handler(
    State(state): State<AppState>,
    AxumPath((raw_id, plan_id)): AxumPath<(String, String)>,
) -> Response {
    change(&state, &raw_id, &plan_id, "pause", &[]).await
}

/// `POST /api/console/assistants/{id}/plans/{plan_id}/resume`.
/// Test: `delete_pause_and_resume_run_their_verb_on_this_assistants_plan`.
pub async fn resume_handler(
    State(state): State<AppState>,
    AxumPath((raw_id, plan_id)): AxumPath<(String, String)>,
) -> Response {
    change(&state, &raw_id, &plan_id, "resume", &[]).await
}

/// `POST /api/console/assistants/{id}/plans/{plan_id}/edit` (#12800).
///
/// What: the body is an [`EditBody`]; `ta` judges the values and keeps the
/// plan's id. A field it does not know, the account among them, is `400`
/// before `ta` runs.
/// Test: `an_edit_runs_ta_plan_edit_and_never_changes_the_account`.
pub async fn edit_handler(
    State(state): State<AppState>,
    AxumPath((raw_id, plan_id)): AxumPath<(String, String)>,
    body: Bytes,
) -> Response {
    let parsed: EditBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "the body must be {{\"rule\"?: {{\"kind\", …}}, \"selection\"?: [label, …]}}; \
                     nothing else can be changed, and another account needs a new check: {e}"
                ),
            );
        }
    };
    match edit_args(&parsed) {
        Ok(args) => change(&state, &raw_id, &plan_id, "edit", &args).await,
        Err(reason) => error(StatusCode::BAD_REQUEST, reason),
    }
}

/// Run `ta plan <verb> <plan_id> <extra> --json` on a plan of this assistant.
///
/// What: the plan id is checked before it becomes an argument (`400`), and
/// a plan `ta plan list --assistant <id>` does not list is `404`, so one
/// assistant's route never changes another's plan. `200 {"plan":{…}}`.
/// Test: `delete_pause_and_resume_run_their_verb_on_this_assistants_plan`,
/// `a_plan_of_another_assistant_is_404_and_unchanged`.
async fn change(
    state: &AppState,
    raw_id: &str,
    plan_id: &str,
    verb: &'static str,
    extra: &[OsString],
) -> Response {
    let (id, root) = match listed_instance(state, raw_id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let response = change_listed(state, &id, &root, plan_id, verb, extra).await;
    log_write(&id, verb, Some(plan_id), &response);
    response
}

async fn change_listed(
    state: &AppState,
    id: &InstanceId,
    root: &std::path::Path,
    plan_id: &str,
    verb: &'static str,
    extra: &[OsString],
) -> Response {
    if !valid_plan_id(plan_id) {
        return error(
            StatusCode::BAD_REQUEST,
            "a plan id is 1 to 64 of [a-z0-9_-], starting with a letter or digit",
        );
    }
    let listed = match ta(state, id, root, "list", &list_args(id)).await {
        Ok(listed) => listed,
        Err(resp) => return resp,
    };
    let plans = match plans_of(id, &listed) {
        Ok(plans) => plans,
        Err(resp) => return resp,
    };
    if !plans
        .iter()
        .any(|p| p.get("id").and_then(Value::as_str) == Some(plan_id))
    {
        return error(
            StatusCode::NOT_FOUND,
            format!("assistant `{}` has no plan `{plan_id}`", id.as_str()),
        );
    }
    let mut args: Vec<OsString> = ["plan", verb, plan_id].map(OsString::from).to_vec();
    args.extend_from_slice(extra);
    args.push("--json".into());
    match ta(state, id, root, verb, &args).await {
        Ok(plan) => Json(json!({ "plan": plan })).into_response(),
        Err(resp) => resp,
    }
}

/// One `info!` line per plan write: instance, verb, plan id, status. Never
/// the instruction.
fn log_write(id: &InstanceId, verb: &str, plan_id: Option<&str>, response: &Response) {
    info!(
        instance = id.as_str(),
        verb,
        plan = plan_id.unwrap_or("-"),
        status = response.status().as_u16(),
        "assistants: plan"
    );
}

/// Map a [`TaFailure`] to a status and a body naming no path.
///
/// What: no binary `503` `ta_missing`; a refusal `400` `refused` with the
/// CLI's message; a timeout `504`; a failed start, a failed run or bad
/// output `502` with its kind. Details that may name a path go to the log.
/// Test: `plans_with_no_ta_binary_is_503_naming_no_path`,
/// `a_store_failure_is_502_and_hides_stderr`.
fn failure_response(id: &InstanceId, verb: &str, failure: TaFailure) -> Response {
    let instance = id.as_str();
    let (status, kind, message) = match failure {
        TaFailure::Missing => (
            StatusCode::SERVICE_UNAVAILABLE,
            "ta_missing",
            "the ta binary was not found beside the console or on PATH".to_owned(),
        ),
        TaFailure::Refused(message) => (StatusCode::BAD_REQUEST, "refused", message),
        TaFailure::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "ta did not finish in time".to_owned(),
        ),
        TaFailure::Spawn(e) => {
            warn!(instance, verb, error = %e, "assistants: ta could not be started");
            (
                StatusCode::BAD_GATEWAY,
                "ta_spawn",
                "ta could not be started".to_owned(),
            )
        }
        TaFailure::Failed { code, stderr } => {
            warn!(
                instance,
                verb,
                ?code,
                stderr = stderr.trim(),
                "assistants: ta plan failed"
            );
            (
                StatusCode::BAD_GATEWAY,
                "ta_failed",
                "ta plan failed; see the console log".to_owned(),
            )
        }
        TaFailure::BadOutput(detail) => {
            warn!(
                instance,
                verb, detail, "assistants: ta plan printed no JSON object"
            );
            (
                StatusCode::BAD_GATEWAY,
                "bad_output",
                "ta plan printed an unexpected answer".to_owned(),
            )
        }
    };
    (
        status,
        Json(json!({ "error": message, "kind": kind, "instance": instance })),
    )
        .into_response()
}

impl AppState {
    /// The `ta` the plan routes run: the override, else [`resolve_ta`] over
    /// the console's own directory and `PATH`.
    pub(crate) fn assistants_ta_bin(&self) -> Option<PathBuf> {
        match &self.assistants_ta_bin {
            Some(bin) => Some(bin.as_ref().clone()),
            None => resolve_ta(
                std::env::current_exe().ok().as_deref(),
                std::env::var_os("PATH").as_deref(),
            ),
        }
    }

    /// Run `bin` as `ta` instead of resolving it.
    ///
    /// Why: tests run a fake `ta`, and `PATH` is process-global.
    /// Test: `tests/assistants_plans.rs` sets it on every case.
    #[must_use]
    pub fn with_assistants_ta_bin(mut self, bin: PathBuf) -> Self {
        self.assistants_ta_bin = Some(std::sync::Arc::new(bin));
        self
    }
}
