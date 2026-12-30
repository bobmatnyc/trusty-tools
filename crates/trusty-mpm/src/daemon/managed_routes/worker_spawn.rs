//! Spawn a managed session as a `pm` (the default) or a `worker` (#14699).
//!
//! Why: a worker session may hold memory-scope grants but never issue them.
//! Its kind must be fixed by tm, in memory, at spawn: the spawn request is
//! the one input, and nothing the session's own processes write later is
//! read. Every spawn surface that offers the option (the HTTP and socket
//! spawn route, the MCP `session_new` tool) comes through here.
//! What: [`spawn_managed_with_kind`] parses the optional `session_kind`
//! option ([`SpawnKind::from_option`]); an unknown value is an `Err` before
//! any side effect. `pm` (or no option) is exactly [`spawn_managed`]. A
//! `worker` spawn reserves the kind for its fresh session id in the scope
//! registry, forces a new session (a reconnect would hand back an existing
//! PM session), runs [`spawn_managed`], then drops any reservation the
//! spawn did not consume. The session's scope registration consumes it
//! (`SessionManager::scope_register_spawned_with`).
//! Test: `a_spawn_with_an_unknown_kind_is_refused_and_starts_nothing`,
//! `a_worker_reservation_makes_the_binding_a_worker`.

use std::sync::Arc;

use tracing::warn;

use super::lifecycle::{SpawnParams, spawn_managed};
use crate::daemon::state::DaemonState;
use crate::scope::SpawnKind;
use crate::session_manager::{ManagedSessionId, SessionRecord};

/// [`spawn_managed`] for a session of the spawn kind `kind` names; see the
/// module doc.
///
/// # Errors
///
/// An unknown `kind` (`unknown session kind ...`), a worker reservation the
/// registry refused, a spawn that reconnected to an existing session, or
/// any [`spawn_managed`] error.
pub async fn spawn_managed_with_kind(
    state: &Arc<DaemonState>,
    session_id: ManagedSessionId,
    mut params: SpawnParams,
    kind: Option<&str>,
) -> Result<SessionRecord, String> {
    let kind = SpawnKind::from_option(kind).map_err(|e| e.to_string())?;
    if kind == SpawnKind::Pm {
        return spawn_managed(state, session_id, params).await;
    }
    let mgr = state.session_manager().await;
    if !mgr.scope().reserve_worker(session_id) {
        return Err("tm's scope state is unavailable; no worker session was started".to_owned());
    }
    // A worker is always a fresh session: the in-project reconnect (#1707)
    // would return an existing session, whose kind is not this spawn's.
    params.force_new = true;
    let spawned = spawn_managed(state, session_id, params).await;
    // A spawn that failed before its scope registration leaves the
    // reservation behind; drop it. A registered spawn already consumed it.
    let _ = mgr.scope().take_worker_reservation(&session_id);
    let record = spawned?;
    if record.id != session_id {
        return Err(format!(
            "the spawn returned existing session {}; no worker session was started",
            record.id
        ));
    }
    if mgr.scope().binding(&record.id).is_none() {
        warn!(id = %record.id, "worker session left unbound for memory scope (#14699)");
    }
    Ok(record)
}
