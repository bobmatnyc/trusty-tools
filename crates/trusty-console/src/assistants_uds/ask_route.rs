//! `POST /api/console/assistants/{id}/ask` and the guards on every assistants
//! route (#11748).
//!
//! Why: the console has no login, so its guards are the only protection on a
//! route that makes a model run. Three of them apply here, on top of the
//! router-wide ones: the routes refuse a request no gated listener admitted,
//! the POST needs a same-origin `Origin`, and each ask is logged with its peer.
//! What: [`router`] mounts the assistants routes behind
//! [`require_gated_listener`], and the POST behind [`require_same_origin`] and
//! a body cap. [`ask_handler`] validates, dials the instance's running daemon
//! through [`ask_socket_with_surface`](super::ask::ask_socket_with_surface),
//! maps the outcome to a status, and logs one line.
//! Test: `tests/assistants_ask.rs`, `gate_tests.rs`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde_json::json;
use tracing::{info, warn};

use super::ask::{AskFailure, AskLimits};
use super::ask_body::{parse_question, read_body};
use super::ask_progress::AskCall;
use super::routes::{
    blocking, error, instances_or_500, list_handler, relay_only_refusal, stopped_refusal,
    turns_handler, unknown_instance,
};
use super::write_guard::{
    PlanWriteGuard, require_owner_access, require_plan_writer, require_same_origin,
};
use super::{AGENTS_APP_NAME, InstanceId, ReplyErrorKind, plans, socket_path_in};
use crate::routes::origin_guard::WriteOrigins;
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

/// Largest question accepted, in bytes.
///
/// Why: a typed question is a few hundred bytes; 16 KiB leaves room for a
/// pasted paragraph while staying far under the daemon's 1 MiB line cap.
pub const MAX_QUESTION_BYTES: usize = 16 * 1024;

/// Asks one console runs at once; one more is `429` (#11748 review).
///
/// Why: each ask holds a connection, a daemon slot and up to [`super::ask::ASK_TIMEOUT`]
/// of a request; the daemon answers one at a time anyway, so a deeper queue
/// only piles up timeouts. Four leaves room for a few tabs and devices.
pub const MAX_CONCURRENT_ASKS: usize = 4;

/// Largest request body read; past it the ask is `413`.
/// Four times the question cap leaves room for JSON escaping.
pub const MAX_ASK_BODY_BYTES: usize = 4 * MAX_QUESTION_BYTES;

/// The assistants routes, each refused on an ungated listener.
///
/// Why: #11748 item 5 — the assistants routes may be served only where the
/// loopback guard or the tailnet peer gate ran. The router-level guards are
/// per listener, so a router served any other way (a plain `axum::serve` on a
/// public address) would otherwise answer.
/// What: the GETs (#12453 adds `handoffs`, #12865 `plans`) and the writes,
/// with [`require_gated_listener`] as a route layer over all of them. The
/// `turns`, `handoffs` (#14320) and `plans` (#12800) GETs also carry
/// [`require_owner_access`]. The ask POST also carries
/// [`require_same_origin`]; the #12865 plan writes (create, delete, pause, resume; #12800: edit) carry [`require_plan_writer`] instead (#13133),
/// built from `self_origins` and `owner_login`. The ask and the create carry a body
/// limit.
/// Test: `ungated_listener_cannot_reach_assistants` (`tests/assistants_ask.rs`),
/// `plan_writer_tests::the_tailnet_owner_still_needs_an_origin_to_ask`,
/// `config_access_tests::a_history_read_without_the_header_or_an_origin_is_refused`.
pub(crate) fn router(
    self_origins: WriteOrigins,
    owner_login: Option<Arc<str>>,
) -> Router<AppState> {
    // #13133: one guard state for every plan write.
    let plan_guard = PlanWriteGuard {
        origins: self_origins.clone(),
        owner_login,
    };
    let plan_write = || from_fn_with_state(plan_guard.clone(), require_plan_writer);
    // #14320: the histories, and the plan list (#12800), take the owner rule of
    // the configuration reads.
    let owner_read = || from_fn_with_state(plan_guard.clone(), require_owner_access);
    Router::new()
        .route("/api/console/assistants", get(list_handler))
        .route(
            "/api/console/assistants/{id}/turns",
            get(turns_handler).route_layer(owner_read()),
        )
        // #12453: read-only, behind the same gated-listener layer as `/turns`.
        .route(
            "/api/console/assistants/{id}/handoffs",
            get(super::handoffs::handoffs_handler).route_layer(owner_read()),
        )
        // #14811: one daemon's features, behind the owner guard of `/turns`.
        .route(
            "/api/console/assistants/{id}/status",
            get(super::status_route::status_handler).route_layer(owner_read()),
        )
        .route(
            "/api/console/assistants/{id}/ask",
            post(ask_handler)
                .layer(DefaultBodyLimit::max(MAX_ASK_BODY_BYTES))
                .route_layer(from_fn_with_state(self_origins, require_same_origin)),
        )
        // #12865: the plan routes. #13133: the writes take the plan-write guard.
        .route(
            "/api/console/assistants/{id}/plans",
            // #12800: answers only the owner, by the same rule as the histories.
            get(plans::list_handler).route_layer(owner_read()).merge(
                post(plans::create_handler)
                    .layer(DefaultBodyLimit::max(plans::MAX_PLAN_BODY_BYTES))
                    .route_layer(plan_write()),
            ),
        )
        .route(
            "/api/console/assistants/{id}/plans/{plan_id}",
            delete(plans::delete_handler).route_layer(plan_write()),
        )
        .route(
            "/api/console/assistants/{id}/plans/{plan_id}/pause",
            post(plans::pause_handler).route_layer(plan_write()),
        )
        .route(
            "/api/console/assistants/{id}/plans/{plan_id}/resume",
            post(plans::resume_handler).route_layer(plan_write()),
        )
        // #12800: a plan's rule and a check's labels, in place.
        .route(
            "/api/console/assistants/{id}/plans/{plan_id}/edit",
            post(plans::edit_handler)
                .layer(DefaultBodyLimit::max(plans::MAX_PLAN_BODY_BYTES))
                .route_layer(plan_write()),
        )
        .route_layer(from_fn(require_gated_listener))
}

/// Refuse with `403` a request no gated listener admitted.
///
/// What: passes only when the request carries an [`AdmittedBy`]. Only the
/// loopback guard and the tailnet peer gate insert one, and no code outside
/// this crate can construct one; `guard_loopback_listener` refuses a
/// non-loopback socket (#11748 review).
/// Test: `ungated_listener_cannot_reach_assistants` (`tests/assistants_ask.rs`).
async fn require_gated_listener(req: Request, next: Next) -> Response {
    if req.extensions().get::<AdmittedBy>().is_none() {
        warn!(
            path = req.uri().path(),
            "assistants: refused a request no gated listener admitted"
        );
        return error(
            StatusCode::FORBIDDEN,
            "the assistants routes are served only on the loopback or tailnet-gated listener",
        );
    }
    next.run(req).await
}

/// What the per-ask log line records; filled in as the ask proceeds.
struct AskLog {
    instance: Option<InstanceId>,
    question_bytes: Option<usize>,
    outcome: &'static str,
}

/// `POST /api/console/assistants/{id}/ask` — one question to a running instance.
///
/// What: `{"question":"…", "thread_id"?:"thr_…", "thread_key"?:"…",
/// "client_surface"?:"…", "kind"?:"digest"|"shortcut_result", "attachments"?:["att_…"]}` in
/// (#14330: upload names of `thread_id`) (#13525 `digest`, #14459
/// `shortcut_result`: no other is accepted or forwarded); `200 {"instance","answer","files"}` out,
/// `files` naming what the ask saved into that thread's store (#12832 Dc4).
/// `thread_key` (#12453) names the window
/// thread; it is forwarded to the daemon. `client_surface` (#12945) is
/// display-only metadata: an oversized or non-token value is refused with
/// `400` `bad_client_surface` before any dial, never normalised or forwarded.
/// Refusals, in
/// order: `400` invalid id (before any filesystem or socket access); `413`
/// body over [`MAX_ASK_BODY_BYTES`] or question over [`MAX_QUESTION_BYTES`];
/// `400` malformed body, blank question, a `thread_id` that is not a thread
/// id, bad `thread_key`, bad `client_surface` or #14811 a non-boolean `spoken`
/// or an `input` that is not `"typed"` or `"spoken"`
/// (before any dial); `404` an id `ta list` does not
/// name, with `available`; `409` `{"error","kind":"stopped","reason"}` when the
/// instance was stopped with `ta stop` (#12453), before any dial; `503` with a `ta ask-daemon` hint when no daemon serves
/// the socket (the console never starts one); `504` on a connect or ask
/// timeout; `502` with a `kind` for a daemon error or a bad reply; `500` when
/// the root or data directory cannot be resolved. No body names a path. One
/// `info!` line per ask: instance, peer, question length, outcome, duration —
/// never the question or the answer.
///
/// #11748 review: the handler fails closed by itself — no [`AdmittedBy`] is
/// `403` before any parse or dial — and a full ask pool
/// ([`MAX_CONCURRENT_ASKS`]) is `429` `{"error":"assistants busy","kind":"busy"}`
/// before any dial. The body is read only once the request is admitted, and
/// before the permit is taken (#11754).
/// Test: `tests/assistants_ask.rs`, `gate_tests::the_handler_alone_refuses_an_unmarked_request`,
/// `gate_tests::the_handler_alone_never_polls_an_unmarked_body`.
pub(crate) async fn ask_handler(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    admitted: Option<Extension<AdmittedBy>>,
    headers: HeaderMap,
    // #11754: the raw body, read only after the admission check below.
    body: Body,
) -> Response {
    let started = Instant::now();
    let mut log = AskLog {
        instance: None,
        question_bytes: None,
        outcome: "unknown",
    };
    // #12453, #13070: the listener mark, the whois login and the owner token header.
    let (identity, owner_token) = super::owner_origin::ask_origin(
        admitted.as_ref().map(|e| &e.0),
        state.assistants_owner(),
        &headers,
    );
    // #14098: `X-TA-Progress: 1` asks for the live step stream.
    let progress = super::ask_progress::wanted(&headers);
    let response = if admitted.is_some() {
        ask(&state, &raw_id, body, identity, progress, &mut log).await
    } else {
        // #11748 review: fail closed even if the route layer is ever lost.
        log.outcome = "ungated";
        error(
            StatusCode::FORBIDDEN,
            "the assistants routes are served only on the loopback or tailnet-gated listener",
        )
    };
    let (listener, peer_addr, login, node) = peer_fields(admitted.as_ref().map(|e| &e.0));
    // #11748 item 7: lengths and labels only — never the question or answer.
    info!(
        instance = log.instance.as_ref().map_or("<invalid>", InstanceId::as_str),
        listener,
        peer_addr = %peer_addr,
        peer_login = %login,
        peer_node = %node,
        // #12453: whether this ask went to the daemon as the owner's.
        // #12975: only `chat` plus the owner flag counts.
        owner = super::owner_origin::is_owner(identity),
        owner_token = owner_token.as_str(),
        question_bytes = log.question_bytes,
        outcome = log.outcome,
        status = response.status().as_u16(),
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "assistants: ask"
    );
    response
}

/// The ask itself; records its outcome in `log`.
///
/// What: a `200` answer is `{"instance","answer","files","owner"}`; `owner`
/// is `true` only when `identity` is `chat` plus the owner flag (#12975),
/// i.e. the daemon ran the ask as the owner's, with its write tools behind a
/// presence check (#13193); a plain `chat` ask is `false` (#13140).
/// #13525: plus `drafts`, the engine's reply drafts unchanged, only when it
/// sent some.
/// Test: `owner_origin_tests::the_owner_on_the_tailnet_with_the_token_is_forwarded_as_owner`,
/// `owner_origin_tests::a_loopback_ask_with_forged_owner_headers_is_not_owner`,
/// `owner_origin_tests::a_non_owner_ask_is_forwarded_with_origin_chat`,
/// `ask_passes_the_engines_drafts_through_unchanged` (`tests/assistants_ask.rs`).
/// #14098: with `progress`, a request that reaches the dial is answered by
/// `ask_progress::streamed`; every refusal before it is answered as before.
async fn ask(
    state: &AppState,
    raw_id: &str,
    body: Body,
    identity: super::owner_origin::AskIdentity,
    progress: bool,
    log: &mut AskLog,
) -> Response {
    // #11748: validate before any filesystem or socket access.
    let id = match InstanceId::parse(raw_id) {
        Ok(id) => id,
        Err(reason) => {
            log.outcome = "invalid_id";
            return error(StatusCode::BAD_REQUEST, reason);
        }
    };
    log.instance = Some(id.clone());
    // #11754: read the body after admission and before the permit; a read
    // error is kept and refused by `parse_question`, never parsed as a question.
    let body = read_body(body).await;
    // #11748 review: bound concurrent asks; held until this fn returns,
    // timeout path included, and taken before any dial.
    let Ok(permit) = Arc::clone(&state.assistants_ask_permits).try_acquire_owned() else {
        log.outcome = "busy";
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "assistants busy", "kind": "busy" })),
        )
            .into_response();
    };
    let (parsed, files_session) = match parse_question(body) {
        Ok(parsed) => parsed,
        Err((status, outcome, message)) => {
            log.outcome = outcome;
            return error(status, message);
        }
    };
    log.question_bytes = Some(parsed.question.len());
    let root = match state.assistants_root() {
        Ok(root) => root,
        Err(e) => {
            log.outcome = "root_unresolved";
            return error(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    };
    let home = root.join(id.as_str());
    let work_id = id.clone();
    let listed = blocking(move || {
        let available = instances_or_500(&root)?;
        if available.contains(&work_id) {
            Ok(())
        } else {
            Err(unknown_instance(&work_id, &available))
        }
    })
    .await;
    if let Err(resp) = listed {
        log.outcome = if resp.status() == StatusCode::NOT_FOUND {
            "unknown_id"
        } else {
            "list_failed"
        };
        return resp;
    }
    // #14124: `architect` is never dialed, `/code` included.
    if let Some(resp) = relay_only_refusal(&id) {
        log.outcome = "relay_only";
        return resp;
    }
    // #12453: a stopped instance is refused before its socket is dialed.
    if let Some(resp) = stopped_refusal(home, &id).await {
        log.outcome = "stopped";
        return resp;
    }
    let data_dir = match state.assistants_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            warn!(error = %e, "assistants: cannot resolve the trusty-agents data directory");
            log.outcome = "data_dir_unresolved";
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cannot resolve the trusty-agents data directory",
            );
        }
    };
    // #13193: the reply names it. #12975: only `chat` plus the flag counts.
    let owner = super::owner_origin::is_owner(identity);
    // #14811: checked by `parse_question`; read before its fields move.
    let input = parsed.turn_input();
    let call = AskCall {
        socket: socket_path_in(&data_dir, &id),
        question: parsed.question,
        files_session,
        thread_key: parsed.thread_key,
        client_surface: parsed.client_surface,
        reply_feedback: parsed.reply_feedback,
        // #13525, #14459: checked by `parse_question`; two values get this far.
        kind: parsed.kind.as_deref().map(|k| match k {
            "shortcut_result" => super::AskKind::ShortcutResult,
            _ => super::AskKind::Digest,
        }),
        // #14330: checked by `parse_question`; the daemon checks them again.
        attachments: parsed.attachments,
        identity,
        // #14811: a spoken marker wins over typed.
        input,
        limits: state.assistants_ask_limits,
    };
    if progress {
        // #14098: the stream task holds the permit and logs its own outcome.
        log.outcome = "streamed";
        return super::ask_progress::streamed(id, owner, permit, call);
    }
    // #13193: additive `owner` says whether the ask ran with the owner's write tools.
    let (status, outcome, body) = super::ask_progress::reply_body(&id, owner, call.run(None).await);
    log.outcome = outcome;
    drop(permit);
    (status, Json(body)).into_response()
}

/// Map an [`AskFailure`] to a status, a log outcome and a body naming no path.
///
/// What: no daemon → `503` with the [`super::daemon_hint`]; a timeout → `504`;
/// #14330: a refused file → `422` with the daemon's own reason; every other
/// failure → `502` with its `kind`. Never `200` (#11748 item 8).
/// Test: the `ask_*` cases in `tests/assistants_ask.rs`.
pub(super) fn failure_response(
    id: &InstanceId,
    failure: &AskFailure,
) -> (StatusCode, &'static str, serde_json::Value) {
    let instance = id.as_str();
    let (status, kind, message) = match failure {
        AskFailure::NotRunning => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "not_running",
                json!({
                    "error": "assistant not running",
                    "instance": instance,
                    "hint": super::daemon_hint(id),
                }),
            );
        }
        AskFailure::ConnectTimeout(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            "connect_timeout",
            "the assistant did not accept the connection in time",
        ),
        AskFailure::Timeout(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "the assistant did not answer in time",
        ),
        AskFailure::Unreachable(_) => (
            StatusCode::BAD_GATEWAY,
            "unreachable",
            "the assistant socket could not be dialled",
        ),
        AskFailure::Io { .. } => (
            StatusCode::BAD_GATEWAY,
            "io",
            "the connection to the assistant failed",
        ),
        AskFailure::Disconnected => (
            StatusCode::BAD_GATEWAY,
            "disconnected",
            "the assistant closed the connection without answering",
        ),
        AskFailure::ReplyTooLarge(_) => (
            StatusCode::BAD_GATEWAY,
            "reply_too_large",
            "the assistant's reply is too large",
        ),
        AskFailure::BadReply(_) => (
            StatusCode::BAD_GATEWAY,
            "bad_reply",
            "the assistant's reply is malformed",
        ),
        AskFailure::ProtocolMismatch { .. } => (
            StatusCode::BAD_GATEWAY,
            "protocol_mismatch",
            "the assistant speaks another protocol version",
        ),
        // #14330: the one daemon message shown: fixed text naming the file.
        AskFailure::Daemon {
            kind: ReplyErrorKind::Attachment,
            message,
        } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "attachment",
            message.as_str(),
        ),
        AskFailure::Daemon { kind, .. } => {
            let kind = match kind {
                ReplyErrorKind::Ask => "ask",
                // Matched above.
                ReplyErrorKind::Attachment => "attachment",
                ReplyErrorKind::BadRequest => "bad_request",
                ReplyErrorKind::ProtocolMismatch => "protocol_mismatch",
            };
            (
                StatusCode::BAD_GATEWAY,
                kind,
                "the assistant could not answer",
            )
        }
    };
    // The detail may name a path or echo daemon text: logs only, by kind.
    warn!(instance, kind, error = %failure, "assistants: ask failed");
    (
        status,
        kind,
        json!({ "error": message, "kind": kind, "instance": instance }),
    )
}

/// The log's peer fields: listener, address, login, node.
pub(super) fn peer_fields(admitted: Option<&AdmittedBy>) -> (&'static str, String, String, String) {
    const UNKNOWN: &str = "unknown";
    match admitted {
        Some(AdmittedBy::Loopback) => (
            "loopback",
            "loopback".into(),
            "loopback".into(),
            "loopback".into(),
        ),
        Some(AdmittedBy::Tailnet { peer, identity }) => {
            let login = identity
                .as_ref()
                .map_or(UNKNOWN.into(), |i| i.login.clone());
            let node = identity
                .as_ref()
                .and_then(|i| i.node_name.clone())
                .unwrap_or_else(|| UNKNOWN.into());
            ("tailnet", peer.to_string(), login, node)
        }
        None => ("none", UNKNOWN.into(), UNKNOWN.into(), UNKNOWN.into()),
    }
}

impl AppState {
    /// The trusty-agents data directory holding the ask sockets.
    ///
    /// What: the override, else `resolve_data_dir_no_create(AGENTS_APP_NAME)`
    /// — `ta`'s resolution (`TRUSTY_DATA_DIR_OVERRIDE`, else the platform data
    /// directory) without creating it, since only the daemon's bind may (#11667).
    ///
    /// # Errors
    ///
    /// When neither an override nor a home directory resolves.
    pub(crate) fn assistants_data_dir(&self) -> anyhow::Result<PathBuf> {
        match &self.assistants_data_dir {
            Some(dir) => Ok(dir.as_ref().clone()),
            None => trusty_common::resolve_data_dir_no_create(AGENTS_APP_NAME),
        }
    }

    /// Dial ask sockets under `dir` instead of the resolved data directory.
    ///
    /// Why: `TRUSTY_DATA_DIR_OVERRIDE` is process-global, and the console's
    /// test binaries run many routers at once.
    /// Test: `tests/assistants_ask.rs` sets it on every case.
    #[must_use]
    pub fn with_assistants_data_dir(mut self, dir: PathBuf) -> Self {
        self.assistants_data_dir = Some(Arc::new(dir));
        self
    }

    /// Allow `permits` concurrent asks instead of [`MAX_CONCURRENT_ASKS`].
    /// Test: `concurrent_asks_past_the_cap_are_429` (`tests/assistants_ask.rs`).
    #[must_use]
    pub fn with_assistants_max_concurrent_asks(mut self, permits: usize) -> Self {
        self.assistants_ask_permits = Arc::new(tokio::sync::Semaphore::new(permits));
        self
    }

    /// Bound asks by `limits` instead of [`AskLimits::default`].
    /// Test: `ask_to_a_slow_daemon_is_504` (`tests/assistants_ask.rs`).
    #[must_use]
    pub fn with_assistants_ask_limits(mut self, limits: AskLimits) -> Self {
        self.assistants_ask_limits = limits;
        self
    }
}
