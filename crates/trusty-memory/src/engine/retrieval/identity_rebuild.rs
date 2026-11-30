//! Embedder-identity check and the full rebuild it schedules (#12271).
//!
//! Why: a palace's vectors may come from another embedder than the running
//! one. Owner ruling Dbj keeps trusty-search's rule: a model or dimension
//! mismatch blocks vector recall and rebuilds; a precision-only mismatch
//! warns; a missing or unreadable stamp never blocks.
//! What: [`PalaceHandle::ensure_embedder_identity`] runs the check once per
//! handle (at open when the shared embedder is ready, else at the first recall
//! or write) and, on a block, starts a background rebuild; while the block
//! stays, each later call retries a failed rebuild once its backoff passes.
//! [`RebuildCtx::run`] is that rebuild and the forced `palace_reembed`: it
//! embeds every live drawer first, then replaces all vectors and writes the
//! stamp in one transaction, so a failure leaves the block and the old vectors.
//! At most [`MAX_CONCURRENT_REBUILDS`] run at once in a process.
//! Test: `engine::retrieval::identity_rebuild_tests`.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use parking_lot::RwLock;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::embed_store::embed_chunks_within;
use super::embedder::{SHARED_EMBEDDER, shared_embedder};
use super::handle::PalaceHandle;
use crate::engine::embed::Embedder;
use crate::engine::palace::{Drawer, PalaceId};
use crate::engine::store::concurrent_open::OpenIntent;
use crate::engine::store::embedder_identity::{EmbedderIdentity, IdentityCheck};
use crate::engine::store::vector::UsearchStore;
use crate::engine::timeouts;

/// Rebuilds that may run at once in one process (#12271 design default 4).
pub(crate) const MAX_CONCURRENT_REBUILDS: usize = 1;

/// The permits behind [`MAX_CONCURRENT_REBUILDS`].
static REBUILD_PERMITS: Semaphore = Semaphore::const_new(MAX_CONCURRENT_REBUILDS);

/// What a completed rebuild wrote.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
pub(crate) struct RebuildReport {
    /// Drawers whose vectors were replaced.
    pub(crate) reembedded: usize,
    /// Vector rows written.
    pub(crate) rows: usize,
    /// Drawers edited or forgotten during the embed; left to the write path.
    pub(crate) skipped_changed: usize,
    /// The stamp written; `None` when the embedder exposes no identity.
    pub(crate) stamp: Option<EmbedderIdentity>,
}

/// The slice of a palace handle a rebuild needs, owned so it can outlive `&self`.
#[derive(Clone)]
pub(crate) struct RebuildCtx {
    palace_id: PalaceId,
    vector_store: Arc<UsearchStore>,
    drawers: Arc<RwLock<Vec<Drawer>>>,
    write_mutex: Arc<tokio::sync::Mutex<()>>,
}

impl RebuildCtx {
    /// Re-embed every live drawer with `embedder` and replace all vectors.
    ///
    /// Why: the identity rebuild and the forced re-embed must both fail closed.
    /// What: waits for a rebuild permit (bounded by
    /// `TRUSTY_WRITE_LOCK_TIMEOUT_SECS`); embeds every live drawer with no lock
    /// held, and returns `Err` on the first failure with nothing written. Then,
    /// under `write_mutex` (bounded by `TRUSTY_WRITE_LOCK_TIMEOUT_SECS`), drops
    /// drawers edited or forgotten meanwhile and calls
    /// `UsearchStore::replace_all_vectors`, which writes the rows and the stamp
    /// in one transaction and clears the block on commit.
    /// Test: `a_same_dimension_model_change_blocks_then_rebuilds`,
    /// `a_failed_rebuild_keeps_the_block_and_the_old_vectors`,
    /// `forced_reembed_replaces_vectors_that_were_not_missing`,
    /// `a_rebuild_behind_a_parked_insert_gate_fails_within_the_budget`.
    pub(crate) async fn run(&self, embedder: &dyn Embedder) -> Result<RebuildReport> {
        // #12271: bounded, so a stuck rebuild elsewhere costs an error here.
        let slot_wait = timeouts::write_lock_timeout();
        let _permit = tokio::time::timeout(slot_wait, REBUILD_PERMITS.acquire())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "no rebuild slot within {slot_wait:?}: another palace's rebuild runs; \
                     no vector was replaced"
                )
            })?
            .context("rebuild semaphore closed")?;
        if self.vector_store.is_read_only() {
            anyhow::bail!(
                "palace '{}' is read-only: re-embed it through the daemon",
                self.palace_id
            );
        }
        let stamp = embedder.identity();
        let snapshot: Vec<(Uuid, String)> = self
            .drawers
            .read()
            .iter()
            .map(|d| (d.id, d.content().to_string()))
            .collect();
        let mut embedded = Vec::with_capacity(snapshot.len());
        for (id, content) in snapshot {
            let vectors = embed_chunks_within(embedder, &content, timeouts::embed_batch_timeout())
                .await
                .with_context(|| format!("re-embed drawer {id}; no vector was replaced"))?;
            embedded.push((id, content, vectors));
        }
        let wait = timeouts::write_lock_timeout();
        let _guard = tokio::time::timeout(wait, self.write_mutex.lock())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "palace '{}' write lock not acquired within {wait:?}; no vector was replaced",
                    self.palace_id
                )
            })?;
        let (live, groups, skipped_changed) = {
            let drawers = self.drawers.read();
            let live: HashSet<String> = drawers.iter().map(|d| d.id.to_string()).collect();
            let mut groups = Vec::with_capacity(embedded.len());
            let mut skipped = 0;
            for (id, content, vectors) in embedded {
                let current = drawers.iter().find(|d| d.id == id);
                if current.is_some_and(|d| d.content() == content) {
                    groups.push((id.to_string(), vectors));
                } else {
                    skipped += 1;
                }
            }
            (live, groups, skipped)
        };
        let reembedded = groups.len();
        let rows = self
            .vector_store
            .replace_all_vectors(groups, live, stamp.clone())
            .await
            .with_context(|| format!("replace the vectors of palace '{}'", self.palace_id))?;
        Ok(RebuildReport {
            reembedded,
            rows,
            skipped_changed,
            stamp,
        })
    }
}

impl PalaceHandle {
    /// The owned slice of this handle a rebuild needs.
    pub(crate) fn rebuild_ctx(&self) -> RebuildCtx {
        RebuildCtx {
            palace_id: self.id.clone(),
            vector_store: self.vector_store.clone(),
            drawers: self.drawers.clone(),
            write_mutex: self.write_mutex.clone(),
        }
    }

    /// Re-embed every drawer with `embedder` now and stamp it (forced re-embed).
    #[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
    /// Test: `forced_reembed_replaces_vectors_that_were_not_missing`.
    pub(crate) async fn rebuild_vectors(&self, embedder: &dyn Embedder) -> Result<RebuildReport> {
        self.rebuild_ctx().run(embedder).await
    }

    /// Compare this palace's stamp with `active`, log mixed precision, and
    /// start a background rebuild when vector recall is blocked.
    ///
    /// Why: the check runs whenever the active identity becomes known; it is
    /// the one place a block is decided and a rebuild scheduled.
    /// What: records the outcome on the store's gate (see
    /// `UsearchStore::check_identity`), warns when live rows carry more than
    /// one precision, and when blocked on a writable palace claims the gate's
    /// rebuild slot and spawns [`RebuildCtx::run`] with the shared embedder.
    /// Returns the outcome and whether a rebuild was spawned.
    /// Test: `a_same_dimension_model_change_blocks_then_rebuilds`,
    /// `mixed_precision_is_reported`.
    pub(crate) fn check_embedder_identity(
        &self,
        active: Option<EmbedderIdentity>,
    ) -> (IdentityCheck, bool) {
        let palace = self.id.as_str();
        let check = self.vector_store.check_identity(palace, active.clone());
        match self.vector_store.precision_census() {
            Ok(census) if census.is_mixed() => tracing::warn!(
                palace,
                "#12271: palace '{palace}' holds vectors of mixed precision ({}); \
                 `palace_reembed` with force=true re-embeds them all",
                census.summary()
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!(palace, "#12271: precision census failed: {e:#}"),
        }
        let spawned = check.blocks_vectors() && self.spawn_identity_rebuild(active);
        (check, spawned)
    }

    /// Run [`Self::check_embedder_identity`] once per handle, with `embedder`,
    /// and retry a failed rebuild while the palace stays blocked.
    ///
    /// What: recall and the write path call it before their vector work, so a
    /// palace opened before the embedder was ready is checked on its first
    /// use. After the first check, a blocked palace asks for a rebuild against
    /// the checked identity; the gate's rebuild slot refuses while one runs or
    /// within the backoff after a failure, so this costs one lock per call.
    /// Test: `the_first_recall_checks_a_palace_opened_before_the_embedder`,
    /// `a_recall_after_the_backoff_retries_a_failed_rebuild`.
    pub(crate) fn ensure_embedder_identity(&self, embedder: &dyn Embedder) {
        let gate = self.vector_store.identity_gate();
        if !gate.is_checked() {
            let _ = self.check_embedder_identity(embedder.identity());
        } else if gate.is_blocked() {
            // #12271: without this a failed rebuild left recall off until restart.
            let _ = self.spawn_identity_rebuild(gate.active_identity());
        }
    }

    /// Spawn a background rebuild for a blocked palace; `false` when none started.
    ///
    /// What: nothing on a read-only palace, outside a tokio runtime, while one
    /// runs, or within the retry wait after a failure. The task re-embeds with
    /// the shared embedder only when its identity is still `active`. On error
    /// the block stays and the gate starts its retry wait.
    fn spawn_identity_rebuild(&self, active: Option<EmbedderIdentity>) -> bool {
        let gate = self.vector_store.identity_gate();
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        if self.is_read_only() || !gate.try_claim_rebuild() {
            return false;
        }
        let ctx = self.rebuild_ctx();
        rt.spawn(async move {
            let outcome = match rebuild_embedder(&ctx.palace_id).await {
                Ok(e) if e.identity() == active => ctx.run(e.as_ref()).await,
                Ok(_) => Err(anyhow::anyhow!(
                    "the shared embedder is not the checked one"
                )),
                Err(e) => Err(anyhow::Error::new(e)),
            };
            let palace = ctx.palace_id.as_str();
            match &outcome {
                Ok(r) => tracing::warn!(
                    palace,
                    reembedded = r.reembedded,
                    "#12271: embedder-identity rebuild complete; vector recall restored"
                ),
                Err(e) => tracing::error!(
                    palace,
                    "#12271: embedder-identity rebuild failed; vector recall stays off \
                     and the old vectors are unchanged: {e:#}"
                ),
            }
            ctx.vector_store
                .identity_gate()
                .finish_rebuild(outcome.is_ok());
        });
        true
    }

    /// Whether a background identity rebuild runs now.
    #[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
    pub(crate) fn identity_rebuild_running(&self) -> bool {
        self.vector_store.identity_gate().rebuild_running()
    }
}

/// The embedder a background rebuild re-embeds with: the shared one, or in a
/// test the one [`set_rebuild_embedder_for_test`] set for the palace.
async fn rebuild_embedder(
    palace: &PalaceId,
) -> std::result::Result<Arc<dyn Embedder + Send + Sync>, crate::engine::EngineError> {
    #[cfg(test)]
    if let Some(e) = test_embedder(palace) {
        return Ok(e);
    }
    let _ = palace;
    shared_embedder().await
}

/// Test-only: embedders that background rebuilds use, by palace id.
#[cfg(test)]
type TestEmbedders = Vec<(String, Arc<dyn Embedder + Send + Sync>)>;

#[cfg(test)]
static REBUILD_EMBEDDERS: std::sync::Mutex<TestEmbedders> = std::sync::Mutex::new(Vec::new());

/// Test seam: background rebuilds of `palace` use `embedder`, not the
/// process-wide shared one, which the first seeding test fixes for the run.
#[cfg(test)]
pub(crate) fn set_rebuild_embedder_for_test(
    palace: &PalaceId,
    embedder: Arc<dyn Embedder + Send + Sync>,
) {
    REBUILD_EMBEDDERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((palace.as_str().to_string(), embedder));
}

#[cfg(test)]
fn test_embedder(palace: &PalaceId) -> Option<Arc<dyn Embedder + Send + Sync>> {
    REBUILD_EMBEDDERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .rev()
        .find(|(p, _)| p == palace.as_str())
        .map(|(_, e)| e.clone())
}

/// Check a freshly opened palace when the shared embedder is already ready.
///
/// What: an observer copy is never checked; otherwise runs
/// [`PalaceHandle::ensure_embedder_identity`] with the initialised shared
/// embedder, and leaves the check to the first use when it is not ready.
/// Test: `the_first_recall_checks_a_palace_opened_before_the_embedder`.
pub(super) fn after_open(handle: Arc<PalaceHandle>, intent: OpenIntent) -> Arc<PalaceHandle> {
    if intent != OpenIntent::Observer
        && let Some(embedder) = SHARED_EMBEDDER.get()
    {
        handle.ensure_embedder_identity(embedder.as_ref());
    }
    handle
}
