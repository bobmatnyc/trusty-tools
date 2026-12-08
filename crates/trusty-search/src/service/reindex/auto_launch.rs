//! The forced reindex an automatic embedder rebuild runs (#10664, ruling D3b).
//!
//! Why: the rebuild must use the existing force-reindex path into staging,
//! under the one-reindex claim and the background semaphore, so it adds no
//! parallelism and never pre-empts a user or hook reindex.
//! What: [`run_force_rebuild`] claims the index (origin `auto-rebuild`),
//! registers a progress entry when given the daemon's map, runs
//! `runner::run_reindex` with `force = true` at background priority, and
//! answers the terminal status once the run has finished.
//! Test: `a_mismatch_on_load_queues_a_rebuild_that_restores_the_vector_lane`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use dashmap::DashMap;

use super::claim::ReindexClaimError;
use super::progress::{ReindexProgress, ReindexStatus};
use super::semaphore::BACKGROUND_QUEUE_DEPTH;
use crate::core::registry::{IndexHandle, IndexId};

/// What one launch of the forced rebuild came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// The run reached this terminal status.
    Finished(ReindexStatus),
    /// Another reindex holds the index; nothing ran and no attempt is spent.
    Busy,
    /// The run was refused or its task died; the string says why.
    Refused(String),
}

/// The daemon maps a rebuild registers with, so status and SSE follow it.
#[derive(Default)]
pub struct LaunchMaps {
    pub progress: Option<Arc<DashMap<IndexId, Arc<ReindexProgress>>>>,
    pub aborted: Option<Arc<DashMap<IndexId, Instant>>>,
    pub embedderd_pid: Option<Arc<AtomicU32>>,
}

/// Run one forced rebuild of `handle` and wait for its terminal status.
///
/// What: `Busy` when another run holds the claim; `Refused` for any other
/// claim refusal (held, serve-only, guard unavailable) or a task that died.
/// Test: `a_mismatch_on_load_queues_a_rebuild_that_restores_the_vector_lane`.
pub async fn run_force_rebuild(handle: Arc<IndexHandle>, maps: LaunchMaps) -> LaunchOutcome {
    // #10664: the same claim every reindex entry point takes (#8889).
    let claim = match crate::service::exclude_hold::claim_reindex(&handle, "auto-rebuild", true) {
        Ok(claim) => claim,
        Err(ReindexClaimError::AlreadyRunning { .. }) => return LaunchOutcome::Busy,
        Err(refused) => return LaunchOutcome::Refused(refused.to_string()),
    };
    let progress = Arc::new(ReindexProgress::new());
    if let Some(map) = maps.progress.as_ref() {
        map.insert(handle.id.clone(), Arc::clone(&progress));
    }
    // #10664: background priority, as `spawn_claimed_reindex` counts it.
    BACKGROUND_QUEUE_DEPTH.fetch_add(1, Ordering::Relaxed);
    let task = tokio::spawn(super::runner::run_reindex(
        handle,
        Arc::clone(&progress),
        true,
        maps.progress,
        maps.aborted,
        maps.embedderd_pid,
        false,
        None,
        claim,
    ));
    match task.await {
        Ok(()) => LaunchOutcome::Finished(progress.status.load()),
        Err(e) => LaunchOutcome::Refused(format!("rebuild task ended: {e}")),
    }
}
