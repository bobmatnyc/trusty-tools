//! Register a spawned session's root and palace with `crate::scope` (#14699).
//!
//! Why: the palace must be resolved once, at spawn, before the agent runs and
//! can edit the pin file or the git remote; afterwards it never changes. The
//! root is the pane process: every process of the session descends from it.
//! What: [`SessionManager::scope_register_spawned`] reads the new pane's pid
//! through the server that made it, that pid's start time, and the palace
//! from the session's cwd and `repo_url` (the resolver the spawn's own
//! `TRUSTY_MEMORY_PALACE` export uses), then registers the binding. The kind
//! is `worker` when the spawn reserved it ([`ScopeRegistry::reserve_worker`]),
//! else the record's kind and runtime. A miss at any step leaves the session
//! unbound, logged. A resume moves the root
//! only ([`SessionManager::scope_rebind_resumed`]); a session with no binding
//! stays unbound, because re-resolving would read the tree the agent wrote.
//! A stop drops the session's grants ([`SessionManager::scope_session_stopped`]).
//! Test: `scope::tests` (`spawn_*`, `resume_*`, `stop_*`).

use std::path::Path;
use std::sync::Arc;

use tracing::{info, warn};
use trusty_secrets::ancestry::{OsProcessTable, ProcessTable};

use super::manager::{ManagedTmuxDriver, SessionManager};
use super::record::{ManagedSessionId, SessionRecord};
use crate::scope::{Binding, Root, ScopeRegistry, ScopeSessionKind};

/// Resolves a session's palace from its directory and clone URL.
pub(crate) type PalaceResolver<'a> = &'a dyn Fn(&Path, Option<&str>) -> Option<String>;

impl SessionManager {
    /// This daemon's scope registry.
    pub fn scope(&self) -> &Arc<ScopeRegistry> {
        &self.scope
    }

    /// Register `record`'s root and palace; see the module doc.
    pub(crate) fn scope_register_spawned(
        &self,
        host: &dyn ManagedTmuxDriver,
        record: &SessionRecord,
    ) {
        let resolve: PalaceResolver<'_> = &crate::core::session_launch::resolve_palace_slug;
        if let Err(why) = self.scope_register_spawned_with(host, record, &OsProcessTable, resolve) {
            warn!(id = %record.id, "session left unbound for memory scope (#14699): {why}");
        }
    }

    /// [`Self::scope_register_spawned`] over an explicit process table and
    /// palace resolver; the registered binding, or why there is none.
    ///
    /// Test: `spawn_registers_the_pane_root_and_the_spawn_time_palace`,
    /// `spawn_without_a_readable_pane_pid_leaves_the_session_unbound`,
    /// `a_worker_reservation_makes_the_binding_a_worker`,
    /// `a_spawn_without_a_reservation_is_still_a_pm`.
    pub(crate) fn scope_register_spawned_with(
        &self,
        host: &dyn ManagedTmuxDriver,
        record: &SessionRecord,
        table: &dyn ProcessTable,
        resolve: PalaceResolver<'_>,
    ) -> Result<Binding, String> {
        // #14699: consumed first, so a failed registration leaves none behind.
        let worker = self.scope.take_worker_reservation(&record.id);
        let root = pane_root(host, record, table)?;
        let palace_id = resolve(&record.cwd, record.repo_url.as_deref())
            .ok_or_else(|| format!("no palace resolves for {}", record.cwd.display()))?;
        let binding = Binding {
            session_id: record.id,
            kind: if worker {
                ScopeSessionKind::Worker
            } else {
                ScopeSessionKind::of(record.kind, record.runtime)
            },
            palace_id,
            root,
        };
        self.scope
            .register(binding.clone())
            .map_err(|refusal| format!("registration refused: {refusal:?}"))?;
        info!(
            target: crate::scope::ops::AUDIT_TARGET,
            event = "session_bound",
            id = %record.id,
            root_pid = binding.root.pid,
            kind = binding.kind.as_str(),
            palace = %binding.palace_id,
            "session bound for memory scope"
        );
        Ok(binding)
    }

    /// Move `record`'s root to its new pane after a resume, keeping the palace.
    pub(crate) fn scope_rebind_resumed(
        &self,
        host: &dyn ManagedTmuxDriver,
        record: &SessionRecord,
    ) {
        if let Err(why) = self.scope_rebind_resumed_with(host, record, &OsProcessTable) {
            warn!(id = %record.id, "resumed session left unbound for memory scope (#14699): {why}");
        }
    }

    /// [`Self::scope_rebind_resumed`] over an explicit process table.
    ///
    /// Test: `resume_moves_the_root_and_keeps_the_spawn_palace`,
    /// `resume_of_a_session_never_bound_stays_unbound`.
    pub(crate) fn scope_rebind_resumed_with(
        &self,
        host: &dyn ManagedTmuxDriver,
        record: &SessionRecord,
        table: &dyn ProcessTable,
    ) -> Result<(), String> {
        let root = pane_root(host, record, table)?;
        if self.scope.rebind_root(&record.id, root) {
            Ok(())
        } else {
            Err("no spawn-time binding to move (a daemon restart forgets them)".to_owned())
        }
    }

    /// Drop the grants held by session `id`, which stopped.
    ///
    /// Test: `stop_drops_the_stopped_sessions_grants`.
    pub(crate) fn scope_session_stopped(&self, id: &ManagedSessionId) {
        crate::scope::ops::session_ended(&self.scope, id);
    }
}

/// The root of `record`'s pane: its pid, read on `host`, and its start time.
fn pane_root(
    host: &dyn ManagedTmuxDriver,
    record: &SessionRecord,
    table: &dyn ProcessTable,
) -> Result<Root, String> {
    let pane = record
        .pane_id
        .as_deref()
        .ok_or("the record has no pane id")?;
    let pid = host
        .pane_pid(pane)
        .ok_or_else(|| format!("pane {pane}'s pid could not be read"))?;
    let start = table
        .start_time(pid)
        .map_err(|e| format!("pane process {pid}: {e}"))?;
    Ok(Root { pid, start })
}

#[cfg(test)]
#[path = "scope_bind_tests.rs"]
mod tests;
