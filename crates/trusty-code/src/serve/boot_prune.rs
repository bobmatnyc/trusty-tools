//! The boot pass's durable lookup and workstream prune, in the background
//! (#12518, S2b; option (b) on PR #12530).
//!
//! Why: the registry is empty at boot, so a workstream's linked session ids
//! are pruned unless trusty-memory says they are durable. Asking memory
//! before the server answers let a hung memory daemon hold every call for the
//! RPC timeout; the lookup now runs after the server is up.
//! What: `prune_after_boot` asks memory for the durable ids, then, under the
//! workstream store lock, drops only the ids the boot snapshot (`linked`)
//! held that are neither durable nor live in the registry at that moment.
//! A link added during the lookup is not in the snapshot and is never
//! dropped; a lookup that fails, including an oversize listing, prunes
//! nothing (fail closed).
//! Test: `tests::a_link_added_during_the_boot_lookup_is_not_pruned`,
//! `tests::the_boot_prune_prunes_nothing_when_memory_fails`,
//! `tests::an_oversize_boot_listing_prunes_nothing`.

use std::collections::HashSet;
use std::sync::Arc;

use crate::binding::ProjectBinding;
use crate::session::durable::{DurableStore, boot_keep_set};
use crate::session::registry::SessionRegistry;
use crate::workstreams::SharedWorkstreamStore;

/// Prune the boot snapshot's dangling session ids; returns how many links
/// were removed, or `None` when nothing could be decided.
pub(crate) async fn prune_after_boot(
    durable: Arc<DurableStore>,
    binding: ProjectBinding,
    sessions: Arc<SessionRegistry>,
    workstreams: SharedWorkstreamStore,
    linked: HashSet<String>,
) -> Option<usize> {
    let durable_ids = durable
        .durable_session_ids(&binding)
        .await
        .inspect_err(|e| {
            tracing::warn!(error = %e, "workstream boot: durable session ids unavailable; pruning nothing (#12518)")
        })
        .ok()?;
    let mut store = workstreams.lock().await;
    // #12518 (S2b): the live set is read after the lookup, under the store
    // lock, so a session minted while memory answered is kept.
    let live: HashSet<String> = sessions.list().into_iter().map(|s| s.id).collect();
    let keep = boot_keep_set(&live, Some(durable_ids))?;
    let drop: HashSet<String> = linked.into_iter().filter(|id| !keep.contains(id)).collect();
    if drop.is_empty() {
        return Some(0);
    }
    store
        .prune_session_ids(&drop)
        .await
        .inspect_err(|e| tracing::warn!(error = %e, "workstream boot: prune failed (#12518)"))
        .ok()
}

#[cfg(test)]
#[path = "boot_prune_tests.rs"]
mod tests;
