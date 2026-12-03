//! The durable store's background drain and shutdown flush (#12518).
//!
//! Why: staged slot changes must reach trusty-memory without blocking the
//! registry hook that staged them, a failed write must be retried once memory
//! recovers, and a graceful exit must try once more. Split from `durable.rs`
//! for the SLOC cap; a child module, so it reaches the store's private state.
//! What: `ensure_drain` spawns one coalescing task per store; `shutdown_flush`
//! makes one bounded pass and reports what it could not write;
//! `next_drain_delay` decides between the coalesce path and backoff.
//! Test: `session::durable_tests::a_failed_write_is_retried_with_backoff_after_the_session_goes_idle`,
//! `session::durable_tests::shutdown_flushes_pending_slots_within_a_bound`,
//! `session::durable_s2b_tests::the_retry_delay_grows_only_after_a_failed_pass`,
//! `session::durable_s2b_tests::shutdown_flush_reports_slots_still_pending_after_its_pass`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tracing::warn;

use super::{COALESCE_WINDOW, DurableStore, RETRY_BASE, RETRY_CAP};

impl DurableStore {
    /// Flush every tracked session with pending slots (the drain's pass).
    async fn flush_all(&self) {
        let ids: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, t)| !t.pending.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            // Failures are already counted and logged by `settle`.
            let _ = self.flush(&id).await;
        }
    }

    /// How many slots, across every tracked session, wait to be written.
    fn pending_count(&self) -> usize {
        self.lock().values().map(|t| t.pending.len()).sum()
    }

    /// Write every pending slot once, within `bound`, at graceful shutdown.
    ///
    /// Why: a change staged inside the coalesce window, or a write still
    /// waiting on its retry, is lost when the daemon exits (#12518).
    /// What: stops the drain's retries, then runs one pass over every session
    /// with pending slots; gives up after `bound` so a hung trusty-memory
    /// never holds shutdown. Returns `true` only when the pass finished in
    /// time and left nothing pending: a write that was in flight when the
    /// pass took its snapshot can fail and be requeued behind it (#12518
    /// S2b), and that is reported as a warning with a count.
    /// Test: `session::durable_tests::shutdown_flushes_pending_slots_within_a_bound`,
    /// `session::durable_s2b_tests::shutdown_flush_reports_slots_still_pending_after_its_pass`.
    pub async fn shutdown_flush(&self, bound: Duration) -> bool {
        self.closed.store(true, Ordering::Release);
        if tokio::time::timeout(bound, self.flush_all()).await.is_err() {
            warn!(
                bound_ms = bound.as_millis() as u64,
                "durable session: shutdown flush timed out; pending slots not written (#12518)"
            );
            return false;
        }
        // #12518 (S2b): a requeue after the pass's snapshot is still unwritten.
        let left = self.pending_count();
        if left > 0 {
            warn!(
                pending_slots = left,
                "durable session: slots still pending after the shutdown flush; not written (#12518)"
            );
            return false;
        }
        true
    }

    /// Spawn the coalescing drain once, when a tokio runtime is present.
    ///
    /// Why: a failed write must reach memory once it recovers, even when the
    /// session never stages again (#12518).
    /// What: one task per store. Idle, it waits for a wake and the coalesce
    /// window; after a pass that had a failure and left slots pending it
    /// sleeps `next_drain_delay` instead (no wake can shorten it). It holds
    /// only a weak reference and ends when the store is dropped or shut down.
    /// Test: `session::durable_tests::a_failed_write_is_retried_with_backoff_after_the_session_goes_idle`.
    pub(super) fn ensure_drain(self: &Arc<Self>) {
        if self.drain_spawned.load(Ordering::Acquire) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.drain_spawned.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        handle.spawn(async move {
            let mut retry: Option<Duration> = None;
            loop {
                match retry {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => {
                        wake.notified().await;
                        tokio::time::sleep(COALESCE_WINDOW).await;
                    }
                }
                let Some(store) = weak.upgrade() else {
                    break;
                };
                if store.closed.load(Ordering::Acquire) {
                    break;
                }
                let failed_before = store.failed_writes();
                store.flush_all().await;
                // #12518 (S2b): only a failed pass backs off; a value staged
                // during a healthy pass takes the coalesce path (its stage
                // left a wake permit).
                let failed = store.failed_writes() > failed_before;
                retry = next_drain_delay(retry, failed, store.pending_count() > 0);
            }
        });
    }
}

/// The next retry delay: `RETRY_BASE` first, then doubled up to `RETRY_CAP`.
fn next_retry_delay(previous: Option<Duration>) -> Duration {
    previous.map_or(RETRY_BASE, |d| d.saturating_mul(2).min(RETRY_CAP))
}

/// The drain's wait after a pass: backoff only when the pass had a failure
/// and slots are still pending; otherwise `None` (wait for a wake, then the
/// coalesce window), so a busy healthy session keeps the normal interval.
/// Test: `session::durable_s2b_tests::the_retry_delay_grows_only_after_a_failed_pass`.
pub(crate) fn next_drain_delay(
    previous: Option<Duration>,
    pass_failed: bool,
    pending: bool,
) -> Option<Duration> {
    (pass_failed && pending).then(|| next_retry_delay(previous))
}
