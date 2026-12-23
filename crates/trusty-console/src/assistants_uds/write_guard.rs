//! The write guards on the assistants routes: same-origin (#11748) and the
//! plan-write owner rule (#13133).
//!
//! Why: the console has no login. A write from the browser page must name
//! the console's own `Origin`. On the tailnet listener a plan write is
//! accepted only from the configured owner login, by whois; anything else is
//! refused (#13133).
//! What: [`require_same_origin`] guards the ask POST; [`require_plan_writer`]
//! guards plan create, delete, pause and resume.
//! Test: `tests/assistants_ask.rs`, `tests/assistants_plans.rs`,
//! `plan_writer_tests.rs`.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header::ORIGIN};
use axum::middleware::Next;
use axum::response::Response;
use tracing::warn;

use super::owner_origin::is_owner_login;
use super::routes::error;
use crate::routes::origin_guard::WriteOrigins;
use crate::tailnet_peer::AdmittedBy;

/// Why `headers` carry no trusted `Origin`, or `Ok` when they do.
fn same_origin(headers: &HeaderMap, self_origins: &WriteOrigins) -> Result<(), &'static str> {
    match headers.get(ORIGIN).map(|v| v.to_str()) {
        None => Err("missing"),
        Some(Err(_)) => Err("not UTF-8"),
        Some(Ok(o)) if self_origins.trusts(o) => Ok(()),
        Some(Ok(_)) => Err("not this console"),
    }
}

/// The `403` for a write with no trusted `Origin`, logged with `reason`.
fn origin_refusal(reason: &'static str, req: &Request) -> Response {
    warn!(
        reason,
        path = req.uri().path(),
        "assistants: refused a write whose Origin is {reason}"
    );
    error(
        StatusCode::FORBIDDEN,
        "a write needs the console's own Origin header",
    )
}

/// Refuse with `403` a write whose `Origin` is missing or not the console's own.
///
/// Why: #11748 item 6. The router-wide write guard admits a POST with no
/// `Origin` (for `curl` and `tm`); a model run from the browser page must
/// name its origin.
/// What: the `Origin` must be present and trusted by [`WriteOrigins`]:
/// loopback, a bound self-origin, or (#11749, `--tailscale`) this node's
/// MagicDNS origin. The per-listener guards have already pinned it to this
/// listener's own authority.
/// Test: `ask_with_a_foreign_origin_is_403`, `ask_with_no_origin_is_403`
/// (`tests/assistants_ask.rs`).
pub(super) async fn require_same_origin(
    State(self_origins): State<WriteOrigins>,
    req: Request,
    next: Next,
) -> Response {
    if let Err(reason) = same_origin(req.headers(), &self_origins) {
        return origin_refusal(reason, &req);
    }
    next.run(req).await
}

/// What [`require_plan_writer`] reads: the trusted origins and the owner login.
#[derive(Clone)]
pub(super) struct PlanWriteGuard {
    /// The origins [`require_same_origin`] trusts.
    pub(super) origins: WriteOrigins,
    /// The configured owner login (`assistants.owner_login`, or
    /// `TRUSTY_CONSOLE_OWNER_LOGIN`), resolved without the owner token file
    /// an ask needs; `None` means no tailnet plan write is anyone's.
    pub(super) owner_login: Option<Arc<str>>,
}

/// Admit a plan write by listener: the tailnet owner by whois login, any
/// other listener by the console's own `Origin`.
///
/// Why: #13133. A plan write changes what an
/// assistant runs unattended, so on the tailnet it must be the owner's.
/// What: a request the tailnet peer gate admitted passes only when
/// [`is_owner_login`] holds — the #13070 check: an untagged whois identity
/// whose login equals the configured owner login. The login alone is enough;
/// the owner token file and header are the ask's rule, not this one. A
/// non-owner login, a failed or missing whois, and an unset or blank owner
/// login are `403` before the handler
/// runs, so `ta` is never called. The tailnet gate has already refused a
/// foreign `Origin`, so no `Origin` is needed here. Every other request
/// (loopback, which includes `tailscale serve` traffic) keeps
/// [`require_same_origin`]'s rule.
/// Test: `plan_writer_tests::the_tailnet_owner_creates_updates_and_deletes_without_an_origin`,
/// `plan_writer_tests::the_owner_login_alone_admits_tailnet_plan_writes`,
/// `plan_writer_tests::another_tailnet_login_is_403_and_writes_nothing`,
/// `plan_writer_tests::a_plan_write_without_a_whois_identity_is_403_and_writes_nothing`,
/// `plan_writes_need_the_consoles_origin` (`tests/assistants_plans.rs`).
pub(super) async fn require_plan_writer(
    State(guard): State<PlanWriteGuard>,
    req: Request,
    next: Next,
) -> Response {
    let admitted = req.extensions().get::<AdmittedBy>();
    // #13133: on the tailnet the whois login decides, never the Origin.
    if matches!(admitted, Some(AdmittedBy::Tailnet { .. })) {
        if is_owner_login(admitted, guard.owner_login.as_deref()) {
            return next.run(req).await;
        }
        warn!(
            path = req.uri().path(),
            "assistants: refused a tailnet plan write that is not the owner's login"
        );
        return error(
            StatusCode::FORBIDDEN,
            "a plan write on the tailnet needs the configured owner's login",
        );
    }
    if let Err(reason) = same_origin(req.headers(), &guard.origins) {
        return origin_refusal(reason, &req);
    }
    next.run(req).await
}
