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
use crate::service::index_admission::RootsWalk;
use crate::service::index_budget::IndexBudget;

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

/// What [`prepare_walk`] leaves for [`walk_and_budget`] (#13170).
pub(super) enum Prepared {
    /// No download budget: the plain walk.
    Plain,
    /// The root's download budget and what its hydrate phase did.
    Hydrated {
        download: u64,
        hydrated: super::hydrate_root::RootHydrate,
    },
    /// The first walk ended the reindex: a refusal reason, or a panic or
    /// runtime shutdown.
    Ended(Result<String, BoundedError>),
}

/// #13170: an opted-in root's first walk and hydrate phase, run BEFORE the
/// reindex permits.
///
/// Why: the phase can last up to its deadline (2 h). Under the reindex
/// permits it would hold a slot of the shared semaphore, and the background
/// semaphore has one permit that the deferred-embed queue also takes, so one
/// slow cloud folder would stall every other index's background reindex and
/// embed pass. The per-index [`ReindexClaim`](super::ReindexClaim) already
/// keeps a second reindex of the same index out, and [`WalkClaim`] keeps an
/// abandoned walk of it from overlapping, so no permit is needed here.
/// What: reads the root's download budget once; without one returns
/// [`Prepared::Plain`]. Otherwise walks under [`WalkClaim`], sizes the local
/// files, and downloads within the remaining budget.
/// Test: `stalled_phase_holds_no_reindex_permit`,
/// `second_unchanged_reindex_downloads_nothing`.
pub(super) async fn prepare_walk(handle: &Arc<IndexHandle>) -> Prepared {
    // Read once per reindex; honoured on an exact allowlist match only.
    let Some(download) = crate::allowlist::download_budget_for_root(&handle.root_path) else {
        return Prepared::Plain;
    };
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let id = handle.id.0.clone();
    let Some(claim) = WalkClaim::claim(&id) else {
        return Prepared::Ended(Ok(claim_refused(&id)));
    };
    // First walk: list the dataless files and size the local ones; the claim
    // comes back out with it.
    let h = Arc::clone(handle);
    let first = run_bounded(
        move || {
            let walk = super::orchestrator::collect_files_to_index(&h);
            let local = local_bytes(&walk.files);
            (walk, local, claim)
        },
        limit,
    )
    .await;
    let (walk, local, _claim) = match first {
        Ok(triple) => triple,
        Err(e) => {
            return Prepared::Ended(
                timed_out::<()>(&id, Err(e)).map(|(_, v, ())| v.err().unwrap_or_default()),
            )
        }
    };
    // The budget covers the whole root, so what is already on disk (earlier
    // downloads included) counts against it.
    let remaining = download.saturating_sub(local);
    let hydrated = super::hydrate_root::hydrate_root(handle, &walk, remaining).await;
    Prepared::Hydrated { download, hydrated }
}

/// Walk the index and check its budget, bounded by the walk deadline.
///
/// What: the budget verdict is `Err(reason)` when the tree is over budget or
/// when the deadline passed (with an empty walk). Panics and runtime shutdown
/// come back as [`BoundedError`]. #13170: after [`prepare_walk`] hydrated a
/// root, this walk admits the downloaded files, updates the record, checks
/// the root's own budget and reports the hydrate skips.
/// Test: `stalled_walk_times_out_without_blocking_other_tasks` covers the
/// bound; `opted_root_downloads_and_indexes`, `non_opted_root_downloads_nothing`.
pub(super) async fn walk_and_budget(
    handle: Arc<IndexHandle>,
    prepared: Prepared,
) -> Result<(RootsWalk, Result<(), String>), BoundedError> {
    let (download, hydrated) = match prepared {
        Prepared::Plain => (None, None),
        Prepared::Hydrated { download, hydrated } => (Some(download), Some(hydrated)),
        Prepared::Ended(Ok(reason)) => return Ok((empty_walk(), Err(reason))),
        Prepared::Ended(Err(e)) => return Err(e),
    };
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let id = handle.id.0.clone();
    let Some(claim) = WalkClaim::claim(&id) else {
        return Ok((empty_walk(), Err(claim_refused(&id))));
    };
    let budget = IndexBudget::from_env().with_download_budget(download);
    let record = hydrated.as_ref().and_then(|h| h.record.clone());
    let walked = bounded_walk(Arc::clone(&handle), claim, budget, record, limit).await;
    let (walk, verdict, ()) = timed_out(&id, walked)?;
    match &hydrated {
        Some(h) => record_hydrate_skips(&handle, h).await,
        None => log_skips(&handle).await,
    }
    Ok((walk, verdict))
}

/// The refusal while an earlier walk of the index is still stuck.
fn claim_refused(id: &str) -> String {
    let reason = "an earlier walk of this index is still stuck in the filesystem \
                  (often a cloud-storage folder); this reindex is refused until \
                  it ends (#13137)"
        .to_string();
    tracing::warn!("reindex[{id}]: {reason}");
    reason
}

/// Walk, update the hydrate record when one is given, and check `budget`;
/// the claim is held until the blocking thread ends.
async fn bounded_walk(
    handle: Arc<IndexHandle>,
    claim: WalkClaim,
    budget: IndexBudget,
    record: Option<(std::path::PathBuf, super::hydrate_root::HydrateRecord)>,
    limit: Option<Duration>,
) -> Result<(RootsWalk, Result<(), String>, ()), BoundedError> {
    run_bounded(
        move || {
            // Held until this thread ends, even after the caller gave up.
            let _claim = claim;
            let walk = super::orchestrator::collect_files_to_index(&handle);
            if let Some((path, old)) = record {
                super::hydrate_root::update_record(&handle, &path, &old, &walk);
            }
            // #4356: refuse a tree too large to index completely.
            let verdict = budget.check(&walk.files).map_err(|over| over.to_string());
            (walk, verdict, ())
        },
        limit,
    )
    .await
}

/// #13170: bytes of the admitted local files; an unreadable one counts 0, as
/// in [`IndexBudget::check`]. Blocking.
fn local_bytes(files: &[std::path::PathBuf]) -> u64 {
    files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .fold(0u64, |sum, m| sum.saturating_add(m.len()))
}

/// Map a walk deadline to an empty walk refused with the reason.
fn timed_out<T: Default>(
    id: &str,
    walked: Result<(RootsWalk, Result<(), String>, T), BoundedError>,
) -> Result<(RootsWalk, Result<(), String>, T), BoundedError> {
    match walked {
        Err(BoundedError::TimedOut(limit)) => {
            let reason = format!(
                "the folder walk did not finish within {}s (a directory listing or file \
                 status call stalled, often a cloud-storage folder); set {WALK_DEADLINE_ENV} \
                 to change the limit (#13137)",
                limit.as_secs()
            );
            tracing::warn!("reindex[{id}]: {reason}");
            Ok((empty_walk(), Err(reason), T::default()))
        }
        other => other,
    }
}

/// #13170: replace the `cloud_only` reason of an opted-in root with what the
/// hydrate phase did, and log the per-reason summary once.
async fn record_hydrate_skips(handle: &IndexHandle, hydrated: &super::hydrate_root::RootHydrate) {
    if hydrated.ran {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.skipped_by_reason.remove("cloud_only");
        let (files, bytes) = hydrated.other_roots;
        diag.add_skip("cloud_only", files, bytes);
        diag.add_skip(
            "exceeds_size_limit",
            hydrated.over_cap.0,
            hydrated.over_cap.1,
        );
        for (reason, (files, bytes)) in &hydrated.outcome.skipped {
            diag.add_skip(reason.key(), *files, *bytes);
        }
    }
    log_skips(handle).await;
}

/// #13170: the one log line per reindex naming every skip reason.
async fn log_skips(handle: &IndexHandle) {
    let summary = handle.walk_diagnostics.read().await.skip_summary();
    if !summary.is_empty() {
        tracing::info!(
            "reindex[{}]: skipped by reason: {summary} (#13170)",
            handle.id
        );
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

fn empty_walk() -> RootsWalk {
    let result = crate::service::walker::WalkResult {
        files: Vec::new(),
        skipped_dirs: 0,
        unreadable: 0,
        oversized: Vec::new(),
        cloud_only: Vec::new(),
        unsupported_ext: 0,
    };
    RootsWalk {
        result,
        unread_paths: Vec::new(),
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
