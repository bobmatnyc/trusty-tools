//! The index budget for the file watcher's new-file ingest (#12159).
//!
//! Why: the reindex walk refuses a tree over [`IndexBudget`], but the watcher
//! indexed every new file it saw, so a bulk drop into a watched root grew the
//! index without a cap (#10692 saw `chunk_count` rise after a refused walk).
//! What: [`admit`] answers, per watcher write, whether the file may be
//! indexed. A file the index already holds (an edit) is always admitted. A new
//! file is admitted only while the index, counting it, stays inside the SAME
//! [`IndexBudget`] the walk resolves — file count and total on-disk bytes, both
//! inclusive at the limit, as [`IndexBudget::check`] is. A refusal bumps a
//! per-index counter that `GET /indexes/:id/status` reports, and each burst of
//! refusals logs ONE warning. If the index's file set cannot be read, a file
//! not already known is refused, never indexed.
//! Test: `watch_budget_tests` — `bulk_drop_over_budget_indexes_only_the_budget`,
//! `drop_under_budget_indexes_every_file`, `edit_at_budget_is_still_indexed`,
//! `unreadable_file_set_refuses_a_new_file`,
//! `rescan_over_budget_indexes_only_the_budget`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use tokio::sync::{Mutex, RwLock};

use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::index_budget::{BudgetExceeded, IndexBudget};
use crate::service::watch_roots::{absolute_for_key, WatchedRoot};

/// How long a loaded file set is trusted before the next write reloads it.
///
/// The set is updated in place for every file the gate admits, so the window
/// only bounds drift from OTHER writers (a reindex, `POST /index-file`).
const RELOAD_AFTER: Duration = Duration::from_secs(30);

/// One burst's refusals are summed over this window into a single warning.
const WARN_WINDOW: Duration = Duration::from_secs(5);

/// Why the last refusal happened, as `GET /indexes/:id/status` reports it.
const REASON_OVER_BUDGET: &str = "over_budget";
const REASON_CHECK_FAILED: &str = "budget_check_failed";

/// What the gate knows about one index's current contents.
#[derive(Default)]
struct Known {
    /// Corpus keys of every file the index holds. `None` until a load succeeds.
    files: Option<HashSet<String>>,
    /// Total on-disk bytes of `files`; a file that fails to stat adds zero.
    bytes: u64,
    /// When `files` was last loaded from the index.
    loaded_at: Option<Instant>,
    /// The budget resolved at that load.
    budget: IndexBudget,
}

/// The per-index gate: the known file set plus the refusal counters.
#[derive(Default)]
struct Gate {
    known: Mutex<Known>,
    /// Every watcher write this gate refused since the daemon started.
    skipped_total: AtomicU64,
    /// Refusals not yet reported by a warning.
    pending_warn: AtomicU64,
    /// A warning for the current burst is already scheduled.
    warn_armed: AtomicBool,
    /// `true` when the last refusal was a failed check, not a full budget.
    last_check_failed: AtomicBool,
    /// Test seam: a budget used in place of `IndexBudget::from_env()`.
    #[cfg(test)]
    budget_override: std::sync::Mutex<Option<IndexBudget>>,
    /// Test seam: make the next file-set load fail.
    #[cfg(test)]
    fail_load: AtomicBool,
    /// #13170: the root's download budget and when it was read, so a write
    /// burst reads the allowlist at most once per [`RELOAD_AFTER`].
    root_budget: std::sync::Mutex<Option<(Instant, Option<u64>)>>,
}

/// The process-wide gates, one per index (the `reindex::hash` pattern).
fn gates() -> &'static DashMap<IndexId, Arc<Gate>> {
    static GATES: OnceLock<DashMap<IndexId, Arc<Gate>>> = OnceLock::new();
    GATES.get_or_init(DashMap::new)
}

fn gate_for(id: &IndexId) -> Arc<Gate> {
    gates().entry(id.clone()).or_default().clone()
}

/// Watcher writes refused by the budget for `id`, and the last reason.
///
/// Why: the refusal must be visible without reading the daemon log.
/// What: `(0, None)` for an index that never had a refusal.
/// Test: `bulk_drop_over_budget_indexes_only_the_budget`.
pub fn skipped(id: &IndexId) -> (u64, Option<&'static str>) {
    let Some(gate) = gates().get(id).map(|g| g.clone()) else {
        return (0, None);
    };
    let total = gate.skipped_total.load(Ordering::Relaxed);
    let reason = (total > 0).then(|| {
        if gate.last_check_failed.load(Ordering::Relaxed) {
            REASON_CHECK_FAILED
        } else {
            REASON_OVER_BUDGET
        }
    });
    (total, reason)
}

/// May the watcher index the file at `abs`, stored under corpus key `key`?
///
/// Why: see the module doc; the walk's budget must hold for watcher writes.
/// What: (1) an uncapped budget admits at once; (2) the known set is loaded
/// from the index when absent or older than [`RELOAD_AFTER`]; (3) a key in the
/// set is an edit and is admitted; (4) a new key is admitted when
/// [`IndexBudget::check_totals`] passes for the set plus this file, and is then
/// added to the set; (5) otherwise, or when the load failed, it is refused and
/// counted. `table` resolves keys to disk for the byte total.
/// Test: `bulk_drop_over_budget_indexes_only_the_budget`,
/// `edit_at_budget_is_still_indexed`, `unreadable_file_set_refuses_a_new_file`.
pub(crate) async fn admit(
    index_id: &IndexId,
    table: &[WatchedRoot],
    indexer: &Arc<RwLock<CodeIndexer>>,
    abs: &Path,
    key: &str,
) -> bool {
    let gate = gate_for(index_id);
    // #13170: the primary root's own download budget raises its byte ceiling.
    let primary = table
        .iter()
        .find(|r| r.slot().is_none())
        .map(|r| r.canonical());
    let budget = gate.budget(primary);
    if budget.max_files.is_none() && budget.max_total_bytes.is_none() {
        return true;
    }
    let mut known = gate.known.lock().await;
    let stale = known
        .loaded_at
        .is_none_or(|at| at.elapsed() >= RELOAD_AFTER || known.budget != budget);
    if stale {
        match gate.load(indexer, table, budget).await {
            Ok((files, bytes)) => {
                *known = Known {
                    files: Some(files),
                    bytes,
                    loaded_at: Some(Instant::now()),
                    budget,
                };
            }
            Err(e) => {
                // #12159: fail closed — an unreadable file set refuses every
                // file the last good load did not already hold.
                tracing::warn!(index_id = %index_id, "watcher budget check failed: {e:#}");
                let edit = known.files.as_ref().is_some_and(|f| f.contains(key));
                if !edit {
                    gate.refuse(index_id, budget, true);
                }
                return edit;
            }
        }
    }
    let Some(files) = known.files.as_ref() else {
        gate.refuse(index_id, budget, true);
        return false;
    };
    if files.contains(key) {
        return true;
    }
    let len = std::fs::metadata(abs).map(|m| m.len()).unwrap_or(0);
    let verdict: Result<(), BudgetExceeded> =
        budget.check_totals(files.len() + 1, known.bytes.saturating_add(len));
    if verdict.is_err() {
        gate.refuse(index_id, budget, false);
        return false;
    }
    known.bytes = known.bytes.saturating_add(len);
    if let Some(files) = known.files.as_mut() {
        files.insert(key.to_owned());
    }
    true
}

impl Gate {
    fn budget(&self, root: Option<&Path>) -> IndexBudget {
        #[cfg(test)]
        if let Some(b) = *self
            .budget_override
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return b;
        }
        let Some(root) = root else {
            return IndexBudget::from_env();
        };
        let mut cached = self
            .root_budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let download = match *cached {
            Some((at, bytes)) if at.elapsed() < RELOAD_AFTER => bytes,
            _ => {
                let bytes = crate::allowlist::download_budget_for_root(root);
                *cached = Some((Instant::now(), bytes));
                bytes
            }
        };
        IndexBudget::from_env().with_download_budget(download)
    }

    /// The index's file set and its on-disk byte total.
    async fn load(
        &self,
        indexer: &Arc<RwLock<CodeIndexer>>,
        table: &[WatchedRoot],
        budget: IndexBudget,
    ) -> anyhow::Result<(HashSet<String>, u64)> {
        #[cfg(test)]
        if self.fail_load.swap(false, Ordering::SeqCst) {
            anyhow::bail!("injected file-set read failure");
        }
        let files: HashSet<String> = indexer
            .read()
            .await
            .indexed_file_set()
            .await?
            .into_iter()
            .collect();
        if budget.max_total_bytes.is_none() {
            return Ok((files, 0));
        }
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|k| absolute_for_key(table, Path::new(k)))
            .collect();
        let bytes = tokio::task::spawn_blocking(move || {
            paths
                .iter()
                .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
                .fold(0u64, u64::saturating_add)
        })
        .await?;
        Ok((files, bytes))
    }

    /// Count one refusal and schedule the burst's single warning.
    fn refuse(self: &Arc<Self>, index_id: &IndexId, budget: IndexBudget, check_failed: bool) {
        self.skipped_total.fetch_add(1, Ordering::Relaxed);
        self.last_check_failed
            .store(check_failed, Ordering::Relaxed);
        self.pending_warn.fetch_add(1, Ordering::Relaxed);
        if self.warn_armed.swap(true, Ordering::AcqRel) {
            return;
        }
        let gate = Arc::clone(self);
        let index_id = index_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(WARN_WINDOW).await;
            gate.warn_armed.store(false, Ordering::Release);
            let skipped = gate.pending_warn.swap(0, Ordering::AcqRel);
            tracing::warn!(
                index_id = %index_id,
                max_files = ?budget.max_files,
                max_total_bytes = ?budget.max_total_bytes,
                skipped,
                skipped_total = gate.skipped_total.load(Ordering::Relaxed),
                "watcher skipped new files: the index is at its budget \
                 (TRUSTY_MAX_INDEX_FILES / TRUSTY_MAX_INDEX_BYTES); narrow the index \
                 or raise the ceiling, then reindex",
            );
        });
    }
}

/// Test seam: use `budget` for `id` in place of the daemon's env budget.
#[cfg(test)]
pub(crate) fn set_budget_for_test(id: &IndexId, budget: IndexBudget) {
    let gate = gate_for(id);
    *gate
        .budget_override
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(budget);
}

/// Test seam: make the next file-set load for `id` fail, and drop the
/// current set so the next write must load.
#[cfg(test)]
pub(crate) async fn fail_next_load_for_test(id: &IndexId) {
    let gate = gate_for(id);
    gate.fail_load.store(true, Ordering::SeqCst);
    gate.known.lock().await.loaded_at = None;
}

/// Test seam: forget every gate for `id`.
#[cfg(test)]
pub(crate) fn reset_for_test(id: &IndexId) {
    gates().remove(id);
}
