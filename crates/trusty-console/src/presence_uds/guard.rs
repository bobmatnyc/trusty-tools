//! The presence routes' request guard (#13963 slice 1).
//!
//! Why: a presence route approves a device grant, and WebAuthn only binds an
//! assertion to an https origin. The console serves https only behind
//! `tailscale serve`, which reaches the loopback listener, so these routes
//! admit that path alone: the inverse of the secrets guard, which refuses
//! everything but plain loopback.
//! What: [`check`], one pure decision per request, in this order: a
//! tailnet-listener request, a request not admitted by the loopback guard,
//! and one not admitted under the https MagicDNS name are all
//! [`Refusal::NeedsHttps`]; then `Host`/`Origin` again (`https://<name>`);
//! the owner login; the method (`GET` for the page, `POST` for the API); an
//! `Origin` and the CSRF header on every `POST`; a declared body over the
//! cap. [`guard`] is the middleware; a refusal logs the route and reason.
//! Test: `plain_http_tailnet_listener_is_refused`, `plain_loopback_is_refused`,
//! `foreign_login_is_refused`, `missing_origin_is_refused_on_post`.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{
    CSRF_HEADER, MAX_BODY_BYTES, NEEDS_HTTPS, PAGE_PREFIX, PresenceState, USER_LOGIN_HEADER,
};
use crate::tailnet_peer::{
    AdmittedBy, SelfAuthorities, ServedOverHttps, TailnetRequest, check_target_with_scheme,
};

/// Why the guard refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not the https `tailscale serve` path.
    NeedsHttps,
    /// `Host` or `Origin` is not `https://<this node's MagicDNS name>`, or a
    /// `POST` carried no `Origin`.
    Origin,
    /// No owner login is configured, or the request names another login.
    NotOwner,
    /// `OPTIONS`: no cross-origin caller is served.
    Preflight,
    /// The wrong method for the route.
    MethodNotAllowed,
    /// The CSRF header is absent or wrong, or no token could be minted.
    Csrf,
    /// The declared body is over [`MAX_BODY_BYTES`].
    TooLarge,
}

impl Refusal {
    /// The status and the message the page shows.
    pub fn parts(self) -> (StatusCode, &'static str) {
        match self {
            Self::NeedsHttps => (StatusCode::FORBIDDEN, NEEDS_HTTPS),
            Self::Origin => (
                StatusCode::FORBIDDEN,
                "request is not from this console's https page",
            ),
            Self::NotOwner => (
                StatusCode::FORBIDDEN,
                "device approval is for the configured owner only",
            ),
            Self::Preflight => (
                StatusCode::FORBIDDEN,
                "cross-origin requests are not served",
            ),
            Self::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
            Self::Csrf => (
                StatusCode::FORBIDDEN,
                "the page token is missing or stale; reload the page",
            ),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "request body is too large"),
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, message) = self.parts();
        // #13963: a refusal never reads as an approval.
        (status, Json(json!({ "error": message, "approved": false }))).into_response()
    }
}

/// The one value of `name`, or `None` when absent, repeated or not text.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

/// Whether the request names `owner_login` in the `tailscale serve` header.
///
/// What: the configured login, trimmed and non-empty, must equal the single
/// [`USER_LOGIN_HEADER`] value exactly.
fn is_owner(headers: &HeaderMap, owner_login: Option<&str>) -> bool {
    let Some(login) = owner_login.map(str::trim).filter(|l| !l.is_empty()) else {
        return false;
    };
    single(headers, USER_LOGIN_HEADER) == Some(login)
}

/// Decide whether `request` may reach a presence handler.
///
/// What: see the module docs; `Ok(())` admits it.
/// Test: the guard tests in `tests.rs`.
pub fn check(state: &PresenceState, request: &Request) -> Result<(), Refusal> {
    let ext = request.extensions();
    // #13963: the plain-HTTP tailnet listener tags every request.
    if ext.get::<TailnetRequest>().is_some() {
        return Err(Refusal::NeedsHttps);
    }
    if !matches!(ext.get::<AdmittedBy>(), Some(AdmittedBy::Loopback)) {
        return Err(Refusal::NeedsHttps);
    }
    let Some(served) = ext.get::<ServedOverHttps>() else {
        return Err(Refusal::NeedsHttps);
    };
    let headers = request.headers();
    let allowed = SelfAuthorities::exact(served.name());
    if check_target_with_scheme(headers, request.uri(), &allowed, "https").is_err() {
        return Err(Refusal::Origin);
    }
    if !is_owner(headers, state.owner_login.as_deref()) {
        return Err(Refusal::NotOwner);
    }
    let method = request.method();
    if method == Method::OPTIONS {
        return Err(Refusal::Preflight);
    }
    // The page side (`/tools/presence*`) is read-only; the API is POST-only.
    if request.uri().path().starts_with(PAGE_PREFIX) {
        return if method == Method::GET {
            Ok(())
        } else {
            Err(Refusal::MethodNotAllowed)
        };
    }
    if method != Method::POST {
        return Err(Refusal::MethodNotAllowed);
    }
    if !headers.contains_key(header::ORIGIN) {
        return Err(Refusal::Origin);
    }
    let csrf_ok = match (state.bridge.token(), single(headers, CSRF_HEADER)) {
        (Some(token), Some(sent)) => token.matches(sent),
        _ => false,
    };
    if !csrf_ok {
        return Err(Refusal::Csrf);
    }
    let declared =
        single(headers, header::CONTENT_LENGTH.as_str()).and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|len| len > MAX_BODY_BYTES) {
        return Err(Refusal::TooLarge);
    }
    Ok(())
}

/// Middleware form of [`check`].
pub async fn guard(State(state): State<PresenceState>, request: Request, next: Next) -> Response {
    match check(&state, &request) {
        Ok(()) => next.run(request).await,
        Err(refusal) => {
            // #13963: route and reason only, never a body or a header value.
            tracing::warn!(
                route = request.uri().path(),
                reason = ?refusal,
                "presence page refused a request"
            );
            refusal.into_response()
        }
    }
}
