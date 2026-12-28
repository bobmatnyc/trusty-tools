//! The routes behind the "Sync contacts" button of the Mac app (#14462).
//!
//! Why: only the app may read the Mac's address book, and `ta` owns the
//! knowledge tree the contacts go to. The console carries the body from one to
//! the other and keeps nothing.
//! What: [`routes`] mounts `POST …/settings/contacts/{state,preview,apply,undo}`.
//! Each hands its body, unread, to `ta okg import-contacts <verb>` on stdin and
//! serves the counts it prints. `ta` checks the body and picks the assistant
//! from the assistants' own settings; no request can name one.
//! Besides the two layers of `config_routes::router`, [`require_this_mac`]
//! admits a request only from this Mac itself, so the owner's phone is refused.
//! No log line holds a part of a body or of `ta`'s text.
//! Test: `contacts_routes_tests.rs`.

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tracing::{info, warn};

use super::plans_cli::{EXIT_REFUSED, TaFailure, cli_message, json_object, ta_output_with};
use super::routes::error;
use super::write_guard::{PlanWriteGuard, is_direct, require_plan_writer};
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

/// Largest body taken: a whole address book
/// (`trusty-assistants/src/okg_import/contacts.rs` `MAX_BODY`).
pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Longest one run may take; the app's gateway waits 300 s.
const RUN_LIMIT: Duration = Duration::from_secs(240);

/// Largest answer read from `ta`; it is counts.
const MAX_REPLY_BYTES: u64 = 64 * 1024;

/// The four routes. `config_routes::router` merges them under its layers.
/// Test: `contacts_routes_tests::only_this_mac_reaches_the_contacts`.
pub(super) fn routes(guard: PlanWriteGuard) -> Router<AppState> {
    // One run at a time for the whole console: each reads the whole tree.
    let one = Arc::new(Semaphore::new(1));
    let verb = |name: &'static str| handler(name, one.clone());
    Router::new()
        .route(
            "/api/console/assistants/settings/contacts/state",
            verb("state"),
        )
        .route(
            "/api/console/assistants/settings/contacts/preview",
            verb("preview"),
        )
        .route(
            "/api/console/assistants/settings/contacts/apply",
            verb("apply"),
        )
        .route(
            "/api/console/assistants/settings/contacts/undo",
            verb("undo"),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .route_layer(from_fn_with_state(guard, require_plan_writer))
        .route_layer(from_fn(require_this_mac))
}

/// Refuse with `403` every request that did not come straight from this Mac.
///
/// Why: the owner's login on the tailnet passes the owner rule of the other
/// configuration routes, and it is also the login of the owner's phone.
/// What: only a request the loopback guard admitted, not through the https
/// serve front and with no header a proxy adds.
/// Test: `contacts_routes_tests::only_this_mac_reaches_the_contacts`.
async fn require_this_mac(req: Request, next: Next) -> Response {
    let loopback = matches!(
        req.extensions().get::<AdmittedBy>(),
        Some(AdmittedBy::Loopback)
    );
    if loopback && is_direct(&req) {
        return next.run(req).await;
    }
    warn!("assistants: refused a contacts request that is not from this Mac");
    error(
        StatusCode::FORBIDDEN,
        "the contacts routes answer only the app on this Mac",
    )
}

fn handler(verb: &'static str, one: Arc<Semaphore>) -> MethodRouter<AppState> {
    post(
        move |State(state): State<AppState>, body: Result<Bytes, BytesRejection>| async move {
            let answer = answer(&state, verb, &one, body).await;
            let status = answer
                .as_ref()
                .map_or_else(|r| r.status, |_| StatusCode::OK);
            info!(verb, status = status.as_u16(), "assistants: contacts");
            match answer {
                Ok(value) => Json(value).into_response(),
                Err(r) => (
                    r.status,
                    Json(json!({ "error": r.message, "kind": r.kind })),
                )
                    .into_response(),
            }
        },
    )
}

/// Why a request has no counts: the status, the `kind` and the text served.
struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: String,
}

impl Refusal {
    fn new(status: StatusCode, kind: &'static str, message: &str) -> Self {
        let message = message.to_owned();
        Self {
            status,
            kind,
            message,
        }
    }

    fn failed() -> Self {
        let message = "ta could not do this; what it had written stays, and a new preview shows it";
        Self::new(StatusCode::BAD_GATEWAY, "ta_failed", message)
    }
}

/// Run `ta okg import-contacts <verb>` with the body on its stdin.
///
/// Test: `contacts_routes_tests::the_body_goes_to_ta_on_stdin_only`,
/// `contacts_routes_tests::each_refusal_has_its_status`.
async fn answer(
    state: &AppState,
    verb: &'static str,
    one: &Semaphore,
    body: Result<Bytes, BytesRejection>,
) -> Result<Value, Refusal> {
    let body = body.map_err(|e| {
        let kind = match e.status() {
            StatusCode::PAYLOAD_TOO_LARGE => "too_large",
            _ => "invalid",
        };
        Refusal::new(e.status(), kind, "the request body could not be read")
    })?;
    let busy = "another contacts request is running; try again when it has ended";
    let _permit = one
        .try_acquire()
        .map_err(|_| Refusal::new(StatusCode::TOO_MANY_REQUESTS, "busy", busy))?;
    let root = state.assistants_root().map_err(|_| Refusal::failed())?;
    let bin = state.assistants_ta_bin();
    let args = ["okg", "import-contacts", verb].map(OsString::from);
    let output = ta_output_with(
        bin.as_deref(),
        &root,
        &args,
        Some(body),
        RUN_LIMIT,
        MAX_REPLY_BYTES,
    )
    .await
    .map_err(|e| failure(verb, &e))?;
    match output.code {
        Some(0) => json_object(&output.stdout).map_err(|e| failure(verb, &e)),
        Some(EXIT_REFUSED) => {
            let said = cli_message(&String::from_utf8_lossy(&output.stderr), &root);
            Err(refused(verb, &said))
        }
        code => {
            warn!(verb, code, "assistants: ta import-contacts failed");
            Err(Refusal::failed())
        }
    }
}

/// The status of `ta`'s refusal, by the kind its message starts with.
///
/// What: a message of no known kind is the usage text of a `ta` without this
/// verb, so it is a failure and is not served.
/// Test: `contacts_routes_tests::each_refusal_has_its_status`.
fn refused(verb: &str, said: &str) -> Refusal {
    let (kind, message) = said.split_once(": ").unwrap_or_default();
    let (status, kind) = match kind {
        "invalid" => (StatusCode::BAD_REQUEST, "invalid"),
        "not_allowed" => (StatusCode::FORBIDDEN, "not_allowed"),
        "not_found" => (StatusCode::NOT_FOUND, "not_found"),
        "not_set" => (StatusCode::CONFLICT, "not_set"),
        "taken" => (StatusCode::CONFLICT, "taken"),
        "changed" => (StatusCode::CONFLICT, "changed"),
        _ => {
            warn!(verb, "assistants: ta does not know import-contacts");
            return Refusal::failed();
        }
    };
    Refusal::new(status, kind, message)
}

/// The refusal for a run without a usable end; its text is not logged.
fn failure(verb: &str, e: &TaFailure) -> Refusal {
    let (what, refusal) = match e {
        TaFailure::Missing => (
            "no ta binary",
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ta_missing",
                "the ta binary was not found beside the console or on PATH",
            ),
        ),
        TaFailure::Timeout => (
            "too slow",
            Refusal::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "ta did not finish in time; a new preview shows what is left to do",
            ),
        ),
        TaFailure::Spawn(_) => ("not started", Refusal::failed()),
        TaFailure::BadOutput(_) => ("odd output", Refusal::failed()),
        TaFailure::Refused(_) | TaFailure::Failed { .. } => ("failed", Refusal::failed()),
    };
    warn!(verb, what, "assistants: ta import-contacts failed");
    refusal
}
