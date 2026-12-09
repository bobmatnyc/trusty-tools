//! The reindex walk, run off the async workers and bounded by a deadline.
//!
//! Why (#13137): an opted-in cloud-storage folder can stall a directory
//! listing or `stat` for as long as the provider takes. The walk already ran
//! on the blocking pool (`spawn_blocking`, #4356), so a stall never parked an
//! async worker: other indexes, RPCs and health kept answering. What it did
//! not have was an end: a stalled walk held this index's reindex permit and a
//! slot of the shared reindex semaphore forever, which queues every other
//! index's reindex behind it. The deadline frees both.
//! What: [`walk_and_budget`] runs the walk plus the budget check through
//! [`run_bounded`]. On the deadline it answers an empty walk whose budget
//! verdict is the timeout reason, so the runner's existing budget-refusal arm
//! fails the reindex cleanly. The blocking thread cannot be cancelled; it is
//! abandoned and ends when the filesystem answers.
//! Test: `stalled_walk_times_out_without_blocking_other_tasks`,
//! `walk_deadline_reads_env_and_zero_disables`.

use std::sync::Arc;
use std::time::Duration;

use crate::core::registry::IndexHandle;
use crate::service::walker::WalkResult;

/// Environment variable naming the walk deadline in seconds; `0` disables it.
pub(super) const WALK_DEADLINE_ENV: &str = "TRUSTY_WALK_DEADLINE_SECS";

/// Default walk deadline: generous, so only a stalled listing reaches it.
pub(super) const DEFAULT_WALK_DEADLINE: Duration = Duration::from_secs(1800);

/// Why [`run_bounded`] returned no value.
pub(super) enum BoundedError {
    /// The deadline passed; the blocking thread is abandoned.
    TimedOut(Duration),
    /// The closure panicked; the payload is re-raised by the caller.
    Panicked(Box<dyn std::any::Any + Send + 'static>),
    /// The runtime is shutting down.
    Cancelled,
}

/// The walk deadline from [`WALK_DEADLINE_ENV`], else the default.
///
/// What: `0` disables the deadline (`None`); an unparsable value logs a
/// warning and uses [`DEFAULT_WALK_DEADLINE`].
pub(super) fn walk_deadline_from(raw: Option<&str>) -> Option<Duration> {
    match raw.map(str::trim) {
        None | Some("") => Some(DEFAULT_WALK_DEADLINE),
        Some(v) => match v.parse::<u64>() {
            Ok(0) => None,
            Ok(secs) => Some(Duration::from_secs(secs)),
            Err(_) => {
                tracing::warn!(
                    "{WALK_DEADLINE_ENV}={v:?} is not a number of seconds; using {}s",
                    DEFAULT_WALK_DEADLINE.as_secs()
                );
                Some(DEFAULT_WALK_DEADLINE)
            }
        },
    }
}

/// Run `f` on the blocking pool, waiting at most `limit`.
///
/// Why: the async caller must never wait forever on a filesystem call.
/// What: `spawn_blocking` plus `tokio::time::timeout`; `None` waits without a
/// deadline.
/// Test: `stalled_walk_times_out_without_blocking_other_tasks`.
pub(super) async fn run_bounded<T, F>(f: F, limit: Option<Duration>) -> Result<T, BoundedError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let task = tokio::task::spawn_blocking(f);
    let joined = match limit {
        Some(limit) => match tokio::time::timeout(limit, task).await {
            Ok(joined) => joined,
            Err(_) => return Err(BoundedError::TimedOut(limit)),
        },
        None => task.await,
    };
    joined.map_err(|e| match e.try_into_panic() {
        Ok(payload) => BoundedError::Panicked(payload),
        Err(_) => BoundedError::Cancelled,
    })
}

/// Walk the index and check its budget, bounded by the walk deadline.
///
/// What: the budget verdict is `Err(reason)` when the tree is over budget or
/// when the deadline passed (with an empty walk). Panics and runtime shutdown
/// come back as [`BoundedError`].
/// Test: `stalled_walk_times_out_without_blocking_other_tasks` covers the
/// bound; the walk and budget are covered by the reindex suites.
pub(super) async fn walk_and_budget(
    handle: Arc<IndexHandle>,
) -> Result<(WalkResult, Result<(), String>), BoundedError> {
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let id = handle.id.0.clone();
    let walked = run_bounded(
        move || {
            let walk = super::orchestrator::collect_files_to_index(&handle);
            // #4356: refuse a tree too large to index completely.
            let budget = crate::service::index_budget::IndexBudget::from_env()
                .check(&walk.files)
                .map_err(|over| over.to_string());
            (walk, budget)
        },
        limit,
    )
    .await;
    match walked {
        Err(BoundedError::TimedOut(limit)) => {
            let reason = format!(
                "the folder walk did not finish within {}s (a directory listing or file \
                 status call stalled, often a cloud-storage folder); set {WALK_DEADLINE_ENV} \
                 to change the limit (#13137)",
                limit.as_secs()
            );
            tracing::warn!("reindex[{id}]: {reason}");
            let empty = WalkResult {
                files: Vec::new(),
                skipped_dirs: 0,
                oversized: Vec::new(),
                cloud_only: 0,
            };
            Ok((empty, Err(reason)))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stalled walk ends at the deadline, and a task standing in for
    /// another RPC or index finishes while the walk is stalled, on a
    /// single-worker runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn stalled_walk_times_out_without_blocking_other_tasks() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let stalled = tokio::spawn(run_bounded(
            move || {
                // Stands in for a directory listing that never answers.
                let _ = release_rx.recv();
            },
            Some(Duration::from_millis(300)),
        ));

        let other = tokio::time::timeout(Duration::from_millis(200), async {
            tokio::task::yield_now().await;
            "answered"
        })
        .await;
        assert_eq!(other.ok(), Some("answered"), "another task was blocked");

        let outcome = tokio::time::timeout(Duration::from_secs(5), stalled).await;
        // Unstick the abandoned blocking thread so the runtime can shut down.
        let _ = release_tx.send(());
        let outcome = outcome.expect("the stalled walk must end at its deadline");
        assert!(matches!(
            outcome.expect("join"),
            Err(BoundedError::TimedOut(_))
        ));
    }

    #[test]
    fn walk_deadline_reads_env_and_zero_disables() {
        assert_eq!(walk_deadline_from(None), Some(DEFAULT_WALK_DEADLINE));
        assert_eq!(walk_deadline_from(Some("0")), None);
        assert_eq!(
            walk_deadline_from(Some("45")),
            Some(Duration::from_secs(45))
        );
        assert_eq!(walk_deadline_from(Some("x")), Some(DEFAULT_WALK_DEADLINE));
    }
}
