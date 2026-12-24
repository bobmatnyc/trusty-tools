//! The presence page and verb handlers (#13963 slice 1).
//!
//! Why: one handler per surface, so the HTTP status of every tm outcome is
//! decided in one place and an error can never read as an approval.
//! What: [`page`] serves the embedded HTML with its config (the https origin
//! it must run on and the CSRF token); [`call`] forwards one verb's JSON
//! body to tm and maps the outcome to a status: a reply is 200, tm
//! unreachable is 503, a broken exchange 502, a refusal 400/422/503 by tm's
//! exit class. Every error body carries `"approved": false`.
//! Test: `tm_unreachable_is_503_not_ok`, `dial_error_never_reads_as_approved`,
//! `page_refuses_off_a_secure_origin`.

use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde_json::{Value, json};

use super::dial::{DialError, Verb};
use super::guard::Refusal;
use super::{MAX_BODY_BYTES, PAGE_PATH, PresenceState};
use crate::tailnet_peer::ServedOverHttps;

/// The page, with [`CONFIG_PLACEHOLDER`] in place of its config.
pub const PAGE_HTML: &str = include_str!("../presence_page.html");
/// The token in [`PAGE_HTML`] the served config replaces.
pub const CONFIG_PLACEHOLDER: &str = "\"__PRESENCE_CONFIG__\"";
/// The page's content security policy: its own inline script and style, and
/// fetches to this origin only; never framed.
const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; \
    style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";

/// An error body; `approved` is always false (#13963).
fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message, "approved": false }))).into_response()
}

/// The status and body for a call that produced no result.
///
/// What: unreachable is 503 and a broken exchange 502; a tm refusal keeps
/// tm's message, at 503 for exit 3 (unavailable, e.g. the gate is off), 400
/// for exit 2 (bad params) and 422 otherwise. None is a 2xx.
/// Test: `dial_error_never_reads_as_approved`.
pub fn dial_error_response(e: &DialError) -> Response {
    match e {
        DialError::Unavailable => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the trusty-mpm daemon is not reachable; start it and retry",
        ),
        DialError::Transport => error(
            StatusCode::BAD_GATEWAY,
            "the trusty-mpm daemon did not complete the call",
        ),
        DialError::Refused { exit, message } => {
            let status = match exit {
                Some(3) => StatusCode::SERVICE_UNAVAILABLE,
                Some(2) => StatusCode::BAD_REQUEST,
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            };
            error(status, message)
        }
    }
}

/// The page config as JSON, safe inside a `<script>` element.
///
/// What: `<`, `>` and `&` are escaped as `\u` sequences so no value can
/// close the script element.
fn page_config(rp_origin: &str, csrf: &str) -> String {
    json!({ "rp_origin": rp_origin, "csrf": csrf })
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// `GET /tools/presence/`: the page, for the https MagicDNS origin only.
///
/// What: the guard already required the https front; a request without its
/// mark, or a bridge without a token, is refused here too (fail closed).
/// Test: `page_refuses_off_a_secure_origin`.
pub async fn page(State(state): State<PresenceState>, request: Request) -> Response {
    let Some(served) = request.extensions().get::<ServedOverHttps>() else {
        return Refusal::NeedsHttps.into_response();
    };
    let Some(token) = state.bridge.token() else {
        return Refusal::Csrf.into_response();
    };
    let config = page_config(&format!("https://{}", served.name()), &token.to_hex());
    let html = PAGE_HTML.replacen(CONFIG_PLACEHOLDER, &config, 1);
    let mut response = (StatusCode::OK, html).into_response();
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, PAGE_CSP),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// `GET /tools/presence`: to the page.
pub async fn redirect() -> Redirect {
    Redirect::permanent(PAGE_PATH)
}

/// Any other `/api/presence*` or `/tools/presence/*` path: 404, never a dial.
pub async fn unknown() -> Response {
    error(StatusCode::NOT_FOUND, "no such presence route")
}

/// The params `verb` sends: `{}` for the two reads, else the body's object.
fn params(verb: Verb, body: &[u8]) -> Result<Value, Response> {
    if matches!(verb, Verb::Status | Verb::Pending) {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(error(
            StatusCode::BAD_REQUEST,
            "the body must be a JSON object",
        )),
    }
}

/// `POST /api/presence/<verb>`: one tm call.
///
/// Why: the browser cannot dial tm's socket.
/// What: reads at most [`MAX_BODY_BYTES`], forwards the body object as the
/// params of `verb`'s literal method, and answers tm's result as 200 or the
/// failure through [`dial_error_response`].
/// Test: `routes_dial_the_literal_method_names`, `tm_unreachable_is_503_not_ok`.
pub async fn call(state: PresenceState, verb: Verb, request: Request) -> Response {
    let body: Body = request.into_body();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return Refusal::TooLarge.into_response();
    };
    let params = match params(verb, &bytes) {
        Ok(params) => params,
        Err(response) => return response,
    };
    match state.bridge.dial().call(verb, params).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => {
            tracing::warn!(method = verb.method(), error = ?DialKind(&e), "presence call failed");
            dial_error_response(&e)
        }
    }
}

/// The failure kind for the log line, without tm's message.
struct DialKind<'a>(&'a DialError);

impl std::fmt::Debug for DialKind<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            DialError::Unavailable => f.write_str("unavailable"),
            DialError::Transport => f.write_str("transport"),
            DialError::Refused { exit, .. } => write!(f, "refused(exit={exit:?})"),
        }
    }
}
