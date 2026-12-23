//! Requeue of the batch in flight when the supervisor kills its sidecar.
//!
//! Why (#12349): the hard-limit kill (#10207) stops a sidecar mid-batch. The
//! batch failed with an IPC error, so the embed pass that sent it aborted and
//! the index's semantic stage read `Failed` until a retry resumed it.
//! What: the supervisor marks a [`TrackedClient`] killed before it kills the
//! sidecar, then hands it the replacement once a respawn answers, or abandons
//! it on give-up. A transport error on a killed client waits for that outcome,
//! bounded, and re-sends the batch to the replacement once. Every other
//! outcome fails with the reason and the kill's original cause.
//! Test: `hard_limit_kill_requeues_the_inflight_batch`,
//! `hard_limit_requeue_that_fails_surfaces_the_cause`, and
//! `supervisor_requeue_tests.rs`.

use std::sync::Arc;
use std::time::Duration;

use super::TrackedClient;
use crate::embedder_client::{EmbedderClient, EmbedderError};

/// Slack on top of the respawn's startup-probe timeout for the kill and reap.
pub(crate) const REQUEUE_MARGIN: Duration = Duration::from_secs(10);

/// What became of a killed sidecar.
#[derive(Clone)]
pub(crate) enum Handoff {
    /// No kill, or the respawn has not answered yet.
    Pending,
    /// The replacement that answered its startup probe.
    To(Arc<dyn EmbedderClient>),
    /// No replacement will come; the reason.
    Abandoned(String),
}

impl TrackedClient {
    /// Mark this client's sidecar as killed by the supervisor.
    ///
    /// Why: only a supervisor-initiated kill has a replacement coming; a crash
    /// the supervisor did not cause keeps failing its batch as before.
    /// What: call before the kill. A failed call then waits up to `wait` for
    /// [`Self::hand_off`] or [`Self::abandon`]. A second mark is ignored.
    /// Test: `requeue_without_a_replacement_fails_at_its_bound`.
    pub(crate) fn mark_killed(&self, wait: Duration) {
        let _ = self.killed_wait.set(wait);
    }

    /// Give a killed client's waiting batches the replacement.
    /// Test: `hard_limit_kill_requeues_the_inflight_batch`.
    pub(crate) fn hand_off(&self, next: Arc<dyn EmbedderClient>) {
        self.handoff.send_replace(Handoff::To(next));
    }

    /// Fail a killed client's waiting batches: no replacement will come.
    /// Test: `hard_limit_requeue_that_fails_surfaces_the_cause`.
    pub(crate) fn abandon(&self, reason: &str) {
        self.handoff.send_if_modified(|h| {
            let pending = matches!(h, Handoff::Pending);
            if pending {
                *h = Handoff::Abandoned(reason.to_owned());
            }
            pending
        });
    }

    /// Re-send `texts`, whose call failed with `cause`, to the replacement.
    ///
    /// Why: see the module doc. A batch must never be reported done when it
    /// was dropped, so every arm that does not embed it returns an error.
    /// What: a client never marked killed returns `cause` unchanged. A killed
    /// one waits for the hand-off and sends the batch to the replacement once;
    /// an abandon, the wait bound, or the replacement's own error fails with
    /// that reason and `cause`.
    /// Test: `hard_limit_kill_requeues_the_inflight_batch`,
    /// `hard_limit_requeue_that_fails_surfaces_the_cause`,
    /// `requeue_without_a_replacement_fails_at_its_bound`,
    /// `requeue_the_replacement_fails_keeps_both_causes`,
    /// `a_crash_the_supervisor_did_not_cause_is_not_requeued`.
    pub(super) async fn requeue(
        &self,
        texts: Vec<String>,
        cause: EmbedderError,
    ) -> Result<Vec<Vec<f32>>, EmbedderError> {
        let Some(&wait) = self.killed_wait.get() else {
            return Err(cause);
        };
        let mut rx = self.handoff.subscribe();
        let outcome = tokio::time::timeout(wait, async {
            rx.wait_for(|h| !matches!(h, Handoff::Pending))
                .await
                .map(|h| h.clone())
        })
        .await;
        let next = match outcome {
            Ok(Ok(Handoff::To(next))) => next,
            Ok(Ok(Handoff::Abandoned(reason))) => return Err(failed(&reason, &cause)),
            // The sender lives in `self`, so it cannot close while we wait.
            Ok(Ok(Handoff::Pending)) | Ok(Err(_)) => {
                return Err(failed("the hand-off channel closed", &cause));
            }
            Err(_) => {
                let reason = format!("no replacement sidecar within {}s", wait.as_secs());
                return Err(failed(&reason, &cause));
            }
        };
        tracing::warn!(
            texts = texts.len(),
            "EmbedderSupervisor: re-sending a batch the sidecar kill cut off ({cause})"
        );
        next.embed_batch(texts)
            .await
            .map_err(|e| failed(&format!("the replacement failed it: {e}"), &cause))
    }
}

/// The error for a requeue that did not embed its batch.
fn failed(reason: &str, cause: &EmbedderError) -> EmbedderError {
    EmbedderError::Stdio(format!(
        "batch requeue after the supervisor's sidecar kill failed: {reason} (kill cause: {cause})"
    ))
}

#[cfg(all(test, unix))]
#[path = "supervisor_requeue_tests.rs"]
mod tests;
