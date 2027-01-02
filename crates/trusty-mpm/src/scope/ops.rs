//! The bodies of the `scope.*` socket methods, transport-free (#14699).
//!
//! Why: every branch must be provable fail-closed with a fake process table
//! and a fake session store, so the bodies take their world as a
//! [`ScopeEnv`] rather than reaching for the daemon.
//! What: [`binding_lookup`], [`grant_issue`], [`grant_revoke`],
//! [`grant_check`] and [`grant_list`]. A lookup or a check never errors on
//! a semantic miss: it answers `{bound: false}` / `{allowed: false}`. An
//! issue, revoke or list from a caller tm cannot place is a [`Refusal`].
//! A session is live only while its record is `Provisioning` or `Active`
//! and, for a check, its root process still holds its start time; a check
//! that finds the grantee ended drops its grants. Every issue, failed
//! issue and revoke is logged on the `scope_audit` target with issuer and
//! grantee.
//! Test: `scope::tests` (`ops_*`).

use std::future::Future;
use std::time::SystemTime;

use tracing::{info, warn};
use trusty_secrets::ancestry::ProcessTable;

use super::caller::{Peer, caller_binding};
use super::grant::{Refusal, Verb};
use super::registry::{IssueRequest, MAX_CHAIN, Root, ScopeRegistry, parse_session_id, require_pm};
use super::wire::{
    ChainEntry, CheckParams, CheckResult, GrantView, IssueParams, IssueResult, ListResult,
    LookupParams, LookupResult, RevokeParams, RevokeResult, rfc3339,
};
use crate::session_manager::ManagedSessionId;

/// The tracing target every scope audit line carries.
pub const AUDIT_TARGET: &str = "scope_audit";

/// Whether a session's record says it is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// `Provisioning` or `Active`.
    Live,
    /// Any other state, or no record: the session ended.
    Ended,
    /// The store could not be read; deny, but do not drop anything.
    Unknown,
}

/// What the scope bodies read: the registry, the process table, the clock
/// and the session store.
pub trait ScopeEnv: Send + Sync {
    /// tm's scope registry.
    fn registry(&self) -> &ScopeRegistry;
    /// The process table.
    fn table(&self) -> &dyn ProcessTable;
    /// Now.
    fn now(&self) -> SystemTime;
    /// Whether `session`'s record says it is running.
    fn liveness(&self, session: &ManagedSessionId) -> impl Future<Output = Liveness> + Send;
}

/// `scope.binding_lookup`: the first chain entry that is a live session root.
///
/// Why: the wire names each process by its start in Unix microseconds
/// (`ProcessTable::start_unix_micros`, the read trusty-memory sends), while
/// a binding holds the table's raw start: clock ticks since boot on Linux.
/// What: an entry counts only when this host's table reads the same
/// microsecond start for its pid; it is then matched by that pid's raw
/// start, read before and after the microsecond read, so a pid reused
/// between the reads never matches. The matched entry is echoed as sent.
/// Test: `ops_lookup_returns_the_registered_session_and_its_palace`,
/// `ops_lookup_binds_a_linux_tick_root_named_in_microseconds`,
/// `ops_lookup_of_a_pid_whose_start_cannot_be_read_is_unbound`,
/// `ops_lookup_with_a_start_time_mismatch_is_unbound`,
/// `ops_lookup_of_an_unregistered_chain_is_unbound`,
/// `ops_lookup_of_an_ended_session_is_unbound`.
pub async fn binding_lookup(env: &impl ScopeEnv, params: LookupParams) -> LookupResult {
    if params.chain.len() > MAX_CHAIN {
        return LookupResult::unbound();
    }
    // See #14699: one unit on both sides; never compare ticks with micros.
    let roots: Vec<(Root, ChainEntry)> = params
        .chain
        .iter()
        .filter_map(|e| wire_root(env.table(), e).map(|root| (root, *e)))
        .collect();
    let chain: Vec<Root> = roots.iter().map(|(root, _)| *root).collect();
    let Some(binding) = env.registry().match_chain(&chain) else {
        return LookupResult::unbound();
    };
    if live(env, &binding.session_id).await != Liveness::Live {
        return LookupResult::unbound();
    }
    let Some((_, entry)) = roots.iter().find(|(root, _)| *root == binding.root) else {
        return LookupResult::unbound();
    };
    LookupResult {
        bound: true,
        root_pid: Some(entry.pid),
        root_start_time_us: Some(entry.start_time_us),
        session_id: Some(binding.session_id.to_string()),
        session_kind: Some(binding.kind.as_str().to_owned()),
        palace_id: Some(binding.palace_id),
    }
}

/// The table's own [`Root`] for a wire entry, when the live process at that
/// pid started at the entry's microsecond time; `None` on any read failure.
///
/// Test: `ops_lookup_binds_a_linux_tick_root_named_in_microseconds`,
/// `ops_lookup_of_a_pid_whose_start_cannot_be_read_is_unbound`.
fn wire_root(table: &dyn ProcessTable, entry: &ChainEntry) -> Option<Root> {
    let start = table.start_time(entry.pid).ok()?;
    let micros = table.start_unix_micros(entry.pid).ok()?;
    let again = table.start_time(entry.pid).ok()?;
    (micros == entry.start_time_us && again == start).then_some(Root {
        pid: entry.pid,
        start,
    })
}

/// `scope.grant_issue`: a grant from the caller's own PM session.
///
/// # Errors
///
/// A [`Refusal`]; each one is audited.
///
/// Test: `ops_issue_from_a_pm_succeeds_and_checks`,
/// `ops_issue_from_a_non_pm_is_refused`, `ops_issue_without_a_peer_is_refused`,
/// `ops_worker_issue_revoke_and_list_are_refused_not_pm`,
/// `ops_pm_grants_a_worker_and_check_allows_exactly_that`,
/// `ops_issue_to_an_ended_grantee_is_refused`.
pub async fn grant_issue(
    env: &impl ScopeEnv,
    peer: &Peer,
    params: IssueParams,
) -> Result<IssueResult, Refusal> {
    let result = issue_inner(env, peer, &params).await;
    match &result {
        Ok((issuer, out)) => info!(
            target: AUDIT_TARGET,
            event = "grant_issued",
            issuer = %issuer,
            grantee = %params.grantee_session_id,
            palace = %params.target_palace_id,
            verbs = ?params.verbs,
            grant_id = %out.grant_id,
            expires_at = %out.expires_at,
            "scope grant issued"
        ),
        Err((issuer, refusal)) => warn!(
            target: AUDIT_TARGET,
            event = "grant_issue_refused",
            issuer = %issuer,
            peer = ?peer,
            grantee = %params.grantee_session_id,
            palace = %params.target_palace_id,
            reason = refusal.code(),
            "scope grant refused: {refusal}"
        ),
    }
    result.map(|(_, out)| out).map_err(|(_, refusal)| refusal)
}

/// The issue body; the issuer label rides along for the audit line.
async fn issue_inner(
    env: &impl ScopeEnv,
    peer: &Peer,
    params: &IssueParams,
) -> Result<(String, IssueResult), (String, Refusal)> {
    let issuer =
        caller_binding(env.registry(), env.table(), peer).map_err(|r| ("unbound".to_owned(), r))?;
    let label = issuer.session_id.to_string();
    let fail = |r: Refusal| (label.clone(), r);
    // #14699: a worker (any non-PM) is refused before the grantee is read,
    // so the refusal says nothing about other sessions.
    require_pm(&issuer).map_err(fail)?;
    if live(env, &issuer.session_id).await != Liveness::Live {
        return Err(fail(Refusal::CallerUnbound(
            "the caller's session is not running".to_owned(),
        )));
    }
    let grantee = parse_session_id(&params.grantee_session_id)
        .ok_or_else(|| fail(Refusal::GranteeNotBound))?;
    if env.registry().binding(&grantee).is_none() || live(env, &grantee).await != Liveness::Live {
        return Err(fail(Refusal::GranteeNotBound));
    }
    let req = IssueRequest {
        grantee: params.grantee_session_id.clone(),
        palace_id: params.target_palace_id.clone(),
        verbs: params.verbs.clone(),
        ttl_secs: params.ttl_secs,
    };
    let grant = env
        .registry()
        .issue(&issuer, &req, env.now())
        .map_err(fail)?;
    Ok((
        label,
        IssueResult {
            grant_id: grant.grant_id,
            expires_at: rfc3339(grant.expires_at),
        },
    ))
}

/// `scope.grant_revoke`: revoke a grant the caller's session issued.
///
/// # Errors
///
/// A [`Refusal`]: the caller cannot be placed, is not a PM session, or the
/// grant is not its own.
///
/// Test: `ops_revoke_by_the_issuer_ends_the_grant`,
/// `ops_revoke_by_another_session_is_grant_not_found`,
/// `ops_worker_issue_revoke_and_list_are_refused_not_pm`.
pub async fn grant_revoke(
    env: &impl ScopeEnv,
    peer: &Peer,
    params: RevokeParams,
) -> Result<RevokeResult, Refusal> {
    let caller = match caller_binding(env.registry(), env.table(), peer) {
        Ok(caller) => caller,
        Err(refusal) => {
            warn!(target: AUDIT_TARGET, event = "grant_revoke_refused", peer = ?peer,
                grant_id = %params.grant_id, reason = refusal.code(), "scope revoke refused: {refusal}");
            return Err(refusal);
        }
    };
    match env.registry().revoke(&caller, &params.grant_id, env.now()) {
        Ok(grant) => {
            info!(target: AUDIT_TARGET, event = "grant_revoked", issuer = %caller.session_id,
                grantee = %grant.grantee, palace = %grant.palace_id, grant_id = %grant.grant_id,
                "scope grant revoked");
            Ok(RevokeResult {
                revoked: true,
                grant_id: grant.grant_id,
            })
        }
        Err(refusal) => {
            warn!(target: AUDIT_TARGET, event = "grant_revoke_refused", issuer = %caller.session_id,
                grant_id = %params.grant_id, reason = refusal.code(), "scope revoke refused: {refusal}");
            Err(refusal)
        }
    }
}

/// `scope.grant_check`: whether a live grant lets `session_id` do `verb` in
/// `palace_id`.
///
/// What: denied for an unknown verb, a malformed id, no exact grant, an
/// expired or revoked grant, an unbound grantee, a grantee whose root process
/// no longer holds its start time, or one whose record is not running. The
/// last two drop the grantee's grants.
/// Test: `ops_check_is_true_only_for_the_exact_grant`,
/// `ops_check_after_the_grantee_stops_is_false`,
/// `ops_check_when_the_root_process_is_gone_is_false`,
/// `ops_check_with_an_unreadable_store_is_false`.
pub async fn grant_check(env: &impl ScopeEnv, params: CheckParams) -> CheckResult {
    let (Some(verb), Some(session)) = (
        Verb::parse(&params.verb),
        parse_session_id(&params.session_id),
    ) else {
        return CheckResult::denied();
    };
    let registry = env.registry();
    let Some(grant) = registry.check(&session, &params.palace_id, verb, env.now()) else {
        return CheckResult::denied();
    };
    let Some(binding) = registry.binding(&session) else {
        return CheckResult::denied();
    };
    let root_alive = env
        .table()
        .start_time(binding.root.pid)
        .is_ok_and(|start| start == binding.root.start);
    let liveness = if root_alive {
        live(env, &session).await
    } else {
        Liveness::Ended
    };
    match liveness {
        Liveness::Live => CheckResult {
            allowed: true,
            grant_id: Some(grant.grant_id),
        },
        Liveness::Ended => {
            session_ended(registry, &session);
            CheckResult::denied()
        }
        Liveness::Unknown => CheckResult::denied(),
    }
}

/// `scope.grant_list`: the caller's own live grants.
///
/// # Errors
///
/// A [`Refusal`] when the caller cannot be placed, or is not a PM session.
///
/// Test: `ops_list_shows_only_the_callers_grants`,
/// `ops_worker_issue_revoke_and_list_are_refused_not_pm`.
pub async fn grant_list(env: &impl ScopeEnv, peer: &Peer) -> Result<ListResult, Refusal> {
    let caller = caller_binding(env.registry(), env.table(), peer)?;
    // #14699: only a PM lists grants; a worker is refused, as for issue.
    if let Err(refusal) = require_pm(&caller) {
        warn!(target: AUDIT_TARGET, event = "grant_list_refused", caller = %caller.session_id,
            reason = refusal.code(), "scope list refused: {refusal}");
        return Err(refusal);
    }
    let grants = env
        .registry()
        .grants_by(&caller.session_id, env.now())
        .into_iter()
        .map(|g| GrantView {
            grant_id: g.grant_id,
            grantee_session_id: g.grantee.to_string(),
            target_palace_id: g.palace_id,
            verbs: g.verbs.names().into_iter().map(str::to_owned).collect(),
            issued_at: rfc3339(g.issued_at),
            expires_at: rfc3339(g.expires_at),
        })
        .collect();
    Ok(ListResult { grants })
}

/// Drop `session`'s grants because it ended, and audit each one.
///
/// Test: `ops_check_after_the_grantee_stops_is_false`.
pub fn session_ended(registry: &ScopeRegistry, session: &ManagedSessionId) {
    for grant in registry.drop_grants_of(session) {
        info!(target: AUDIT_TARGET, event = "grant_dropped", issuer = %grant.issuer,
            grantee = %grant.grantee, palace = %grant.palace_id, grant_id = %grant.grant_id,
            "scope grant dropped: the grantee session ended");
    }
}

/// `session`'s liveness, read once.
async fn live(env: &impl ScopeEnv, session: &ManagedSessionId) -> Liveness {
    env.liveness(session).await
}
