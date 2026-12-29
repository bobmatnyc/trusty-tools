//! The deferred-embed pass driver: one wave at a time, with checkpoints (#10294).
//!
//! Why: the pass cloned every owed chunk, held every vector, and committed
//! once at the end. On an 800K-chunk corpus that hit a 15 GB memory cap at 62%
//! of embedding and lost every vector; a search during the pass saw none.
//! What: [`run_deferred_embed`] loads, embeds and commits one wave at a time,
//! so each wave is in the store before the next starts, and writes the vector
//! snapshot on a chunk/time cadence and on every exit. A checkpoint that still
//! fails after [`CHECKPOINT_ATTEMPTS`], or is refused, fails the pass (#14094).
//! Test: `a_finished_wave_is_searchable_and_on_disk_before_the_next_wave_starts`,
//! `a_failed_checkpoint_fails_the_pass_instead_of_settling_ready`.

use std::future::Future;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::core::store::{CompactMode, VectorStore};

use super::super::persist_hnsw::checkpoint_hnsw_target_checked;
use super::super::{embed_batch_size, CodeIndexer};
use super::embed::resolve_embed_inflight;
use super::EmbedCatchUp;

/// Default for `TRUSTY_EMBED_CHECKPOINT_CHUNKS`: embedded chunks between
/// two vector snapshots. A snapshot rewrites the whole index, so a per-wave
/// snapshot of an 800K-chunk index would write ~1.2 GB per wave.
const DEFAULT_CHECKPOINT_CHUNKS: usize = 16_384;

/// Default for `TRUSTY_EMBED_CHECKPOINT_SECS`: the longest gap between two
/// vector snapshots while a pass commits waves.
const DEFAULT_CHECKPOINT_SECS: u64 = 120;

/// Attempts at one checkpoint before the pass fails.
const CHECKPOINT_ATTEMPTS: u32 = 3;

/// When the pass writes a vector snapshot.
///
/// Why: a kill loses at most the waves since the last snapshot; a snapshot
/// costs a full index write. The cadence bounds both.
/// What: `TRUSTY_EMBED_CHECKPOINT_CHUNKS` (default 16 384) and
/// `TRUSTY_EMBED_CHECKPOINT_SECS` (default 120), each a positive integer; any
/// other value logs a WARN and uses the default. Each checkpoint holds the
/// index write lock for the whole save, so queries stall for that time.
/// Test: `checkpoint_cadence_fires_at_either_threshold`.
pub(super) struct Cadence {
    chunks: usize,
    every: Duration,
    since: usize,
    last: Instant,
}

impl Cadence {
    pub(super) fn from_env() -> Self {
        fn positive<T: std::str::FromStr + PartialOrd + Default>(key: &str) -> Option<T> {
            let v = std::env::var(key).ok()?;
            let n = v.parse::<T>().ok().filter(|n| *n > T::default());
            if n.is_none() {
                tracing::warn!("{key}={v:?} is not a positive integer; using the default");
            }
            n
        }
        Self::new(
            positive("TRUSTY_EMBED_CHECKPOINT_CHUNKS").unwrap_or(DEFAULT_CHECKPOINT_CHUNKS),
            Duration::from_secs(
                positive("TRUSTY_EMBED_CHECKPOINT_SECS").unwrap_or(DEFAULT_CHECKPOINT_SECS),
            ),
        )
    }

    fn new(chunks: usize, every: Duration) -> Self {
        Self {
            chunks,
            every,
            since: 0,
            last: Instant::now(),
        }
    }

    /// Count `n` committed chunks; `true` when a snapshot is due.
    pub(super) fn record(&mut self, n: usize) -> bool {
        self.since += n;
        self.since >= self.chunks || self.last.elapsed() >= self.every
    }

    pub(super) fn reset(&mut self) {
        self.since = 0;
        self.last = Instant::now();
    }
}

/// What a checkpoint left on disk (#14269, #14094).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Snapshot {
    /// The live snapshot holds the store.
    Live,
    /// The store holds vectors and refused to write the live snapshot.
    Refused,
    /// A staging target, or nothing to save.
    NotLive,
}

/// Embed every owed chunk, one wave at a time (#10294).
///
/// Why: see the module docs. `access` hands out the indexer for each phase so
/// a caller holding it behind a `RwLock` takes the read guard per phase and
/// never across embedding (#8600).
/// What: plans the owed ids, then per wave: load the chunks, embed with no
/// guard, commit, and snapshot when the cadence is due. Stops at a pause,
/// drain, stall or error. Every exit after a commit writes a snapshot; a
/// snapshot that fails [`CHECKPOINT_ATTEMPTS`] times is the pass's error, and
/// on an error exit it is attached to the first error. That final snapshot
/// first compacts a churned graph, as the forced persist it replaced did
/// (#9450). A pass that commits nothing still writes it when an earlier pass
/// left its vectors unsaved (#14094). A refused final live save is the pass's
/// error too, unless the pass is paused: it then still owes work and its next
/// run saves. A refusal between waves is not final, since the store still
/// grows. `embedded` and `rejected` sum the waves;
/// `total` is the corpus size.
/// Test: `a_finished_wave_is_searchable_and_on_disk_before_the_next_wave_starts`,
/// `a_failed_checkpoint_fails_the_pass_instead_of_settling_ready`,
/// `a_paused_pass_owes_work_and_a_resumed_one_embeds_only_the_gap`,
/// `a_stalled_wave_commits_the_waves_before_it`,
/// `a_tripped_coreml_batch_size_holds_for_the_rest_of_the_pass`,
/// `a_finished_pass_compacts_a_churned_graph`,
/// `a_resume_never_settles_vectors_that_were_not_saved`,
/// `a_resume_never_settles_a_repaired_graph_that_was_not_saved`,
/// `a_refused_final_save_fails_the_pass_and_keeps_the_marker`.
pub(crate) async fn run_deferred_embed<F, Fut, G>(
    access: F,
    progress_tx: Option<&tokio::sync::mpsc::UnboundedSender<(usize, u64)>>,
    pause: Option<&crate::core::embed_pause::EmbeddingPause>,
) -> Result<EmbedCatchUp>
where
    F: Fn() -> Fut,
    Fut: Future<Output = G>,
    G: Deref<Target = CodeIndexer>,
{
    // #12064: an unreadable corpus id set fails the pass; it never settles ready.
    let mut pass = access().await.plan_deferred_pass().await?;
    let mut out = EmbedCatchUp::finished(0, pass.total);
    let wave = resolve_embed_inflight() * embed_batch_size();
    let mut cadence = Cadence::from_env();
    let mut committed_any = false;
    // #10294: one state for the pass, so the CoreML tripwire and the
    // truncation tally outlast a wave.
    let mut state = None;
    let ended: Result<()> = async {
        loop {
            let Some(plan) = access().await.plan_deferred_group(&mut pass, wave).await? else {
                return Ok(());
            };
            let state = state.get_or_insert_with(|| plan.embed_state());
            let run = plan.embed(progress_tx, pause, state).await?;
            committed_any = true;
            let n = {
                let indexer = access().await;
                // #14094: set first, so a commit that fails half-way still owes a save.
                indexer
                    .persist_state
                    .embed_unsaved
                    .store(true, Ordering::Release);
                let wave_out = indexer.commit_deferred_embed(plan, run).await?;
                out.embedded += wave_out.embedded;
                out.rejected.extend(wave_out.rejected);
                out.paused = wave_out.paused;
                wave_out.total
            };
            if out.paused {
                return Ok(());
            }
            // #10294: a due snapshot is written before the next wave starts.
            if cadence.record(n) {
                checkpoint_pass(&access, false).await?;
                cadence.reset();
            }
        }
    }
    .await;
    if let Some(state) = &state {
        state.finish();
    }
    // #14095: a pass that owes nothing more completes a full build. That holds
    // for a pass with nothing to embed too: a restart may have come between
    // the last wave and the repair.
    let repaired = ended.is_ok() && !out.paused && finish_vector_build(&access).await;
    if repaired {
        // #14094: a repaired graph is unsaved until a live save holds it.
        let indexer = access().await;
        let unsaved = &indexer.persist_state.embed_unsaved;
        unsaved.store(true, Ordering::Release);
    }
    // #14094: an earlier pass may have committed vectors it could not save.
    if !committed_any && !repaired && !access().await.embed_unsaved() {
        return ended.map(|()| out);
    }
    // #10294: every exit after a commit makes the committed waves durable.
    let saved = match checkpoint_pass(&access, true).await {
        // #14094: Ready over vectors no snapshot holds would lose them.
        Ok(Snapshot::Refused) if !out.paused => Err(anyhow::anyhow!(
            "the vector store refused to replace the live snapshot, so the embedded vectors \
             are only in memory (#14094)"
        )),
        saved => saved.map(|_| ()),
    };
    match (ended, saved) {
        (Ok(()), Ok(())) => Ok(out),
        (Ok(()), Err(save)) => Err(save),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(save)) => Err(e.context(format!("and the final checkpoint failed: {save:#}"))),
    }
}

/// [`checkpoint`] for the embed pass: clears `embed_unsaved` once the vectors
/// are in the live snapshot (#14094).
///
/// Why: only the pass may clear it. The per-index permit runs one pass at a
/// time, so nothing it committed can be newer than its own save. A rescan's
/// save (#14269) can end just before a wave commits, and would clear the flag
/// over that wave.
/// What: a refused save, a staging target and nothing to save keep the flag.
/// Test: `only_a_live_save_clears_the_unsaved_flag`,
/// `only_the_pass_checkpoint_clears_the_unsaved_flag`.
async fn checkpoint_pass<F, Fut, G>(access: &F, compact: bool) -> Result<Snapshot>
where
    F: Fn() -> Fut,
    Fut: Future<Output = G>,
    G: Deref<Target = CodeIndexer>,
{
    let snapshot = write_snapshot(access, compact).await?;
    if snapshot == Snapshot::Live {
        let indexer = access().await;
        let unsaved = &indexer.persist_state.embed_unsaved;
        unsaved.store(false, Ordering::Release);
    }
    Ok(snapshot)
}

/// [`write_snapshot`] as `true` only when the LIVE snapshot now holds the
/// store, not on a refused save or a staging target (#14269).
///
/// It never clears `embed_unsaved`: a rescan's checkpoint may run beside a
/// pass; see [`checkpoint_pass`].
/// Test: `a_refused_snapshot_save_stores_no_hash`,
/// `only_the_pass_checkpoint_clears_the_unsaved_flag`.
pub(super) async fn checkpoint<F, Fut, G>(access: &F, compact: bool) -> Result<bool>
where
    F: Fn() -> Fut,
    Fut: Future<Output = G>,
    G: Deref<Target = CodeIndexer>,
{
    let snapshot = write_snapshot(access, compact).await?;
    Ok(snapshot == Snapshot::Live)
}

/// End the wired store's full build, if one is open (#14095).
///
/// Why: a graph filled from empty holds keys no search reaches until its
/// end-of-build repair runs.
/// What: `CompactMode::BuildEnd` with no indexer guard held, so queued writers
/// and searches are not blocked for the repair. Returns whether the store
/// changed and must be saved. A failure logs a WARN and returns `false`: the
/// snapshot still says the repair is due, and the next load runs it.
/// Test: `crate::service::reindex::defer_embed::tests_10294::a_finished_pass_repairs_the_graph_and_saves_it`.
pub(crate) async fn finish_vector_build<F, Fut, G>(access: &F) -> bool
where
    F: Fn() -> Fut,
    Fut: Future<Output = G>,
    G: Deref<Target = CodeIndexer>,
{
    let (store, index_id) = {
        let indexer = access().await;
        let Some(store) = indexer.store.clone() else {
            return false;
        };
        if indexer.is_write_quarantined() {
            return false;
        }
        (store, indexer.index_id.clone())
    };
    match store.compact_graph(CompactMode::BuildEnd).await {
        Ok(report) => report.is_some(),
        Err(e) => {
            tracing::warn!(
                "build end: could not repair the vector graph of '{index_id}' ({e:#}) — the \
                 next load retries (#14095)"
            );
            false
        }
    }
}

/// Write the vector snapshot now, retrying up to [`CHECKPOINT_ATTEMPTS`] times.
///
/// Why: the background persist only logs a failed save; a pass that kept
/// embedding past one reported vectors durable that were not (#10294).
/// What: resolves the store and target under a short guard, then saves with
/// no guard held, so a long save does not block a queued writer (#8600).
/// Nothing to save (no store, no resolvable path, a store that was empty when
/// its save was refused) is `NotLive`; an indexer that refuses durable writes
/// (a quarantined one) is an `Err` (#14094). Each attempt that fails waits
/// 250 ms × attempt before the next.
/// `compact` first runs the `IfDue` compaction the incremental persist runs
/// outside a reindex, or starts it for when writes go quiet (#9450).
/// Test: `a_failed_checkpoint_fails_the_pass_instead_of_settling_ready`,
/// `a_finished_pass_compacts_a_churned_graph`.
async fn write_snapshot<F, Fut, G>(access: &F, compact: bool) -> Result<Snapshot>
where
    F: Fn() -> Fut,
    Fut: Future<Output = G>,
    G: Deref<Target = CodeIndexer>,
{
    let (store, path, quiet, live) = {
        let indexer = access().await;
        // Read before the target is resolved, so a flag that flips between the
        // two never calls a staging save live.
        let staged = indexer.is_reindex_staging();
        let Some((store, path)) = indexer.vector_checkpoint_target()? else {
            return Ok(Snapshot::NotLive);
        };
        let reindexing = indexer.is_reindex_staging();
        let quiet = (compact && !reindexing)
            .then(|| (indexer.index_id.clone(), indexer.reindex_staging_probe()));
        (store, path, quiet, !staged && !reindexing)
    };
    if let Some((index_id, probe)) = quiet {
        compact_if_due(&store, index_id, probe).await;
    }
    // Read before the save: a refused empty store may adopt the disk snapshot.
    let held = store.len().await.map_or(true, |n| n > 0);
    let mut attempt = 1;
    loop {
        match store.save_to_checked(&path).await {
            Ok(true) if live => return Ok(Snapshot::Live),
            Ok(false) if live && held => return Ok(Snapshot::Refused),
            Ok(_) => return Ok(Snapshot::NotLive),
            Err(e) if attempt >= CHECKPOINT_ATTEMPTS => {
                return Err(e).with_context(|| {
                    format!(
                        "checkpoint the embedded vectors to {} failed {CHECKPOINT_ATTEMPTS} times",
                        path.display()
                    )
                });
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    attempt,
                    "embed pass checkpoint failed, retrying: {e:#}"
                );
                tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt))).await;
                attempt += 1;
            }
        }
    }
}

/// Compact `store` if its churn is due, else once writes go quiet (#9450).
///
/// Why: the forced persist this pass used to end with did this; without it a
/// pass's churn waited for an unrelated persist (#10294).
/// What: the same `IfDue` step as `CodeIndexer::spawn_incremental_persist`. A
/// failed compaction logs a WARN; the save goes ahead either way.
/// Test: `a_finished_pass_compacts_a_churned_graph`.
async fn compact_if_due(
    store: &Arc<dyn VectorStore>,
    index_id: String,
    probe: crate::core::store::ReindexProbe,
) {
    let compacted = match store.compact_graph(CompactMode::IfDue).await {
        Ok(report) => report.is_some(),
        Err(e) => {
            tracing::warn!(
                "embed pass: compaction for '{index_id}' failed ({e:#}) — saving the \
                 current graph (#9450)"
            );
            false
        }
    };
    if !compacted {
        Arc::clone(store).spawn_compact_once_quiet(index_id, probe);
    }
}

impl CodeIndexer {
    /// Whether an embed pass committed vectors no checkpoint has saved (#14094).
    ///
    /// Test: `a_resume_never_settles_vectors_that_were_not_saved`.
    pub(crate) fn embed_unsaved(&self) -> bool {
        self.persist_state.embed_unsaved.load(Ordering::Acquire)
    }

    /// The store and path an embed-pass checkpoint writes (#10294).
    ///
    /// Why/What: the target the background persist picks
    /// (`checkpoint_hnsw_target_checked`), staging during a reindex. `None`
    /// with no store or no resolvable path; `Err` when the path is refused, or
    /// when this indexer refuses the write: deleted, quarantined, or its corpus
    /// was detached by a park (#14094).
    /// Test: `a_failed_checkpoint_fails_the_pass_instead_of_settling_ready`,
    /// `a_refused_checkpoint_fails_the_pass_and_keeps_the_marker`.
    fn vector_checkpoint_target(&self) -> Result<Option<(Arc<dyn VectorStore>, PathBuf)>> {
        let Some(store) = self.store.clone() else {
            return Ok(None);
        };
        if self.refuse_durable_write("deferred_embed_checkpoint", &self.index_id) {
            // #14094: these vectors are lost with this indexer, so a refusal is
            // not "nothing to save"; reading it as that settled the stage Ready.
            anyhow::bail!(
                "the embedded vectors of '{}' were not saved: this indexer refuses durable \
                 writes (the index was deleted, quarantined or unloaded) (#14094)",
                self.index_id
            );
        }
        let reindexing = self.persist_state.reindexing.load(Ordering::Acquire);
        let target = checkpoint_hnsw_target_checked(
            self.storage_layout,
            &self.index_id,
            &self.root_path,
            reindexing,
        )?;
        Ok(target.map(|path| (store, path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cadence fires on the chunk count, and on elapsed time alone.
    /// Test: this IS the test.
    #[test]
    fn checkpoint_cadence_fires_at_either_threshold() {
        let mut by_count = Cadence::new(10, Duration::from_secs(3600));
        assert!(!by_count.record(9));
        assert!(by_count.record(1));
        by_count.reset();
        assert!(!by_count.record(9), "a reset starts the count again");

        let mut by_time = Cadence::new(usize::MAX, Duration::ZERO);
        assert!(by_time.record(0));
    }

    /// A rescan calls [`checkpoint`] and may run beside a pass, so its live
    /// save leaves `embed_unsaved` set; the pass's own save clears it (#14094).
    /// Test: this IS the test.
    #[tokio::test]
    async fn only_the_pass_checkpoint_clears_the_unsaved_flag() {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(root.path().join(".trusty-search")).expect("mkdir");
        let store = crate::core::store::UsearchStore::new(8).expect("store");
        store.upsert("a:1:1", vec![1.0; 8]).await.expect("upsert");
        let mut indexer = CodeIndexer::new("pass-flag-14094", root.path())
            .with_storage_layout(crate::service::storage_layout::StorageLayout::Colocated);
        indexer.set_store(Arc::new(store));
        let flag = &indexer.persist_state.embed_unsaved;
        flag.store(true, Ordering::Release);
        let access = || std::future::ready(&indexer);

        assert!(checkpoint(&access, false).await.expect("save"), "live save");
        assert!(indexer.embed_unsaved(), "a rescan's save cleared the flag");
        checkpoint_pass(&access, false).await.expect("save");
        assert!(!indexer.embed_unsaved(), "the pass's live save clears it");
    }
}
