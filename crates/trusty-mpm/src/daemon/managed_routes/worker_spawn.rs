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
//! [`launch_adapter`] is the one adapter every daemon launch of a session
//! uses (spawn, resume, auto-relaunch, the FRONT-gate answer, launch on
//! main), so a worker's launch carries the worker sandbox (#14843). Only
//! the Claude Code runtime carries that sandbox, so a worker spawn on
//! another runtime is refused before any side effect ([`worker_runtime`]).
//! Test: `a_spawn_with_an_unknown_kind_is_refused_and_starts_nothing`,
//! `a_worker_reservation_makes_the_binding_a_worker`,
//! `a_worker_on_another_runtime_is_refused_and_starts_nothing_14843`.

use std::sync::Arc;

use tracing::warn;

use super::lifecycle::{SpawnParams, spawn_managed};
use crate::daemon::state::DaemonState;
use crate::runtime::{RuntimeAdapter, RuntimeKind};
use crate::scope::SpawnKind;
use crate::session_manager::{ManagedSessionId, ManagedTmuxDriver, SessionManager, SessionRecord};

/// The runtime adapter for a daemon launch of `record` (#14843).
///
/// Why: whether a session is a worker lives only in tm's scope registry;
/// the record is agent-writable and does not say.
/// What: [`crate::runtime::build_launch_adapter`] with
/// [`crate::scope::ScopeRegistry::is_worker`] for `record`'s id.
/// Test: `a_worker_stays_a_worker_after_its_reservation_is_taken_14843`,
/// `a_worker_launch_gets_the_narrow_policy_14843`.
pub(super) async fn launch_adapter(
    mgr: &SessionManager,
    record: &SessionRecord,
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    framework_root: &std::path::Path,
) -> Box<dyn RuntimeAdapter> {
    let worker = mgr.scope().is_worker(&record.id); // See #14843
    if worker {
        let gap = crate::core::worker_sandbox::sandbox_backend_gap();
        note_sandbox_enforcement(mgr, &record.id, gap).await;
    }
    crate::runtime::build_launch_adapter(record, tmux, framework_root, worker).await
}

/// Logs and records on the session that a worker launch's sandbox is not
/// enforcing (`gap` is why), or clears the note when `gap` is `None`
/// (#14843).
///
/// Why: the worker sandbox fails permissive; the owner rule is a named
/// report of what tm can see; Claude Code's runtime start is not visible
/// to tm. `tm session ls` shows the record's note.
/// What: a `warn!` line naming the session, then
/// [`SessionManager::set_sandbox_not_enforcing`]; a store error is logged,
/// never a launch refusal.
/// Test: `a_worker_launch_with_no_sandbox_backend_is_reported_14843`.
pub(super) async fn note_sandbox_enforcement(
    mgr: &SessionManager,
    id: &ManagedSessionId,
    gap: Option<String>,
) {
    if let Some(why) = &gap {
        warn!(%id, "#14843: sandbox not enforcing for worker session: {why}");
    }
    if let Err(e) = mgr.set_sandbox_not_enforcing(id, gap).await {
        warn!(%id, "#14843: the sandbox note was not stored: {e}");
    }
}

/// Refuses a worker spawn whose `runtime` selector is not Claude Code
/// (#14843 fix b).
///
/// Why: the worker's store deny is a Claude Code sandbox setting; a `tcode`
/// or `tcode-micro` worker would run with no deny at all.
/// What: no selector is the default runtime, Claude Code; an unknown one is
/// left to [`spawn_managed`], which refuses it with its own message.
/// Test: `a_worker_on_another_runtime_is_refused_and_starts_nothing_14843`.
fn worker_runtime(runtime: Option<&str>) -> Result<(), String> {
    let kind = match runtime.map(str::parse::<RuntimeKind>) {
        None => RuntimeKind::default(),
        Some(Ok(kind)) => kind,
        Some(Err(_)) => return Ok(()),
    };
    if kind == RuntimeKind::ClaudeCode {
        return Ok(());
    }
    Err(format!(
        "a worker session runs only on the claude-code runtime, which carries \
         the worker sandbox; `{}` has none, so no worker session was started \
         (#14843)",
        kind.as_str()
    ))
}

/// [`spawn_managed`] for a session of the spawn kind `kind` names; see the
/// module doc.
///
/// # Errors
///
/// An unknown `kind` (`unknown session kind ...`), a worker on a runtime
/// other than Claude Code, a worker reservation the registry refused, a spawn that reconnected to an existing session, or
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
    worker_runtime(params.runtime.as_deref())?; // See #14843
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
