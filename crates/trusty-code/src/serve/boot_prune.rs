//! TEST-COMMIT STUB (#12518 S2b): the boot pass's durable lookup and prune,
//! moved out of `build_router_at` unchanged so the S2b tests can drive it.
//! The implementation commit replaces this body.

use std::collections::HashSet;
use std::sync::Arc;

use crate::binding::ProjectBinding;
use crate::session::durable::DurableStore;
use crate::session::registry::SessionRegistry;
use crate::workstreams::SharedWorkstreamStore;

/// Stub: today's synchronous boot logic (live set first, then the lookup,
/// then a prune against both). `linked` is unused.
pub(crate) async fn prune_after_boot(
    durable: Arc<DurableStore>,
    binding: ProjectBinding,
    sessions: Arc<SessionRegistry>,
    workstreams: SharedWorkstreamStore,
    _linked: HashSet<String>,
) {
    let live: HashSet<String> = sessions.list().into_iter().map(|s| s.id).collect();
    let durable_ids = durable.durable_session_ids(&binding).await.ok();
    let keep = crate::session::durable::boot_keep_set(&live, durable_ids);
    let _ = workstreams
        .lock()
        .await
        .reconcile_on_boot_keeping(keep.as_ref())
        .await;
}

#[cfg(test)]
#[path = "boot_prune_tests.rs"]
mod tests;
