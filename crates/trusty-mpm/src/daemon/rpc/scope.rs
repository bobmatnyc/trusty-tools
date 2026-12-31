//! The `scope.*` methods on the daemon socket (#14699).
//!
//! Why: the memory daemon asks the tm daemon, never a file, which session a
//! process belongs to and whether a grant allows an access; a PM session
//! issues grants here. The methods are socket-only: HTTP carries no kernel
//! peer, so it could never place an issuer.
//! What: [`register`] mounts [`METHODS`]. Each handler reads the kernel peer
//! of its own dispatch (never a param), then runs its [`crate::scope::ops`]
//! body over [`DaemonScopeEnv`]: the session manager's registry and store,
//! the OS process table and the wall clock. A refusal is a JSON-RPC error
//! whose `code` is `-32003` (forbidden: the caller cannot be placed or is
//! not a PM), `-32004` (`grant_not_found`), `-32602` (invalid request
//! content) or `-32002` (`scope_unavailable`), and whose `data` is
//! `{"error": <code>}` ([`to_rpc`]). A lookup or check never errors on a
//! miss; it answers `{bound: false}` / `{allowed: false}`.
//! Test: `scope_tests.rs`.

use std::sync::Arc;
use std::time::SystemTime;

use trusty_common::uds::server::{CODE_INVALID_PARAMS, RpcError, RpcRouter, request_peer};
use trusty_secrets::ancestry::{OsProcessTable, ProcessTable};

use crate::daemon::error::{CODE_FORBIDDEN, CODE_NOT_FOUND, CODE_UNAVAILABLE};
use crate::daemon::state::DaemonState;
use crate::scope::caller::Peer;
use crate::scope::ops::{self, Liveness, ScopeEnv};
use crate::scope::wire::{
    CheckParams, CheckResult, IssueParams, IssueResult, ListParams, ListResult, LookupParams,
    LookupResult, METHOD_BINDING_LOOKUP, METHOD_GRANT_CHECK, METHOD_GRANT_ISSUE, METHOD_GRANT_LIST,
    METHOD_GRANT_REVOKE, RevokeParams, RevokeResult,
};
use crate::scope::{Refusal, ScopeRegistry};
use crate::session_manager::{ManagedError, ManagedSessionId, ManagedSessionState, SessionManager};

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;

/// Every method this module registers.
pub const METHODS: &[&str] = &[
    METHOD_BINDING_LOOKUP,
    METHOD_GRANT_ISSUE,
    METHOD_GRANT_REVOKE,
    METHOD_GRANT_CHECK,
    METHOD_GRANT_LIST,
];

/// The JSON-RPC error for `refusal`; see the module doc for the codes.
///
/// Test: `every_refusal_maps_to_a_code_and_names_itself_in_data`.
pub fn to_rpc(refusal: &Refusal) -> RpcError {
    let code = match refusal {
        r if r.is_authority() => CODE_FORBIDDEN,
        Refusal::GrantNotFound => CODE_NOT_FOUND,
        Refusal::Unavailable => CODE_UNAVAILABLE,
        _ => CODE_INVALID_PARAMS,
    };
    RpcError::new(code, refusal.to_string())
        .with_data(serde_json::json!({ "error": refusal.code() }))
}

/// The daemon's [`ScopeEnv`].
pub struct DaemonScopeEnv {
    manager: Arc<SessionManager>,
    table: OsProcessTable,
}

impl DaemonScopeEnv {
    /// The env over `manager`'s registry and store.
    pub fn new(manager: Arc<SessionManager>) -> Self {
        Self {
            manager,
            table: OsProcessTable,
        }
    }
}

impl ScopeEnv for DaemonScopeEnv {
    fn registry(&self) -> &ScopeRegistry {
        self.manager.scope()
    }

    fn table(&self) -> &dyn ProcessTable {
        &self.table
    }

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    async fn liveness(&self, session: &ManagedSessionId) -> Liveness {
        record_liveness(self.manager.get(session).await)
    }
}

/// The [`Liveness`] a store read implies: running states are live, any other
/// state or a missing record ended, any other error unknown.
///
/// Test: `record_liveness_maps_every_state`.
pub fn record_liveness(
    read: Result<crate::session_manager::SessionRecord, ManagedError>,
) -> Liveness {
    match read {
        Ok(record) => match record.state {
            ManagedSessionState::Provisioning | ManagedSessionState::Active => Liveness::Live,
            _ => Liveness::Ended,
        },
        Err(ManagedError::SessionNotFound(_)) => Liveness::Ended,
        Err(_) => Liveness::Unknown,
    }
}

/// Mount [`METHODS`] on `router`.
///
/// Test: `the_scope_methods_are_served_on_the_socket_router`.
pub fn register(router: RpcRouter, state: &Arc<DaemonState>) -> RpcRouter {
    let s = Arc::clone(state);
    let router =
        router.typed::<LookupParams, LookupResult, _, _>(METHOD_BINDING_LOOKUP, move |p| {
            let state = Arc::clone(&s);
            async move { Ok(ops::binding_lookup(&env(&state).await, p).await) }
        });
    let s = Arc::clone(state);
    let router = router.typed::<IssueParams, IssueResult, _, _>(METHOD_GRANT_ISSUE, move |p| {
        let state = Arc::clone(&s);
        async move {
            // #14699: the kernel's peer for this dispatch, never a param.
            let peer = Peer::from_socket(request_peer());
            let env = env(&state).await;
            ops::grant_issue(&env, &peer, p)
                .await
                .map_err(|r| to_rpc(&r))
        }
    });
    let s = Arc::clone(state);
    let router = router.typed::<RevokeParams, RevokeResult, _, _>(METHOD_GRANT_REVOKE, move |p| {
        let state = Arc::clone(&s);
        async move {
            let peer = Peer::from_socket(request_peer());
            let env = env(&state).await;
            ops::grant_revoke(&env, &peer, p)
                .await
                .map_err(|r| to_rpc(&r))
        }
    });
    let s = Arc::clone(state);
    let router = router.typed::<CheckParams, CheckResult, _, _>(METHOD_GRANT_CHECK, move |p| {
        let state = Arc::clone(&s);
        async move { Ok(ops::grant_check(&env(&state).await, p).await) }
    });
    let s = Arc::clone(state);
    router.typed::<ListParams, ListResult, _, _>(METHOD_GRANT_LIST, move |_p| {
        let state = Arc::clone(&s);
        async move {
            let peer = Peer::from_socket(request_peer());
            let env = env(&state).await;
            ops::grant_list(&env, &peer).await.map_err(|r| to_rpc(&r))
        }
    })
}

/// The env over the daemon's session manager.
async fn env(state: &Arc<DaemonState>) -> DaemonScopeEnv {
    DaemonScopeEnv::new(state.session_manager().await)
}
