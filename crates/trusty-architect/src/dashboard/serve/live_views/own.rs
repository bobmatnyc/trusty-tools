//! The handlers that write their own response, and the cancel's write guard.
//!
//! Why: `dashboard-serve.py` hands `/api/alerts`, `/api/share`,
//! `/api/remind`, `/api/add`, `/api/projects/<verb>` and `/api/secrets/...`
//! to modules that write their own answer; the writes among them pass
//! `dashboard_secrets.refusal` (Origin, Host, Content-Type, the per-launch
//! CSRF token) first.
//! What: [`handle`] serves `Alerts` (`dashboard_alerts.handle`: architect
//! mode, no extra segment, `GET`/`HEAD`, then `build(architect_il, inbox,
//! since)`); `Add`, `Remind` and `Lifecycle` go to [`super::writes`] behind
//! the ported guard (#12717 PR3b); `Share` goes to [`super::share`] (#12717
//! PR3c-1); `Secrets` answers the route table's 404. [`write_refusal`] is the
//! build cancel's guard: [`super::csrf::Csrf::refusal`] with verb `list`, at
//! the port and tailnet names [`GuardSite`] holds (#12717 PR3c-1).
//! Departure: the reminders read `<il>/.trusty-mpm/datg/state.json`, the
//! `datg.paths` answer for a server outside tmux with no `DATG_STATE_DIR`
//! or `DATG_SESSION`.
//! Test: `live_views_alerts_answer_and_deferred_routes_404`,
//! `live_views_refuse_every_guarded_write` (src/dashboard/serve/live_views/tests.rs),
//! `writes_without_a_token_change_nothing` (tests/dashboard_writes_pr3b.rs),
//! `build_cancel_through_the_live_server` (tests/dashboard_cancel_pr3c.rs).
// #12717: PR1.

use std::io;
use std::path::Path;

use super::LiveViews;
use super::csrf::Refusal;
use crate::dashboard::serve::ServeOptions;
use crate::dashboard::serve::seam::{Exchange, OwnRoute};
use crate::dashboard::views::alerts;

/// The page's own origin port and tailnet names, as the guard reads them.
// #12717: PR3c-1, the cancel's guard has no `Exchange`; the views keep both.
pub(super) struct GuardSite {
    port: u16,
    names: Vec<String>,
}

impl GuardSite {
    /// The port and names `opts` serves under.
    pub(super) fn new(opts: &ServeOptions) -> Self {
        Self {
            port: opts.port,
            names: opts.tailnet_names.clone(),
        }
    }
}

/// `dashboard_secrets.refusal(method, verb, headers, port, names)`.
pub(super) fn write_refusal(
    v: &LiveViews,
    method: &str,
    verb: &str,
    header: &dyn Fn(&str) -> Option<String>,
) -> Option<Refusal> {
    // #12717: PR3c-1, the real guard replaces the blanket 403.
    v.csrf
        .refusal(method, verb, header, v.site.port, &v.site.names)
}

/// One own route.
///
/// # Errors
/// The response write failed.
pub(super) fn handle(
    v: &LiveViews,
    route: OwnRoute,
    parts: &[String],
    ex: &mut dyn Exchange,
) -> io::Result<()> {
    match route {
        OwnRoute::Alerts => alerts_route(v, parts, ex),
        // #12717: PR3b, the guarded ledger writes.
        OwnRoute::Add => super::writes::add(v, parts, ex),
        OwnRoute::Remind => super::writes::remind(v, parts, ex),
        OwnRoute::Lifecycle => super::writes::projects(v, parts, ex),
        // #12717: PR3c-1, `dashboard_share.handle`.
        OwnRoute::Share => super::share::handle(v, parts, ex),
        // #12717: deferred to PR3c-2: `dashboard_secrets`; the route table's
        // 404, as with the module not shipped.
        OwnRoute::Secrets => ex.err(404, "not_found", "no such path"),
    }
}

/// `dashboard_alerts.handle(handler, parts, q)`.
fn alerts_route(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
    if !v.architect || !parts.is_empty() {
        return ex.err(404, "not_found", "no such path");
    }
    if !matches!(ex.method(), "GET" | "HEAD") {
        return ex.err(405, "method_not_allowed", "GET only");
    }
    let since = alerts::since_of(
        ex.query()
            .iter()
            .find(|(k, _)| k == "since")
            .map(|(_, vals)| vals.as_slice()),
    );
    let state = state_path(&v.src.architect_il);
    let inbox = v.inbox.to_string_lossy().into_owned();
    match alerts::build(Ok(&state), &inbox, &since, v.now()) {
        Ok(body) => ex.send_json(200, &body),
        Err(e) => {
            tracing::warn!("internal error on {} /api/alerts: {e}", ex.method());
            ex.err(500, "internal", "internal error")
        }
    }
}

/// `datg.paths(il_project)[1]` for the legacy single directory.
fn state_path(il: &Path) -> String {
    il.join(".trusty-mpm")
        .join("datg")
        .join("state.json")
        .to_string_lossy()
        .into_owned()
}
