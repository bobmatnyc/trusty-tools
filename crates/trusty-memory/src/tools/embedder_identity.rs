//! `palace_reembed`'s embedder-identity block and its forced mode (#12271).
//!
//! Why: AC2 — a forced re-embed must replace every vector, not only the
//! missing ones, and write the stamp; the operator must see the palace's
//! identity status to know when to run it.
//! What: [`identity_json`] is the `embedder_identity` object every
//! `palace_reembed` reply carries; [`reembed_forced`] is `force: true`.
//! Test: `palace_reembed_force_reembeds_every_drawer` in `tools::embedder_identity_tests`.

use std::sync::Arc;

use anyhow::Result;
use serde_json::{Value, json};

use crate::engine::retrieval::{PalaceHandle, shared_embedder, shared_embedder_initialized};
use crate::engine::store::embedder_identity::{EmbedderIdentity, IdentityCheck};

/// The running embedder's identity, without forcing a cold init.
async fn active_identity() -> Option<EmbedderIdentity> {
    if !shared_embedder_initialized() {
        return None;
    }
    shared_embedder().await.ok().and_then(|e| e.identity())
}

/// The `embedder_identity` object: status against the running embedder, the
/// stored and active identities, the block, the rebuild, and the precision census.
pub(crate) async fn identity_json(handle: &PalaceHandle) -> Value {
    let active = active_identity().await;
    let check = IdentityCheck::compare(handle.vector_store.read_stamp(), active.clone());
    let reason = match &check {
        IdentityCheck::Unreadable(r) => Some(r.clone()),
        _ => None,
    };
    let census = handle.vector_store.precision_census();
    json!({
        "status": check.status(),
        "stored": check.stored(),
        "active": active,
        "reason": reason,
        "blocks_vectors": check.blocks_vectors(),
        "vector_recall_blocked": handle.vector_store.identity_blocked(),
        "rebuild_running": handle.identity_rebuild_running(),
        "precision": census.as_ref().ok().map(|c| json!({
            "counts": c.counts,
            "unrecorded": c.unrecorded,
            "mixed": c.is_mixed(),
        })),
        "precision_error": census.err().map(|e| format!("{e:#}")),
    })
}

/// `palace_reembed` with `force: true`: re-embed every drawer and stamp it.
///
/// What: a dry run reports the drawer count and identity block and embeds
/// nothing. Otherwise re-embeds every live drawer with the shared embedder in
/// one transaction (`PalaceHandle::rebuild_vectors`); an embed failure
/// returns `Err` with no vector replaced.
/// Test: `palace_reembed_force_reembeds_every_drawer`.
pub(crate) async fn reembed_forced(handle: &Arc<PalaceHandle>, dry_run: bool) -> Result<Value> {
    let drawer_count = handle.drawers.read().len();
    if dry_run {
        return Ok(json!({
            "palace": handle.id.as_str(),
            "force": true,
            "dry_run": true,
            "drawer_count": drawer_count,
            "embedder_identity": identity_json(handle).await,
        }));
    }
    let embedder = shared_embedder().await?;
    let report = handle.rebuild_vectors(embedder.as_ref()).await?;
    Ok(json!({
        "palace": handle.id.as_str(),
        "force": true,
        "dry_run": false,
        "drawer_count": drawer_count,
        "reembedded": report.reembedded,
        "rows": report.rows,
        "skipped_changed": report.skipped_changed,
        "stamp": report.stamp,
        "embedder_identity": identity_json(handle).await,
    }))
}
