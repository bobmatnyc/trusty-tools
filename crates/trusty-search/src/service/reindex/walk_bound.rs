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
//! abandoned and ends when the filesystem answers. [`WalkClaim`] keeps a new
//! walk of the same index from starting while the abandoned one still runs,
//! so a stalled folder holds at most one walk thread.
//! Test: `stalled_walk_times_out_without_blocking_other_tasks`,
//! `walk_deadline_reads_env_and_zero_disables`,
//! `second_walk_is_refused_while_the_abandoned_one_runs`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::core::bounded_io::run_bounded;
pub(super) use crate::core::bounded_io::BoundedError;
use crate::core::registry::IndexHandle;
use crate::service::walker::WalkResult;

/// Environment variable naming the walk deadline in seconds; `0` disables it.
pub(super) const WALK_DEADLINE_ENV: &str = "TRUSTY_WALK_DEADLINE_SECS";

/// Default walk deadline: generous, so only a stalled listing reaches it.
pub(super) const DEFAULT_WALK_DEADLINE: Duration = Duration::from_secs(1800);

/// Index ids whose walk is running, including one abandoned at its deadline.
static WALKS_RUNNING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// One running walk of an index; dropping it (when the walk's thread ends)
/// lets the next walk of that index start.
pub(super) struct WalkClaim(String);

impl WalkClaim {
    /// Claim the walk of `id`; `None` while an earlier walk still runs.
    pub(super) fn claim(id: &str) -> Option<Self> {
        let mut running = WALKS_RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        running
            .get_or_insert_with(HashSet::new)
            .insert(id.to_string())
            .then(|| Self(id.to_string()))
    }
}

impl Drop for WalkClaim {
    fn drop(&mut self) {
        let mut running = WALKS_RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(set) = running.as_mut() {
            set.remove(&self.0);
        }
    }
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
    let Some(claim) = WalkClaim::claim(&id) else {
        let reason = "an earlier walk of this index is still stuck in the filesystem \
                      (often a cloud-storage folder); this reindex is refused until \
                      it ends (#13137)"
            .to_string();
        tracing::warn!("reindex[{id}]: {reason}");
        return Ok((empty_walk(), Err(reason)));
    };
    let walked = run_bounded(
        move || {
            // Held until this thread ends, even after the caller gave up.
            let _claim = claim;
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
            Ok((empty_walk(), Err(reason)))
        }
        other => other,
    }
}

/// The "zero files" walk diagnostic, or `None` when it does not apply.
///
/// Why (#13137): a timed-out or refused walk answers an empty file list; the
/// "check gitignore rules" hint would then hide the real reason, which the
/// budget-refusal arm reports.
/// Test: `zero_files_reason_is_skipped_when_the_walk_was_refused`.
pub(super) fn zero_files_reason(
    root: &std::path::Path,
    total: usize,
    cloud_only: usize,
    walk_refused: bool,
) -> Option<String> {
    if total != 0 || walk_refused {
        return None;
    }
    Some(if !root.exists() {
        format!("root path does not exist: {}", root.display())
    } else {
        format!(
            "walk produced zero files under {}; check gitignore rules, \
             path_filter, and extension allow-list ({cloud_only} cloud-only file(s) \
             skipped, #13137)",
            root.display(),
        )
    })
}

fn empty_walk() -> WalkResult {
    WalkResult {
        files: Vec::new(),
        skipped_dirs: 0,
        oversized: Vec::new(),
        cloud_only: 0,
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

    /// While an abandoned walk of an index still runs, the next walk of that
    /// index is refused; once the stuck thread ends, a walk may start again.
    #[tokio::test]
    async fn second_walk_is_refused_while_the_abandoned_one_runs() {
        let id = "walk-claim-13137";
        let claim = WalkClaim::claim(id).expect("first walk claims the index");
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let stalled = run_bounded(
            move || {
                let _claim = claim;
                let _ = release_rx.recv();
            },
            Some(Duration::from_millis(100)),
        )
        .await;
        assert!(matches!(stalled, Err(BoundedError::TimedOut(_))));
        assert!(
            WalkClaim::claim(id).is_none(),
            "a second walk started while the abandoned one still runs"
        );

        let _ = release_tx.send(());
        let freed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(c) = WalkClaim::claim(id) {
                    return c;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(freed.is_ok(), "the claim frees once the stuck walk ends");
    }

    #[test]
    fn zero_files_reason_is_skipped_when_the_walk_was_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(zero_files_reason(dir.path(), 0, 0, true), None);
        assert_eq!(zero_files_reason(dir.path(), 3, 0, false), None);
        let hint = zero_files_reason(dir.path(), 0, 2, false).expect("diagnostic");
        assert!(
            hint.contains("zero files") && hint.contains("2 cloud-only"),
            "{hint}"
        );
    }
}
