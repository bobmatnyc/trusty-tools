//! The presence routes' request guard (#13963 slice 1).
//!
//! Why: a presence route approves a device grant, and WebAuthn only binds an
//! assertion to an https origin. The console serves https only behind
//! `tailscale serve`, which reaches the loopback listener, so these routes
//! admit that path alone: the inverse of the secrets guard, which refuses
//! everything but plain loopback.
//! What: [`guard`], the middleware, decides in three steps.
//! 1. [`check_transport`]: a tailnet-listener request, one not admitted by
//!    the loopback guard, and one not admitted under the https MagicDNS
//!    name are all [`Refusal::NeedsHttps`]. These read only the listener's
//!    marks.
//! 2. The client socket's owner uid, from the kernel socket table
//!    ([`super::peer_uid`]): admitted only when it is this user's or root's
//!    (the tailscaled that `tailscale serve` runs). Any other uid, a
//!    tailscaled under its own non-root uid included, is
//!    [`Refusal::ForeignPeer`]; an unreadable owner is
//!    [`Refusal::PeerUnreadable`]. This runs before any header check, so
//!    another user learns nothing about the configured login (#13963).
//! 3. [`check_request`]: `Host`/`Origin` again (`https://<name>`); the
//!    tailnet login header that `tailscale serve` sets, against the
//!    configured login; the method (`GET` for the page, `POST` for the
//!    API); an `Origin` and the CSRF header on every `POST`; a declared
//!    body over the cap.
//!
//! The login header is not an owner check: a process of this user or root
//! can still forge it on the raw loopback socket (#13963). A refusal logs
//! the route and reason.
//! Test: `plain_http_tailnet_listener_is_refused`, `plain_loopback_is_refused`,
//! `foreign_login_is_refused`, `missing_origin_is_refused_on_post`,
//! `a_foreign_uid_peer_with_valid_serve_headers_is_refused`,
//! `a_root_peer_with_valid_serve_headers_is_admitted`,
//! `a_foreign_uid_with_a_wrong_login_gets_the_uid_refusal`.

use std::borrow::Cow;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::peer_uid::{PeerUid, peer_uid};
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
    /// No login is configured, or the tailnet login header that `tailscale
    /// serve` sets names another login (forgeable by a process of this user
    /// or root, #13963).
    LoginHeader,
    /// The client socket belongs to the given uid, neither this user's nor
    /// root's.
    ForeignPeer(u32),
    /// The client socket's owner could not be read.
    PeerUnreadable,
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
    pub fn parts(self) -> (StatusCode, Cow<'static, str>) {
        let text = match self {
            // #13963: the uid is named; a non-root tailscaled is a stated limit.
            Self::ForeignPeer(uid) => {
                return (
                    StatusCode::FORBIDDEN,
                    Cow::Owned(format!("peer uid {uid} is not this console's user or root")),
                );
            }
            Self::PeerUnreadable => "peer uid unreadable",
            Self::NeedsHttps => NEEDS_HTTPS,
            Self::Origin => "request is not from this console's https page",
            Self::LoginHeader => {
                "the tailscale serve login header does not name the configured login"
            }
            Self::Preflight => "cross-origin requests are not served",
            Self::MethodNotAllowed => {
                return (
                    StatusCode::METHOD_NOT_ALLOWED,
                    Cow::Borrowed("method not allowed"),
                );
            }
            Self::Csrf => "the page token is missing or stale; reload the page",
            Self::TooLarge => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Cow::Borrowed("request body is too large"),
                );
            }
        };
        (StatusCode::FORBIDDEN, Cow::Borrowed(text))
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

/// Whether the tailnet login header that `tailscale serve` sets names
/// `login`.
///
/// What: the configured login, trimmed and non-empty, must equal the single
/// [`USER_LOGIN_HEADER`] value exactly. Not an owner check: a same-uid local
/// process can still forge the header on the raw loopback socket (#13963).
fn login_header_matches(headers: &HeaderMap, login: Option<&str>) -> bool {
    let Some(login) = login.map(str::trim).filter(|l| !l.is_empty()) else {
        return false;
    };
    single(headers, USER_LOGIN_HEADER) == Some(login)
}

/// Step 1: whether `request` came through the https `tailscale serve` front.
///
/// What: reads only the listener's marks; see the module docs.
/// Test: `plain_http_tailnet_listener_is_refused`, `plain_loopback_is_refused`.
pub fn check_transport(request: &Request) -> Result<(), Refusal> {
    let ext = request.extensions();
    // #13963: the plain-HTTP tailnet listener tags every request.
    if ext.get::<TailnetRequest>().is_some() {
        return Err(Refusal::NeedsHttps);
    }
    if !matches!(ext.get::<AdmittedBy>(), Some(AdmittedBy::Loopback)) {
        return Err(Refusal::NeedsHttps);
    }
    if ext.get::<ServedOverHttps>().is_none() {
        return Err(Refusal::NeedsHttps);
    }
    Ok(())
}

/// Step 3: the header, method, CSRF and size checks.
///
/// What: see the module docs; `Ok(())` admits it. A request without the
/// https mark is [`Refusal::NeedsHttps`] here too (fail closed).
/// Test: `foreign_login_is_refused`, `missing_origin_is_refused_on_post`.
pub fn check_request(state: &PresenceState, request: &Request) -> Result<(), Refusal> {
    let Some(served) = request.extensions().get::<ServedOverHttps>() else {
        return Err(Refusal::NeedsHttps);
    };
    let headers = request.headers();
    let allowed = SelfAuthorities::exact(served.name());
    if check_target_with_scheme(headers, request.uri(), &allowed, "https").is_err() {
        return Err(Refusal::Origin);
    }
    if !login_header_matches(headers, state.login.as_deref()) {
        return Err(Refusal::LoginHeader);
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

/// The guard: transport, then the client's uid, then the headers.
///
/// What: see the module docs. #13963: the uid step precedes every header
/// check, since another uid can forge every header on the raw loopback
/// socket.
/// Test: `a_foreign_uid_with_a_wrong_login_gets_the_uid_refusal`,
/// `a_foreign_uid_peer_with_valid_serve_headers_is_refused`.
pub async fn guard(State(state): State<PresenceState>, request: Request, next: Next) -> Response {
    let checked = match check_transport(&request) {
        Ok(()) => match peer_uid(request.extensions(), state.bridge.uid_of()).await {
            PeerUid::Admitted => check_request(&state, &request),
            PeerUid::Foreign(uid) => Err(Refusal::ForeignPeer(uid)),
            PeerUid::Unreadable => Err(Refusal::PeerUnreadable),
        },
        Err(refusal) => Err(refusal),
    };
    match checked {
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
