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

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use tracing::{info, warn};

use super::ask::{AskFailure, AskLimits};
use super::ask_progress::AskCall;
use super::routes::{
    blocking, error, instances_or_500, list_handler, stopped_refusal, turns_handler,
    unknown_instance,
};
use super::write_guard::{
    PlanWriteGuard, require_owner_access, require_plan_writer, require_same_origin,
};
use super::{AGENTS_APP_NAME, FilesSession, InstanceId, ReplyErrorKind, plans, socket_path_in};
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
/// `turns` and `handoffs` GETs also carry [`require_owner_access`] (#14320). The ask
/// POST also carries [`require_same_origin`]; the #12865 plan writes (create,
/// delete, pause, resume) carry [`require_plan_writer`] instead (#13133),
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
    // #14320: the histories take the owner rule of the configuration reads.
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
        .route(
            "/api/console/assistants/{id}/ask",
            post(ask_handler)
                .layer(DefaultBodyLimit::max(MAX_ASK_BODY_BYTES))
                .route_layer(from_fn_with_state(self_origins, require_same_origin)),
        )
        // #12865: the plan routes. #13133: the writes take the plan-write guard.
        .route(
            "/api/console/assistants/{id}/plans",
            get(plans::list_handler).merge(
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

/// The ask body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskBody {
    question: String,
    /// #12832 Dc4: the chat thread whose file store the ask saves into.
    #[serde(default)]
    thread_id: Option<String>,
    /// #12453: the window-thread key, forwarded to the daemon; absent is the
    /// instance's one plain-ask thread.
    #[serde(default)]
    thread_key: Option<String>,
    /// #12945: the UI family the client reports; display only. Checked by
    /// [`valid_client_surface`] and refused, never forwarded, when it fails.
    #[serde(default)]
    client_surface: Option<String>,
    #[serde(default)]
    reply_feedback: Vec<(String, bool)>,
    /// #13525: `"digest"` or absent; any other value is refused, never forwarded.
    #[serde(default)]
    kind: Option<String>,
}

/// Longest `client_surface` accepted; the longest known value is 6 bytes.
pub(crate) const MAX_CLIENT_SURFACE_LEN: usize = 32;

/// Whether `surface` is 1 to [`MAX_CLIENT_SURFACE_LEN`] lower-case ASCII
/// letters, digits, `_` or `-` (#12945). A token outside trusty-assistants'
/// list is forwarded and printed there as `unknown`.
/// Test: `ask_with_a_bad_client_surface_is_400_and_never_dials` (`tests/assistants_ask.rs`).
fn valid_client_surface(surface: &str) -> bool {
    !surface.is_empty()
        && surface.len() <= MAX_CLIENT_SURFACE_LEN
        && surface
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Longest window-thread key; a mirror of trusty-assistants'
/// `ask/owner_turns.rs` `MAX_THREAD_KEY_LEN`.
/// Test: `assistants_uds::tests::the_mirrored_constants_match_the_source`.
pub(crate) const MAX_THREAD_KEY_LEN: usize = 64;

/// Whether `key` is 1 to [`MAX_THREAD_KEY_LEN`] ASCII letters, digits, `_`
/// or `-`: trusty-assistants' `valid_thread_key`, checked here for a `400`.
/// Test: `ask_with_a_bad_thread_key_is_400` (`tests/assistants_ask.rs`).
fn valid_thread_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_THREAD_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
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
/// "client_surface"?:"…", "kind"?:"digest"}` in (#13525: `digest` alone is
/// accepted and forwarded); `200 {"instance","answer","files"}` out,
/// `files` naming what the ask saved into that thread's store (#12832 Dc4).
/// `thread_key` (#12453) names the window
/// thread; it is forwarded to the daemon. `client_surface` (#12945) is
/// display-only metadata: an oversized or non-token value is refused with
/// `400` `bad_client_surface` before any dial, never normalised or forwarded.
/// Refusals, in
/// order: `400` invalid id (before any filesystem or socket access); `413`
/// body over [`MAX_ASK_BODY_BYTES`] or question over [`MAX_QUESTION_BYTES`];
/// `400` malformed body, blank question, a `thread_id` that is not a thread
/// id, bad `thread_key` or bad `client_surface` (before any dial); `404` an id `ta list` does not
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
    let call = AskCall {
        socket: socket_path_in(&data_dir, &id),
        question: parsed.question,
        files_session,
        thread_key: parsed.thread_key,
        client_surface: parsed.client_surface,
        reply_feedback: parsed.reply_feedback,
        // #13525: checked by `parse_question`; only `digest` gets this far.
        kind: parsed.kind.as_ref().map(|_| super::AskKind::Digest),
        identity,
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

/// A refusal before any dial: status, log outcome, message.
type Refusal = (StatusCode, &'static str, String);

/// Read `body`, at most [`MAX_ASK_BODY_BYTES`]: `413` past the cap, `400` on
/// any other read error.
///
/// Why: #11754 — the handler reads the body itself, after its admission check,
/// so the cap holds even without the route's `DefaultBodyLimit` layer.
/// Test: `gate_tests::an_admitted_body_over_the_cap_is_413`,
/// `gate_tests::an_admitted_body_read_error_is_400`.
async fn read_body(body: Body) -> Result<Bytes, Refusal> {
    axum::body::to_bytes(body, MAX_ASK_BODY_BYTES)
        .await
        .map_err(|e| {
            let inner = e.into_inner();
            let mut source: Option<&(dyn std::error::Error + 'static)> = Some(inner.as_ref());
            let mut over_cap = false;
            while let Some(err) = source {
                if err.is::<http_body_util::LengthLimitError>() {
                    over_cap = true;
                    break;
                }
                source = err.source();
            }
            let (status, outcome) = if over_cap {
                (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
            } else {
                (StatusCode::BAD_REQUEST, "body_unreadable")
            };
            let message =
                format!("the request body is over {MAX_ASK_BODY_BYTES} bytes or unreadable");
            (status, outcome, message)
        })
}

/// The checked body and its files session, or why it is refused.
/// Test: `ask_with_an_oversize_question_is_413`, `ask_with_a_blank_question_is_400`,
/// `ask_with_a_bad_thread_id_is_400_before_the_daemon`,
/// `ask_with_a_bad_thread_key_is_400`,
/// `ask_with_a_bad_client_surface_is_400_and_never_dials`,
/// `ask_forwards_kind_digest_and_refuses_any_other_kind` (`tests/assistants_ask.rs`).
fn parse_question(
    body: Result<Bytes, Refusal>,
) -> Result<(AskBody, Option<FilesSession>), Refusal> {
    let bytes = body?;
    let parsed: AskBody = serde_json::from_slice(&bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "bad_body",
            format!(
                "the body must be {{\"question\": \"…\", \"thread_id\"?: \"thr_…\", \
                 \"kind\"?: \"digest\"}}: {e}"
            ),
        )
    })?;
    if parsed.question.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "blank_question",
            "the question may not be blank".into(),
        ));
    }
    if parsed.question.len() > MAX_QUESTION_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "question_too_large",
            format!("a question is at most {MAX_QUESTION_BYTES} bytes"),
        ));
    }
    if !parsed.reply_feedback.is_empty()
        && (parsed.thread_key.is_none()
            || parsed.thread_id != parsed.thread_key
            || parsed.kind.is_some()
            || parsed.reply_feedback.len() > 8
            || parsed.reply_feedback.iter().any(|(digest, _)| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            }))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_reply_feedback",
            "expected up to eight ratings for this conversation".into(),
        ));
    }
    // #12832 Dc4: refused here, never sent, so a bad id saves nothing anywhere.
    let files_session = parsed
        .thread_id
        .as_deref()
        .map(FilesSession::parse)
        .transpose()
        .map_err(|reason| (StatusCode::BAD_REQUEST, "bad_thread_id", reason))?;
    if parsed
        .thread_key
        .as_deref()
        .is_some_and(|k| !valid_thread_key(k))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_thread_key",
            format!(
                "thread_key must be 1 to {MAX_THREAD_KEY_LEN} ASCII letters, digits, `_` or `-`"
            ),
        ));
    }
    // #12945: refused, never forwarded; the caller's text reaches no daemon.
    if parsed
        .client_surface
        .as_deref()
        .is_some_and(|s| !valid_client_surface(s))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_client_surface",
            format!(
                "client_surface must be 1 to {MAX_CLIENT_SURFACE_LEN} lower-case ASCII letters, \
                 digits, `_` or `-`"
            ),
        ));
    }
    // #13525: the page may ask for a digest turn and nothing else.
    if parsed.kind.as_deref().is_some_and(|k| k != "digest") {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_kind",
            "kind must be \"digest\" or absent".into(),
        ));
    }
    Ok((parsed, files_session))
}

/// Map an [`AskFailure`] to a status, a log outcome and a body naming no path.
///
/// What: no daemon → `503` with the [`super::daemon_hint`]; a timeout → `504`; every
/// other failure → `502` with its `kind`. Never `200` (#11748 item 8).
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
        AskFailure::Daemon { kind, .. } => {
            let kind = match kind {
                ReplyErrorKind::Ask => "ask",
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
