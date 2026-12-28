//! The guards on the assistants routes: same-origin (#11748), the plan-write
//! owner rule (#13133), and that rule on the configuration and history routes
//! (#14320).
//!
//! Why: the console has no login. A write from the browser page must name
//! the console's own `Origin`. On the tailnet listener a plan write is
//! accepted only from the configured owner login, by whois; anything else is
//! refused (#13133).
//! What: [`require_same_origin`] guards the ask POST; [`require_plan_writer`]
//! guards plan create, delete, pause and resume, and the configuration writes;
//! [`require_owner_access`] guards every configuration route, reads included,
//! the turn and handoff histories, and the plan list (#12800).
//! Both take their decision from [`owner_rule`].
//! Test: `tests/assistants_ask.rs`, `tests/assistants_plans.rs`,
//! `plan_writer_tests.rs`, `config_access_tests.rs`.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header::ORIGIN};
use axum::middleware::Next;
use axum::response::Response;
use tracing::warn;

use super::owner_origin::is_owner_login;
use super::routes::error;
use crate::routes::origin_guard::WriteOrigins;
use crate::tailnet_peer::{AdmittedBy, ServedOverHttps};

/// The header a console page sends, as `1`, on an owner-only read (#14320).
///
/// Why: a browser sends no `Origin` on a same-origin `GET`. It sends a custom
/// header cross-origin only after a preflight, which the console refuses.
/// Test: `config_access_tests::the_consoles_own_reads_are_served`.
pub(super) const PAGE_READ_HEADER: &str = "x-ta-console-read";

/// Headers a proxy adds. A request with one needs an `Origin`, as a write does.
const PROXY_HEADERS: [&str; 4] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "tailscale-user-login",
];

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

/// Why [`owner_rule`] refused a request.
enum Refused {
    /// A tailnet request that is not the configured owner's.
    NotOwner,
    /// No `Origin` header.
    NoOrigin,
    /// An `Origin` that is not the console's own, and why.
    Origin(&'static str),
}

/// The owner rule: the configured owner's whois login on the tailnet, the
/// console's own `Origin` on any other listener.
///
/// Why: #14320 — the writes and the owner-only reads take one decision.
/// Test: `plan_writer_tests::another_tailnet_login_is_403_and_writes_nothing`,
/// `config_access_tests::a_tailnet_read_by_another_login_is_refused`.
fn owner_rule(guard: &PlanWriteGuard, req: &Request) -> Result<(), Refused> {
    let admitted = req.extensions().get::<AdmittedBy>();
    // #13133: on the tailnet the whois login decides, never the Origin.
    if matches!(admitted, Some(AdmittedBy::Tailnet { .. })) {
        return if is_owner_login(admitted, guard.owner_login.as_deref()) {
            Ok(())
        } else {
            Err(Refused::NotOwner)
        };
    }
    if !req.headers().contains_key(ORIGIN) {
        return Err(Refused::NoOrigin);
    }
    same_origin(req.headers(), &guard.origins).map_err(Refused::Origin)
}

/// Whether a request with no `Origin` is a console page's own read.
///
/// What: one [`PAGE_READ_HEADER`] equal to `1`, on plain loopback: neither
/// the https serve front nor a [`PROXY_HEADERS`] header.
/// Test: `config_access_tests::a_proxied_read_needs_an_origin`,
/// `config_access_tests::a_read_without_the_header_or_an_origin_is_refused`.
fn is_page_read(req: &Request) -> bool {
    let mut values = req.headers().get_all(PAGE_READ_HEADER).iter();
    values.next().is_some_and(|v| v == "1") && values.next().is_none() && is_direct(req)
}

/// Whether nothing stands between the client and this listener: neither the
/// https serve front nor a [`PROXY_HEADERS`] header.
/// Test: `config_access_tests::a_proxied_read_needs_an_origin`,
/// `contacts_routes_tests::only_this_mac_reaches_the_contacts`.
pub(super) fn is_direct(req: &Request) -> bool {
    req.extensions().get::<ServedOverHttps>().is_none()
        && !PROXY_HEADERS.iter().any(|h| req.headers().contains_key(*h))
}

/// Admit a configuration or history request that passes the owner rule of the
/// writes.
///
/// Why: #14320 — reads apply the same owner rule as writes.
/// What: [`owner_rule`], or on plain loopback a console page's own read
/// ([`is_page_read`]). A present `Origin` always decides, and the header never
/// counts on the tailnet. A refusal is one fixed `403` before the handler
/// runs, so it says nothing about the instance and `ta` never starts. It is a
/// layer over the whole configuration router and on the `turns`, `handoffs`
/// and plan-list routes; a write also passes [`require_plan_writer`], which
/// takes no page header.
/// Test: `config_access_tests.rs`.
pub(super) async fn require_owner_access(
    State(guard): State<PlanWriteGuard>,
    req: Request,
    next: Next,
) -> Response {
    let ruled = owner_rule(&guard, &req);
    let (reason, message) = match ruled {
        Ok(()) => return next.run(req).await,
        Err(Refused::NoOrigin) if is_page_read(&req) => return next.run(req).await,
        Err(Refused::NotOwner) => (
            "not the owner's login",
            "this assistants route on the tailnet needs the configured owner's login",
        ),
        Err(Refused::NoOrigin) => ("missing Origin", PAGE_ORIGIN_NEEDED),
        Err(Refused::Origin(reason)) => (reason, PAGE_ORIGIN_NEEDED),
    };
    warn!(
        reason,
        path = req.uri().path(),
        "assistants: refused an owner-only request"
    );
    error(StatusCode::FORBIDDEN, message)
}

/// The refusal text of [`require_owner_access`] off the tailnet.
const PAGE_ORIGIN_NEEDED: &str = "this assistants route needs the console's own Origin header";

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
    let ruled = owner_rule(&guard, &req);
    match ruled {
        Ok(()) => next.run(req).await,
        Err(Refused::NotOwner) => {
            warn!(
                path = req.uri().path(),
                "assistants: refused a tailnet plan write that is not the owner's login"
            );
            error(
                StatusCode::FORBIDDEN,
                "a plan write on the tailnet needs the configured owner's login",
            )
        }
        Err(Refused::NoOrigin) => origin_refusal("missing", &req),
        Err(Refused::Origin(reason)) => origin_refusal(reason, &req),
    }
}
