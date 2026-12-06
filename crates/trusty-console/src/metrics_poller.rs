//! Background metrics poller for supervised stdio MCP connections (epic #1104).
//!
//! Why: The trusty-console needs to periodically fetch `ConsoleMetricsReport`
//! from each local service over a persistent stdio MCP connection and cache the
//! latest result so the `/api/console/metrics/analyze` route can respond
//! instantly without blocking on an MCP round-trip.
//! What: `MetricsCache` is the read/write handle (Arc<RwLock<Option<…>>>).
//! `start` spawns a background task that calls `McpServiceHandle::poll_metrics`
//! every `interval` seconds and writes the result into the cache. On failure
//! the previous cached value is retained; #12849: failures back off
//! exponentially ([`POLL_BACKOFF_CAP`]) and log WARN once per failing run.
//! Test: `test_metrics_cache_initialises_empty` and
//! `test_metrics_cache_overwrite` in this module;
//! `poller_backs_off_and_warns_once_for_a_failing_service_12849`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tracing::{debug, info};
use trusty_common::console_metrics::ConsoleMetricsReport;

use crate::mcp_handle::{McpHandleError, McpServiceHandle};
use crate::retry::{FailureEdge, PollBackoff, warn_or_debug};

/// The longest a failing service waits between polls (#12849).
///
/// Why: long enough that a service stuck behind a 30 s call timeout is not
/// re-asked every 15 s, short enough that a recovered service reappears on the
/// dashboard within two minutes.
pub const POLL_BACKOFF_CAP: Duration = Duration::from_secs(120);

// ─── cache ───────────────────────────────────────────────────────────────────

/// Shared read/write handle to a cached `ConsoleMetricsReport`.
///
/// Why: The route handler must never block on an MCP call. The background
/// poller writes to this cache; route handlers read from it.
/// What: Wraps `Arc<RwLock<Option<ConsoleMetricsReport>>>`. `None` means no
/// successful poll has completed yet (first boot or service absent).
/// Test: `test_metrics_cache_initialises_empty` and
/// `test_metrics_cache_overwrite`.
#[derive(Clone, Debug)]
pub struct MetricsCache {
    inner: Arc<RwLock<Option<ConsoleMetricsReport>>>,
}

impl Default for MetricsCache {
    /// Why: Required by clippy's `new_without_default` lint.
    /// What: Delegates to `MetricsCache::new()`.
    /// Test: Implicitly tested wherever `MetricsCache::new()` is called.
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsCache {
    /// Create a new, empty `MetricsCache`.
    ///
    /// Why: Start empty so the route can distinguish "not yet polled" from a
    /// successful but trivially empty report.
    /// What: Allocates `Arc<RwLock<None>>`.
    /// Test: `test_metrics_cache_initialises_empty`.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(None)),
        }
    }

    /// Read the latest cached report (may be `None` before the first poll).
    ///
    /// Why: Route handlers call this to serve the report without blocking.
    /// What: Acquires a read lock, clones the value, releases the lock.
    /// Test: `test_metrics_cache_overwrite`.
    pub async fn get(&self) -> Option<ConsoleMetricsReport> {
        self.inner.read().await.clone()
    }

    /// Write a new report into the cache.
    ///
    /// Why: The poller calls this after each successful poll.
    /// What: Acquires a write lock, replaces the inner value.
    /// Test: `test_metrics_cache_overwrite`.
    pub async fn set(&self, report: ConsoleMetricsReport) {
        *self.inner.write().await = Some(report);
    }
}

// ─── background task ────────────────────────────────────────────────────────

/// Run one poll and write the report into `cache` on success.
///
/// What: returns the handle's error unlogged, so the loop chooses the level.
/// Test: `poller_backs_off_and_warns_once_for_a_failing_service_12849`.
async fn try_poll(handle: &McpServiceHandle, cache: &MetricsCache) -> Result<(), McpHandleError> {
    let report = handle.poll_metrics().await?;
    debug!(
        service_id = %report.service_id,
        status = ?report.status,
        "metrics_poller: poll succeeded"
    );
    cache.set(report).await;
    Ok(())
}

/// Run one poll cycle against `handle` and update `cache` on success.
///
/// Why: Extracted so the loop body is easy to reason about in isolation.
/// What: [`try_poll`]; a failure keeps the previous cache value and logs at
/// DEBUG, because the background loop owns the WARN for that service (#12849).
/// Test: Covered by end-to-end smoke test (no live binary available in unit tests).
///
// #6360: `pub(crate)` so a completed delete can refresh the roster it changed
// immediately, instead of leaving the dashboard on a cache written up to one
// poll interval ago. See `routes::deletes::refresh_metrics`.
pub(crate) async fn poll_once(handle: &McpServiceHandle, cache: &MetricsCache) {
    if let Err(e) = try_poll(handle, cache).await {
        debug!(service = handle.binary(), error = %e, "metrics_poller: one-off poll failed");
    }
}

/// Spawn the background metrics poll loop for `handle`, writing into `cache`.
///
/// Why: This is the single place where the poll interval and error-logging
/// policy are set for the metrics poller, mirroring the services `poller::start`.
/// Accepts `Arc<McpServiceHandle>` so the caller (lib.rs::run_serve) can share
/// the same handle with on-demand routes (e.g. the analyze visualize route)
/// without starting a second child process for the same binary.
/// What: Spawns a tokio task that polls immediately, then waits `interval`
/// after a success. #12849: after a failure it waits on [`PollBackoff`]
/// (`interval` doubling to [`POLL_BACKOFF_CAP`]); the first failure of a run
/// logs WARN, repeats log DEBUG, and the success that ends the run logs INFO.
/// Test: `poller_backs_off_and_warns_once_for_a_failing_service_12849`; the
/// schedule itself is `poll_backoff_doubles_to_the_cap_and_resets_on_success_12849`.
pub fn start(handle: Arc<McpServiceHandle>, cache: MetricsCache, interval: Duration) {
    tokio::spawn(async move {
        info!(
            "metrics_poller: starting (interval={}s)",
            interval.as_secs()
        );
        let mut pace = PollBackoff::new(interval, POLL_BACKOFF_CAP);
        let edge = FailureEdge::default();
        let service = handle.binary().to_owned();
        loop {
            let delay = match try_poll(&handle, &cache).await {
                Ok(()) => {
                    if edge.recover() {
                        info!(service = %service, "metrics_poller: poll recovered");
                    }
                    pace.after_success()
                }
                Err(e) => {
                    let delay = pace.after_failure();
                    warn_or_debug!(
                        edge.fail(),
                        service = %service,
                        error = %e,
                        next_poll_secs = delay.as_secs_f32(),
                        "metrics_poller: poll failed — retaining previous cache, backing off"
                    );
                    delay
                }
            };
            tokio::time::sleep(delay).await;
        }
    });
}

// ─── tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use trusty_common::console_metrics::{ServiceHealth, make_report};

    /// Why: A freshly-constructed cache must return `None` before any poll
    /// completes, so the route can distinguish "no data yet" from a real report.
    /// What: Creates a new cache and asserts `get()` is `None`.
    /// Test: This test.
    #[tokio::test]
    async fn test_metrics_cache_initialises_empty() {
        let cache = MetricsCache::new();
        assert!(cache.get().await.is_none(), "cache must start empty");
    }

    /// Why: A second `set` must replace the previous value so the route always
    /// sees the freshest report.
    /// What: Calls `set` twice with different reports, asserts the final
    /// `get` reflects the second write.
    /// Test: This test.
    #[tokio::test]
    async fn test_metrics_cache_overwrite() {
        let cache = MetricsCache::new();
        cache
            .set(make_report(
                "trusty-analyze",
                "Trusty Analyze",
                "0.6.0",
                ServiceHealth::Degraded,
                serde_json::json!({}),
                1,
            ))
            .await;
        cache
            .set(make_report(
                "trusty-analyze",
                "Trusty Analyze",
                "0.7.0",
                ServiceHealth::Ok,
                serde_json::json!({ "search_reachable": true }),
                1,
            ))
            .await;
        let got = cache.get().await.expect("must have report");
        assert_eq!(got.version, "0.7.0");
        assert_eq!(got.status, ServiceHealth::Ok);
    }
}
