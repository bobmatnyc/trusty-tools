//! `page_headers` in the broker: `headers.rs` on the real sessions, grants and workers (#14102).
//!
//! Why: the record of the headers in force must see the same grants, sessions
//! and connections every other op runs under, and must hear of each end.
//! What: [`run`] is the op, on the session's leased tab; [`Workers`] answers
//! what `headers.rs` asks of the broker. The ends come from
//! `broker_agent::agent` (session), `Core::retire` (grant), `Core::forget`
//! (connection) and [`tab_gone`] (tab): each removes its row first, marks the
//! headers under the same `Core` lock, and then calls
//! [`Core::settle_headers`]. A lease that is released or expires ends nothing;
//! [`take_over`] clears the headers when another session takes the tab.
//! Test: `headers_op_tests.rs`; `tests/parity_pages/headers.rs`.

use std::sync::Arc;

use crate::broker::Core;
use crate::grants::Grant;
use crate::headers::{self, Command, Owner, Plan, Worker};
use crate::headers_grant::Vault;
use crate::pages::Stop;
use crate::pages_ops::{Leased, Ran, Session, renew};
use crate::pyjson::Json;
use crate::refusal::{Refusal, with_reload_next};

/// The `reason` of a takeover refused because the clear was not confirmed.
const UNCLEARED: &str = "other_session_headers_not_cleared";

/// The broker's worker connections, as `headers.rs` uses them.
pub(crate) struct Workers(pub(crate) Arc<Core>);

impl Worker for Workers {
    /// Test: `a_set_needs_its_grant_its_session_and_its_connection`,
    /// `a_set_needs_its_own_lease_on_the_tab`,
    /// `a_worker_lost_during_the_vault_read_keeps_the_session` in `tests/parity_pages.rs`.
    fn live(&self, owner: &Owner) -> Result<(), Refusal> {
        let inner = self.0.lock();
        let grant = |g: &Grant| g.active && g.ident == owner.grant;
        let session = inner.sessions.iter().any(|s| s.id == owner.session);
        if !(session && inner.grants.iter().any(grant)) {
            return Err(Refusal::new("GrantEnded"));
        }
        let mut peers = inner.peers.iter();
        if !peers.any(|p| p.generation == owner.generation) {
            return Err(Refusal::new("BrowserDisconnected"));
        }
        let mut claims = inner.claims.iter().filter(|c| c.tab == owner.tab);
        if !claims.any(|c| c.generation == owner.generation && c.owner_session == owner.session) {
            return Err(Refusal::new("StaleLease"));
        }
        Ok(())
    }

    /// `Peer::page` itself: `pages_ops::send` would end the grant on an answer
    /// that a clear must survive.
    async fn send(&self, command: Command) -> Result<Json, Refusal> {
        let Command { to, args } = command;
        let peer = {
            let inner = self.0.lock();
            let mut peers = inner.peers.iter();
            peers.find(|p| p.generation == to.generation).cloned()
        };
        let peer = peer.ok_or_else(|| Refusal::new("BrowserDisconnected"))?;
        peer.page(&*self.0.entropy, headers::OP, &to.grant, args)
            .await
    }

    fn drop_connection(&self, generation: &str) {
        let mut inner = self.0.lock();
        let peer = inner.peers.iter().find(|p| p.generation == generation);
        if let Some(peer) = peer.cloned() {
            self.0.forget(&mut inner, &peer);
        }
    }
}

impl Core {
    /// Clear the headers whose owner ended, in a task of its own.
    ///
    /// Why: the clear waits for the worker, and its callers hold the `Core`
    /// lock. Call it only when an `end_*` found an entry: a set ran then, so
    /// there is a runtime to spawn on.
    /// Test: `a_session_end_clears_its_headers_and_a_lease_end_does_not` in
    /// `tests/parity_pages.rs`.
    pub(crate) fn settle_headers(&self) {
        if let Some(core) = self.this.upgrade() {
            tokio::spawn(async move {
                core.headers.settle(&Workers(Arc::clone(&core))).await;
            });
        }
    }
}

/// Run `page_headers` on the session's leased tab.
///
/// Why: the headers outlive the lease, so only the right to set them comes
/// from it. What: the lease counts as in use while the vault is read, which
/// can outlast it; a set renews it, and a closed tab drops it. The op is not
/// journaled (see `headers.rs`).
/// Test: `a_set_reaches_the_worker_once_and_leaves_no_trace`,
/// `a_worker_refusal_of_a_set_reaches_the_agent`,
/// `a_lease_is_in_use_while_its_set_runs` in `tests/parity_pages.rs`.
pub(crate) async fn run(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    claim: &Leased,
    request: &Json,
) -> Result<Ran, Stop> {
    let owner = Owner {
        generation: claim.peer.generation.clone(),
        tab: claim.tab,
        grant: grant.ident.clone(),
        session: session.id,
    };
    let vault = Arc::new(Vault {
        dir: core.state.clone(),
        socket: core.secrets_socket.clone(),
    });
    let busy = |busy| core.lock().with_claim(&claim.token, |c| c.busy = busy);
    busy(true);
    let workers = Workers(Arc::clone(core));
    let done = core.headers.run(&owner, request, vault, &workers).await;
    busy(false);
    match done {
        Ok(reply) => {
            renew(core, &claim.token);
            let origin = reply.get("origin").and_then(Json::as_str);
            let origin = origin.map(str::to_owned);
            Ok((reply, Some(claim.tab), origin))
        }
        Err(exc) => {
            if exc.code == "TabNotFound" {
                core.lock().drop_claim(&claim.token);
            }
            Err(with_reload_next(headers::OP, exc).into())
        }
    }
}

/// Clear another session's headers on `tab` before `session` acts there.
///
/// Why: every path that gives a session an existing tab calls this once its
/// claim stands: `pages_select::select`, `pages_orphans::close` and
/// `close_tab`. What: `HeadersFailed` with a fixed reason when the clear was
/// not confirmed; the connection is dropped then, which ends every lease on it
/// and makes the extension remove its rules, so a retry can succeed; until
/// Chrome confirms the removal the extension refuses the retry's probe. The same
/// when earlier commands took too long; then nothing changed but the refusal.
/// Test: `a_takeover_whose_clear_is_not_confirmed_is_refused`,
/// `an_opener_clears_another_sessions_headers_before_it_closes_the_tab`,
/// `close_orphans_clears_another_sessions_headers_first` in `tests/parity_pages.rs`;
/// `a_takeover_that_gets_no_turn_leaves_no_lease`.
pub(crate) async fn take_over(
    core: &Arc<Core>,
    session: &Session,
    generation: &str,
    tab: i64,
) -> Result<(), Refusal> {
    let workers = Workers(Arc::clone(core));
    let headers = &core.headers;
    let taken = headers.take_over(generation, tab, session.id, &workers);
    taken.await.map_err(|_| {
        Refusal::new("HeadersFailed")
            .with("tab", tab)
            .with("reason", UNCLEARED)
            .with("retryable", true)
    })
}

/// Another op's refusal `exc` on `tab`: when the tab is gone, so are its headers.
///
/// Test: `a_tab_reported_gone_clears_its_headers` in `tests/parity_pages.rs`.
pub(crate) fn tab_gone(core: &Core, tab: Option<&(String, i64)>, exc: &Refusal) {
    if let Some((generation, tab)) = tab.filter(|_| exc.code == "TabNotFound")
        && core.headers.end_tab(generation, *tab)
    {
        core.settle_headers();
    }
}

/// The exact origin and the header names a `page_headers` audit line carries.
///
/// Why: a malformed call may hold a literal secret in any field. What: both
/// come from a call that passed validation; any other call or op has neither.
/// Test: `a_refused_call_is_audited_without_its_input`.
pub(crate) fn audited(op: &str, request: &Json) -> (Option<Json>, Option<Json>) {
    if op != headers::OP {
        return (None, None);
    }
    match headers::frame_plan(request) {
        Ok(Plan::Set { origin, headers }) => {
            let names = headers.iter().map(|h| Json::from(h.name.as_str()));
            let names = Json::Array(names.collect());
            (Some(Json::from(origin.as_str())), Some(names))
        }
        Ok(Plan::Clear) => (None, Some(Json::Array(Vec::new()))),
        Err(_) => (None, None),
    }
}

/// The fixed reason of a refused header value, for the audit line.
///
/// Why: `SecretRefused` alone does not tell an unlisted site from a denied key.
/// What: the `reason` token of a `SecretRefused`; any other refusal has none.
/// The key's name stays out of the line.
/// Test: `an_unlisted_site_at_the_read_is_refused_and_audited` in
/// `tests/parity_pages/headers.rs`.
pub(crate) fn refused(exc: &Refusal) -> Option<Json> {
    let reason = exc.details.iter().find(|(k, _)| k == "reason");
    reason
        .filter(|_| exc.code == "SecretRefused")
        .map(|(_, v)| v.clone())
}

#[cfg(test)]
#[path = "headers_op_tests.rs"]
mod tests;
