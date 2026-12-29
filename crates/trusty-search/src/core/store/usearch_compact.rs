//! HNSW graph compaction after remove churn (issue #9450).
//!
//! Why: usearch 2.25.2 `Index::remove` unlinks a node without re-linking its
//! neighbours, and a later `add` reuses the freed slot, so in-links that
//! pointed at the removed vector now lead somewhere unrelated. Under heavy
//! churn a surviving vector is left with no useful in-links and an unfiltered
//! search cannot reach it, even with its own embedding as the query (#9414's
//! report: absent from the top 800 at ef 256, rank 1 under a path filter).
//! The Rust API exposes no compaction, so the repair is a fresh build, which
//! links every surviving node again.
//!
//! What: [`CompactState`] counts churn (removals plus replacements) on every
//! store mutation path and carries the graph-heal generation; both persist in
//! the key sidecar, so the count survives a restart where
//! `removed_since_save` does not. [`UsearchStore::compact_graph_now`]
//! rebuilds at the CURRENT precision from a copy of the vectors (see
//! `usearch_compact_snapshot`), so writers wait only for the copy and the
//! swap, never for the build; a write during the build abandons the swap. It
//! writes nothing to disk; the caller's next save publishes the rebuilt graph
//! through the shrink-guarded `save`, and the sidecar records which graph
//! file its heal marker describes ([`verified_heal_epoch`]). Callers:
//! - the idle write-cooldown persist (not during a staged reindex) and the
//!   incremental persister, once churn crosses [`compact_threshold`] or the
//!   graph is unhealed, and writes have gone quiet. The persister usually
//!   runs while writes are still arriving, so it then starts
//!   [`UsearchStore::spawn_compact_once_quiet`], which compacts in memory
//!   once they stop; the next save publishes the result;
//! - M005, unconditionally, after it drops orphaned vectors;
//! - [`UsearchStore::heal_on_load`], once per pre-#9450 snapshot. A build whose
//!   end-of-build repair is still due is repaired in place there (#14095).
//!
//! Test: `super::tests_9450`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use tokio::sync::Semaphore;

use super::super::store_config::{MmapServeMode, VectorQuant};
use super::types::{CompactMode, CompactReport, GraphStamp, ReindexProbe, StoreKeyMap};
use super::usearch_compact_snapshot::build_from_snapshot;
use super::usearch_requant::{no_fault, RebuildFault};
use super::usearch_store::UsearchStore;

/// The graph-heal generation a snapshot is stamped with once rebuilt.
///
/// A sidecar written before #9450 carries no `heal_epoch` and reads as 0, so
/// [`UsearchStore::heal_on_load`] compacts it once; a later release that
/// needs another one-time heal bumps this number.
pub(super) const GRAPH_HEAL_EPOCH: u32 = 1;

/// Churn, as a fraction of live keys, that makes a compaction due: 1/10.
///
/// Why 10%: `tests_9450::threshold_margin_sweep` (20K clustered keys, f16,
/// default graph, three seeds) counts survivors that miss rank-1 self-recall
/// as churn since the last rebuild grows. A fresh build missed 0/2/0; at 10%
/// churn 1/4/1, at 20% 3/5/2, at 30% 8/12/3, at 100% 38/46/39. Stranding
/// starts with the first churn and grows faster than linearly, so the
/// threshold trades rebuild cost against that tail: at 10% the damage stays
/// within ~2 survivors per 20K of a fresh build, while a 150K-key index
/// rebuilds at most once per 15K churn events (about 10 re-inserted vectors
/// per churn event, amortised).
const COMPACT_CHURN_DIVISOR: u64 = 10;

/// Floor on the threshold so a tiny index does not rebuild on every persist.
const MIN_COMPACT_CHURN: u64 = 32;

/// Shortest write-quiet window before an `IfDue` compaction starts (#9450).
/// The window is the last build's duration when that is longer.
const COMPACT_QUIET_FLOOR: Duration = Duration::from_secs(1);

/// A compaction lost the race with a write between the copy and the swap
/// (#9450). Not a failure: the next quiet `IfDue` compaction retries it, so
/// it arms no churn back-off.
#[derive(Debug, thiserror::Error)]
#[error(
    "compaction abandoned: the graph was written during the rebuild — the live graph keeps \
     serving and a later persist retries (#9450)"
)]
pub(super) struct CompactAbandoned;

/// One compaction at a time across the daemon (#9450): each rebuild holds a
/// second copy of its graph on the heap until the swap, so a warm boot
/// healing every index at once would multiply the peak. The load heal keeps
/// the permit through its save and re-view, so that copy is released before
/// the next heal starts.
static HEAL_GATE: Semaphore = Semaphore::const_new(1);

/// Hold the daemon-wide heal gate, so a load repair stays queued (#14094).
/// The gate is process-global: call it only from an isolated child process.
#[cfg(test)]
pub(crate) async fn hold_heal_gate() -> tokio::sync::SemaphorePermit<'static> {
    HEAL_GATE.acquire().await.expect("the gate is never closed")
}

/// Churn that makes a compaction due for an index holding `live` vectors.
/// Test: `super::tests_9450::the_threshold_scales_with_live_keys`.
pub(super) fn compact_threshold(live: usize) -> u64 {
    (live as u64 / COMPACT_CHURN_DIVISOR).max(MIN_COMPACT_CHURN)
}

/// Churn counter and graph-heal generation for one store (#9450).
///
/// Invariant: `churn`, `heal_epoch` and `replaced` change only under the
/// store's `save_lock`, so `save` captures them at the same mutation boundary
/// as the graph and the key map.
#[derive(Debug)]
pub(crate) struct CompactState {
    churn: AtomicU64,
    heal_epoch: AtomicU32,
    /// After a failed (not abandoned) compaction, the churn count at which
    /// to try again; 0 = no back-off. In memory only.
    retry_at_churn: AtomicU64,
    /// Wall time of the last build that ran to completion, in ms; sets the
    /// `IfDue` write-quiet window. In memory only.
    last_build_ms: AtomicU64,
    /// Whole-graph replacements by an adopted snapshot ([`Self::restore`]),
    /// which bypass `mark_dirty`; part of `UsearchStore::graph_epoch`.
    replaced: AtomicU64,
    /// A [`UsearchStore::spawn_compact_once_quiet`] task is live (#9450), so
    /// a store has at most one. In memory only.
    quiet_retry: AtomicBool,
    /// #14095: the graph was started empty and its build has not been
    /// finished (`usearch_build_repair`). Persisted in the sidecar.
    build_open: AtomicBool,
    /// #14095: widening this build failed once; do not retry per batch. In
    /// memory only.
    pub(super) widen_failed: AtomicBool,
}

impl CompactState {
    /// A store built from scratch: every churn event is counted from birth,
    /// and the build is open until `finish_build` repairs it (#14095).
    pub(super) fn fresh() -> Self {
        Self {
            churn: AtomicU64::new(0),
            heal_epoch: AtomicU32::new(GRAPH_HEAL_EPOCH),
            retry_at_churn: AtomicU64::new(0),
            last_build_ms: AtomicU64::new(0),
            replaced: AtomicU64::new(0),
            quiet_retry: AtomicBool::new(false),
            build_open: AtomicBool::new(true),
            widen_failed: AtomicBool::new(false),
        }
    }

    /// Take the values a sidecar (or an adopted snapshot) recorded. The graph
    /// was just replaced, so an in-flight compaction must not swap (#9450).
    pub(super) fn restore(&self, churn: u64, heal_epoch: u32) {
        self.churn.store(churn, Ordering::Release);
        self.heal_epoch.store(heal_epoch, Ordering::Release);
        self.retry_at_churn.store(0, Ordering::Release);
        self.replaced.fetch_add(1, Ordering::AcqRel);
    }

    /// See the `build_open` field (#14095).
    pub(super) fn build_open(&self) -> bool {
        self.build_open.load(Ordering::Acquire)
    }

    pub(super) fn set_build_open(&self, open: bool) {
        self.build_open.store(open, Ordering::Release);
    }

    pub(super) fn set_heal_epoch(&self, epoch: u32) {
        self.heal_epoch.store(epoch, Ordering::Release);
    }

    /// [`Self::restore`] from a sidecar, with its build state (#14095).
    pub(super) fn restore_from(&self, key_map: &StoreKeyMap, heal_epoch: u32) {
        self.restore(key_map.churn, heal_epoch);
        self.set_build_open(key_map.build_open);
    }

    /// Count of whole-graph replacements; see `UsearchStore::graph_epoch`.
    pub(super) fn replacements(&self) -> u64 {
        self.replaced.load(Ordering::Acquire)
    }

    /// Count `n` removals or replacements.
    pub(super) fn record(&self, n: u64) {
        self.churn.fetch_add(n, Ordering::AcqRel);
    }

    pub(super) fn churn(&self) -> u64 {
        self.churn.load(Ordering::Acquire)
    }

    pub(super) fn heal_epoch(&self) -> u32 {
        self.heal_epoch.load(Ordering::Acquire)
    }
}

impl UsearchStore {
    /// Removals plus replacements since the graph was last rebuilt (#9450).
    pub fn churn_since_compact(&self) -> u64 {
        self.compact.churn()
    }

    /// The graph-heal generation of the live graph (#9450); test accessor.
    #[doc(hidden)]
    pub fn graph_heal_epoch(&self) -> u32 {
        self.compact.heal_epoch()
    }

    /// `true` when the graph is unhealed or churn has crossed
    /// [`compact_threshold`], and no back-off from a failed attempt is
    /// pending.
    /// Test: `super::compact_9450_tests::an_abandoned_load_heal_runs_once_writes_stop`.
    pub(super) async fn compaction_due(&self) -> bool {
        let live = self.index.read().await.size();
        let churn = self.compact.churn();
        // #9450: an unhealed graph stays due until a heal swaps. #14095: an
        // open build is repaired once, by `finish_build` or the load heal.
        let unhealed = self.compact.heal_epoch() < GRAPH_HEAL_EPOCH && !self.compact.build_open();
        (unhealed || churn >= compact_threshold(live))
            && churn >= self.compact.retry_at_churn.load(Ordering::Acquire)
    }

    /// How long writes must have been quiet before an `IfDue` compaction
    /// starts: the last completed build's duration, at least
    /// [`COMPACT_QUIET_FLOOR`] (#9450).
    pub(crate) fn compaction_quiet_window(&self) -> Duration {
        Duration::from_millis(self.compact.last_build_ms.load(Ordering::Acquire))
            .max(COMPACT_QUIET_FLOOR)
    }

    /// `true` when no write landed within [`Self::compaction_quiet_window`].
    fn writes_quiet(&self) -> bool {
        self.until_writes_quiet().is_zero()
    }

    /// Time left until writes count as quiet; zero once they do.
    fn until_writes_quiet(&self) -> Duration {
        self.write_clock
            .since_last_write()
            .map_or(Duration::ZERO, |since| {
                self.compaction_quiet_window().saturating_sub(since)
            })
    }

    /// An `IfDue` compaction should start: due, and writes are quiet.
    async fn if_due_ready(&self) -> bool {
        self.writes_quiet() && self.compaction_due().await
    }

    /// After a failed compaction, back off until churn grows by another
    /// threshold. An abandon is not a failure and arms nothing (#9450).
    async fn back_off_unless_abandoned(&self, e: &anyhow::Error) {
        if e.is::<CompactAbandoned>() {
            return;
        }
        let live = self.index.read().await.size();
        let retry = self.compact.churn().saturating_add(compact_threshold(live));
        self.compact.retry_at_churn.store(retry, Ordering::Release);
    }

    /// Rebuild the graph now (`Always`) or only when churn is due (`IfDue`).
    ///
    /// Why: see the module docs.
    /// What: `IfDue` returns `Ok(None)` unless the graph is due (unhealed, or
    /// churn past the threshold) and writes have been quiet for
    /// [`Self::compaction_quiet_window`], so a build does not start while
    /// writes are arriving and lose the race. Checked again once the
    /// daemon-wide heal gate is held, so a caller that queued behind a
    /// compaction does not rebuild a second time. Then
    /// [`Self::compact_with_fault`]. A failed `IfDue` attempt backs off until
    /// churn grows by another threshold, so a rebuild that cannot succeed is
    /// not retried on every persist; an abandoned one does not, so it runs
    /// again once writes stop. Writes nothing to disk.
    /// Test: `super::tests_9450::churn_past_the_threshold_compacts_at_the_next_persist`,
    /// `super::tests_9450::a_failed_compaction_keeps_the_churn_count_and_marker`,
    /// `super::compact_9450_tests::two_queued_compactions_rebuild_once`,
    /// `super::compact_9450_tests::an_abandoned_if_due_compaction_runs_once_writes_stop`.
    pub async fn compact_graph_now(&self, mode: CompactMode) -> Result<Option<CompactReport>> {
        self.compact_graph_with_fault(mode, no_fault()).await
    }

    /// [`Self::compact_graph_now`] with the build's fault hook, so a test can
    /// race a write against the real abandon arm (#9450).
    pub(super) async fn compact_graph_with_fault(
        &self,
        mode: CompactMode,
        fault: RebuildFault,
    ) -> Result<Option<CompactReport>> {
        if mode == CompactMode::IfDue && !self.if_due_ready().await {
            return Ok(None);
        }
        let _permit = HEAL_GATE
            .acquire()
            .await
            .map_err(|e| anyhow!("compaction gate closed: {e}"))?;
        // #9450: another caller may have compacted, or writes may have
        // arrived, while this one waited.
        if mode == CompactMode::IfDue && !self.if_due_ready().await {
            return Ok(None);
        }
        if mode == CompactMode::BuildEnd {
            return self.finish_build(fault).await;
        }
        match self.compact_with_fault(fault).await {
            Ok(report) => Ok(Some(report)),
            Err(e) => {
                if mode == CompactMode::IfDue {
                    self.back_off_unless_abandoned(&e).await;
                }
                Err(e)
            }
        }
    }

    /// The compaction itself, with a fault hook for crash-safety tests.
    ///
    /// Why (#9450): a build held under `save_lock` stalled every index
    /// writer for the whole rebuild (~9 s at 124K vectors), and searches
    /// queued behind those writers. The gate is now held twice, briefly.
    /// What: (1) under `save_lock`, copy every mapped vector out with the
    /// graph epoch and churn count (`snapshot_vectors`); (2) with no lock,
    /// build the new graph from the copy at the live precision and check it
    /// holds every key the copy held; (3) under `save_lock` again, swap only
    /// if neither the graph epoch nor the churn count moved. A write in
    /// between, a rebuild error or a failed check returns `Err` with the live
    /// graph, the churn count and the heal marker untouched. After a swap:
    /// the store is mutable and dirty, churn is zero, the marker is current.
    /// Test: `super::tests_9450::compaction_keeps_every_key`,
    /// `super::tests_9450::a_failed_rebuild_leaves_the_old_index_serving`,
    /// `super::compact_9450_tests::a_write_during_a_compaction_waits_only_for_the_copy`.
    pub(super) async fn compact_with_fault(&self, fault: RebuildFault) -> Result<CompactReport> {
        let started = Instant::now();
        let snapshot = {
            let _copy_gate = self.save_lock.lock().await;
            self.refuse_if_closed("compact")?;
            self.snapshot_vectors().await?
        };
        let (base_epoch, base_churn) = (snapshot.epoch, snapshot.churn);
        let (mapped, vectors_before) = (snapshot.mapped(), snapshot.vectors_before);
        let label = VectorQuant::from_scalar_kind(snapshot.kind)
            .map_or("the live precision", |q| q.label())
            .to_string();

        // #11891: the snapshot path names the index in the re-link warnings.
        let path = self.snapshot_path_label().await;
        let (rebuilt, counts) = build_from_snapshot(snapshot, label, path, fault).await?;
        let missing = counts.missing;
        // #9450: the next `IfDue` waits at least this long for quiet writes.
        let built_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.compact
            .last_build_ms
            .store(built_ms, Ordering::Release);
        let vectors_after = rebuilt.size();
        // #9450 postcondition: every mapped key the old graph returned is in
        // the new one. A failed add aborts the build, so a mismatch means a
        // key was silently lost — refuse the swap.
        if vectors_after + missing != mapped {
            return Err(anyhow!(
                "compaction rebuilt {vectors_after} vectors for {mapped} mapped keys \
                 ({missing} unreadable) — refusing to swap (#9450)"
            ));
        }
        let swap_gate = self.save_lock.lock().await;
        self.refuse_if_closed("compact")?;
        // #9450: a write since the copy is not in `rebuilt`; swapping would
        // lose it. Abandon; the next quiet `IfDue` compaction retries.
        if self.graph_epoch() != base_epoch || self.compact.churn() != base_churn {
            return Err(CompactAbandoned.into());
        }
        let replaced = {
            let mut index = self.index.write().await;
            let old = std::mem::replace(&mut *index, rebuilt);
            // #6826: the flags that describe the swap move under the same lock.
            self.is_view.store(false, Ordering::Release);
            self.mark_dirty();
            old
        };
        // Graph entries no chunk id maps to are unreachable and are not
        // rebuilt; credit them so `save`'s #1717 shrink guard reads the drop
        // as explained.
        let unmapped = vectors_before.saturating_sub(vectors_after) as u64;
        self.removed_since_save
            .fetch_add(unmapped, Ordering::AcqRel);
        self.compact.churn.fetch_sub(base_churn, Ordering::AcqRel);
        // #14095: a graph with stranded keys is not healed. As an open build
        // it is repaired in place at the next load, not rebuilt.
        if counts.stranded == 0 {
            self.compact.set_heal_epoch(GRAPH_HEAL_EPOCH);
        } else {
            self.compact.set_heal_epoch(0);
            self.compact.set_build_open(true);
        }
        self.compact.retry_at_churn.store(0, Ordering::Release);
        drop(swap_gate);
        // Free the old graph off the runtime and outside every store lock.
        let _ = tokio::task::spawn_blocking(move || drop(replaced)).await;

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            "usearch: compacted HNSW graph ({vectors_before} → {vectors_after} vectors, \
             {base_churn} churn cleared, {missing} unreadable, {elapsed_ms} ms) (#9450)"
        );
        Ok(CompactReport {
            vectors_before,
            vectors_after,
            churn_cleared: base_churn,
            missing,
            stranded: counts.stranded,
            elapsed_ms,
        })
    }

    /// One compaction for a snapshot that predates #9450, or whose recorded
    /// churn is already due; then save, and return to the mmap view.
    ///
    /// Why: a snapshot written before the churn counter existed may already
    /// hold stranded vectors, and its count of past churn is unknown.
    /// What: no-op (`Ok(None)`) when the heal marker is current and churn is
    /// below the threshold, when no snapshot path is recorded, or when
    /// `reindexing()` reports a staged reindex. Otherwise, one store at a
    /// time across the daemon: compact, `save` to the recorded path (which
    /// stamps the marker into the sidecar), and re-view the snapshot unless
    /// `TRUSTY_HNSW_MMAP_SERVE` asked for heap serving. A reindex that starts
    /// during the compaction skips the save: its own staged checkpoints carry
    /// the rebuilt graph and marker, and the live snapshot stays the
    /// pre-reindex one an abort restores (#3975). A failed compaction or
    /// save leaves the marker unset, so the graph stays due: the next quiet
    /// `IfDue` compaction heals it, or the next load. A failed (not
    /// abandoned) compaction arms the churn back-off, as an `IfDue` one does.
    /// Test: `super::tests_9450::the_load_heal_runs_once`,
    /// `super::tests_9450::the_load_heal_never_saves_during_a_reindex`,
    /// `super::compact_9450_tests::an_abandoned_load_heal_runs_once_writes_stop`.
    pub async fn heal_on_load(
        &self,
        reindexing: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<CompactReport>> {
        self.heal_on_load_with_fault(reindexing, no_fault()).await
    }

    /// [`Self::heal_on_load`] with the build's fault hook (#9450 tests).
    pub(super) async fn heal_on_load_with_fault(
        &self,
        reindexing: &(dyn Fn() -> bool + Sync),
        fault: RebuildFault,
    ) -> Result<Option<CompactReport>> {
        // #9450: `compaction_due` covers the unhealed graph too.
        if !self.compaction_due().await && !self.compact.build_repair_due() {
            return Ok(None);
        }
        let _permit = HEAL_GATE
            .acquire()
            .await
            .map_err(|e| anyhow!("compaction gate closed: {e}"))?;
        // Re-check: another trigger may have compacted while this one waited.
        let rebuild = self.compaction_due().await;
        if !(rebuild || self.compact.build_repair_due()) || reindexing() {
            return Ok(None);
        }
        let Some(path) = self.hnsw_path.read().await.clone() else {
            return Ok(None);
        };
        // #14095: a build whose repair is due needs no second graph. It stays
        // open: a resumed embed pass may still be filling it.
        let healed = if rebuild {
            self.compact_with_fault(fault).await
        } else {
            self.repair_in_place(fault).await
        };
        let report = match healed {
            Ok(report) => report,
            Err(e) => {
                self.back_off_unless_abandoned(&e).await;
                return Err(e);
            }
        };
        if reindexing() {
            return Ok(Some(report));
        }
        self.save(&path).await?;
        if !MmapServeMode::from_env().promote_on_load() {
            self.try_demote_to_view().await?;
        }
        Ok(Some(report))
    }

    /// Compact once writes go quiet (#9450).
    ///
    /// Why: the incremental persister runs milliseconds after a commit, so
    /// its `IfDue` compaction always finds writes unquiet. With the idle
    /// write-cooldown persist switched off, nothing else compacted until a
    /// restart.
    /// What: while the store is open and the graph is due, sleeps until
    /// writes have been quiet for [`Self::compaction_quiet_window`] and no
    /// staged reindex runs, then runs an `IfDue` compaction. A write that
    /// lands first, or abandons the build, starts the wait again. Returns
    /// the compaction's result, or `Ok(None)` once nothing is due. Writes
    /// nothing to disk.
    /// Test: `crate::core::indexer::tests::persist_compact_9450::a_commit_spawned_persist_compacts_once_writes_stop_with_the_idle_persist_off`.
    async fn compact_once_quiet(
        &self,
        reindexing: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<CompactReport>> {
        while !self.closed.load(Ordering::Acquire) && self.compaction_due().await {
            let wait = self.until_writes_quiet();
            if reindexing() {
                tokio::time::sleep(self.compaction_quiet_window()).await;
            } else if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            } else {
                match self.compact_graph_now(CompactMode::IfDue).await {
                    Ok(None) => {}
                    Err(e) if e.is::<CompactAbandoned>() => {}
                    done => return done,
                }
            }
        }
        Ok(None)
    }

    /// Run [`Self::compact_once_quiet`] in the background, unless this store
    /// already has such a task (#9450). The incremental persister calls it
    /// when its own `IfDue` compaction did not run.
    pub fn spawn_compact_once_quiet(self: Arc<Self>, index_id: String, reindexing: ReindexProbe) {
        if self.compact.quiet_retry.swap(true, Ordering::AcqRel) {
            return;
        }
        tokio::spawn(async move {
            match self.compact_once_quiet(&*reindexing).await {
                Ok(Some(r)) => tracing::info!(
                    "quiet compaction: compacted '{index_id}' ({} vectors, {} ms) (#9450)",
                    r.vectors_after,
                    r.elapsed_ms
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    "quiet compaction: could not compact '{index_id}' ({e:#}) — the old \
                     graph keeps serving (#9450)"
                ),
            }
            self.compact.quiet_retry.store(false, Ordering::Release);
        });
    }

    /// Run [`Self::heal_on_load`] in the background for a freshly loaded
    /// store, logging the outcome (#9450). Warm boot does not wait on it.
    pub fn spawn_heal_on_load(self: Arc<Self>, index_id: String, reindexing: ReindexProbe) {
        tokio::spawn(async move {
            match self.heal_on_load(&*reindexing).await {
                Ok(Some(r)) => tracing::info!(
                    "load heal: repaired '{index_id}' ({} vectors, {} ms) (#9450)",
                    r.vectors_after,
                    r.elapsed_ms
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    "load heal: could not compact '{index_id}' ({e:#}) — the old graph keeps \
                     serving and the next load retries (#9450)"
                ),
            }
        });
    }
}

/// Length and inode of the graph file at `path`, or `None` when it cannot be
/// read (#9450). A rename keeps both; a different file almost never matches.
pub(super) fn graph_stamp(path: &Path) -> Option<GraphStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let ino = 0;
    Some(GraphStamp {
        len: meta.len(),
        ino,
    })
}

/// The heal marker `key_map` records, if it describes the graph at `path`.
///
/// Why (#9450): `save` publishes the sidecar before the binary, so a crash
/// between the two renames leaves a sidecar saying "healed" beside the old,
/// unhealed graph, and the heal would never run again.
/// What: the recorded marker when the sidecar's [`GraphStamp`] matches the
/// file now at `path`; 0 (heal again) when it does not or none was recorded.
/// A copied index (new inode) heals once more, which is the safe direction.
/// Test: `super::compact_9450_tests::a_crash_between_the_renames_heals_again`.
pub(super) fn verified_heal_epoch(path: &Path, key_map: &StoreKeyMap) -> u32 {
    if key_map.heal_epoch == 0 {
        return 0;
    }
    if key_map.graph.is_some() && key_map.graph == graph_stamp(path) {
        return key_map.heal_epoch;
    }
    tracing::info!(
        "usearch: the heal marker in the sidecar of {} does not describe that graph file — \
         it will be compacted again (#9450)",
        path.display()
    );
    0
}
