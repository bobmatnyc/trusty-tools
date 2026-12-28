//! The phases of a deferred-embed catch-up pass (#8600, #10294).
//!
//! Why: the pass used to run under one indexer read guard from snapshot to
//! commit. Embedding can take minutes to hours, and tokio's `RwLock` is fair: a
//! writer queued behind that guard blocked every later reader, so
//! `GET /indexes/{id}/status` hung for the rest of the pass. #10294: it also
//! cloned every owed chunk up front and committed every vector once at the
//! end, so a large corpus held the whole pass in memory and a kill lost it.
//! What: [`CodeIndexer::plan_deferred_pass`] records the owed chunk ids;
//! [`CodeIndexer::plan_deferred_group`] loads one wave of them under the
//! guard; [`DeferredEmbedPlan::embed`] runs with no guard;
//! [`CodeIndexer::commit_deferred_embed`] commits the embedded prefix under a
//! fresh guard. `super::deferred_stream` drives the loop and its checkpoints.
//! Test: `status_answers_during_an_embed_pass_with_a_writer_queued`, plus the
//! #6524 pause tests through `embed_deferred_chunks_gated`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::sync::RwLockReadGuard;

use crate::core::chunker::RawChunk;

use super::super::CodeIndexer;
use super::embed::{EmbedContext, EmbedPassState, EmbedRun};
use super::EmbedCatchUp;

/// How long a deferred-embed commit waits for an evicted chunk map to
/// rehydrate (#8761).
///
/// Why: the commit runs in the background, so the ~27 s interactive query
/// budget does not apply, and giving up throws the embed pass away. The
/// slowest measured scan is 40 s for 315K chunks on NFS (`idle_evict`); at
/// that rate the largest corpus `TRUSTY_MAX_CHUNKS` allows (800K) takes about
/// 100 s. 300 s is three times that. The wait stays bounded because the
/// commit holds the background permit, this index's permit and its indexer
/// read guard, so a scan that never commits must not hold them forever.
const BACKGROUND_REHYDRATE_CEILING: Duration = Duration::from_secs(300);

/// The chunk ids one catch-up pass owes, read under the indexer lock (#10294).
///
/// Why: the pass used to clone every owed chunk for its whole run. Ids are a
/// small fraction of that, and each wave loads its own chunks.
/// What: `owed` is sorted, so a resumed pass works in the same order; `next`
/// is the first id no group has taken yet. `owed` is empty when the corpus is
/// empty, the index has no embedder or store, or every chunk has a vector.
/// Test: `a_paused_pass_owes_work_and_a_resumed_one_embeds_only_the_gap`.
pub(crate) struct DeferredEmbedPass {
    owed: Vec<String>,
    next: usize,
    pub(crate) total: usize,
    embed: EmbedContext,
}

/// The chunks of one wave of a catch-up pass, loaded under the indexer lock.
///
/// Why/What: see the module docs. Holds at most one wave of chunks (#10294).
/// Test: `status_answers_during_an_embed_pass_with_a_writer_queued`.
pub(crate) struct DeferredEmbedPlan {
    to_embed: Vec<RawChunk>,
    /// Embed-only headers, 1:1 with `to_embed`; an empty one means none (#10504).
    headers: Option<Vec<String>>,
    /// #12064: ids read from redb because the chunk map lacked them; the
    /// commit confirms these against their rows, not the map.
    from_corpus: HashSet<String>,
    embed: EmbedContext,
}

/// Vector coverage of the corpus, read by chunk id (#8884).
///
/// Why/What: see [`CodeIndexer::vector_coverage`].
/// Test: `a_rejected_embedding_is_reported_and_does_not_fail_the_stage`,
/// `an_unreadable_store_does_not_let_a_pass_settle_ready`.
#[derive(Debug)]
pub(crate) enum VectorCoverage {
    /// No embedder or no store is wired: the index is vectorless by design.
    NotApplicable,
    /// Coverage cannot be measured; the text says which read failed.
    Unreadable(String),
    /// The corpus ids the store holds no vector for, out of `chunks`.
    Measured { chunks: usize, missing: Vec<String> },
}

impl DeferredEmbedPlan {
    /// Embed the owed chunks. Holds no indexer lock (#8600).
    ///
    /// What: the embeddings are 1:1 with the owed chunks; a pause, drain or
    /// no-progress abort leaves the tail `None` (#6524). #8600: an abort is
    /// carried in [`EmbedRun::stalled`], not an `Err`, so the completed waves
    /// before it still reach [`CodeIndexer::commit_deferred_embed`]. #10294:
    /// `state` is the pass's, so the CoreML tripwire outlasts the wave.
    /// Test: `a_drain_abandons_an_in_flight_embed_wave_and_releases_the_corpus`,
    /// `a_stalled_wave_commits_the_waves_before_it`,
    /// `a_tripped_coreml_batch_size_holds_for_the_rest_of_the_pass`.
    pub(crate) async fn embed(
        &self,
        progress_tx: Option<&tokio::sync::mpsc::UnboundedSender<(usize, u64)>>,
        pause: Option<&crate::core::embed_pause::EmbeddingPause>,
        state: &mut EmbedPassState,
    ) -> Result<EmbedRun> {
        if self.to_embed.is_empty() {
            return Ok(EmbedRun {
                embeddings: Vec::new(),
                stalled: None,
            });
        }
        self.embed
            .embed_chunks_in_pass(
                &self.to_embed,
                progress_tx,
                pause,
                state,
                self.headers.as_deref(),
            )
            .await
    }

    /// A fresh embed state for a pass whose waves include this one (#10294).
    /// Test: `a_tripped_coreml_batch_size_holds_for_the_rest_of_the_pass`.
    pub(crate) fn embed_state(&self) -> EmbedPassState {
        self.embed.pass_state()
    }
}

impl CodeIndexer {
    /// Record the chunk ids the vector store does not have yet (#8600, #10294).
    ///
    /// Why: issue #2984 Phase 1 HIGH finding 3 — catch-up is incremental, so
    /// chunks that already carry a vector are skipped (`contains_many`).
    /// #10294: only ids are kept, so the plan is not a second copy of the corpus.
    /// What: the read-only first phase; see [`DeferredEmbedPass`]. #12064: the
    /// ids are the durable corpus keys, the set the settle measures; errors
    /// when they cannot be read.
    /// Test: `a_paused_pass_owes_work_and_a_resumed_one_embeds_only_the_gap`,
    /// `a_corpus_row_missing_from_the_chunk_map_gets_a_vector_12064`.
    pub(crate) async fn plan_deferred_pass(&self) -> Result<DeferredEmbedPass> {
        // #12064: plan from the corpus, not the chunk map.
        let ids = self.deferred_candidate_ids().await?;
        let total = ids.len();
        let embed = self.embed_context().await;
        let mut owed: Vec<String> = match (&self.store, self.embedder.is_some()) {
            (Some(store), true) if total > 0 => {
                let already_embedded = store.contains_many(&ids).await;
                ids.into_iter()
                    .zip(already_embedded)
                    .filter_map(|(id, embedded)| (!embedded).then_some(id))
                    .collect()
            }
            _ => Vec::new(),
        };
        owed.sort_unstable();
        Ok(DeferredEmbedPass {
            owed,
            next: 0,
            total,
            embed,
        })
    }

    /// Load the next `wave` owed chunks of `pass` (#10294).
    ///
    /// Why: one wave of chunks in memory at a time, not the corpus.
    /// What: takes ids from `pass` until `wave` chunks are loaded or the ids
    /// run out, cloning each chunk from the map once it is a view of the whole
    /// corpus. #12064: an id the map lacks is read from redb with the rest of
    /// the wave's absent ids; one redb no longer holds is skipped. `None` when
    /// no id is left. Errors when the map cannot be read within
    /// [`BACKGROUND_REHYDRATE_CEILING`] or the absent rows cannot be read.
    /// #10504: also builds the wave's embed headers (see [`CodeIndexer::catch_up_headers`]).
    /// Test: `a_finished_wave_is_searchable_and_on_disk_before_the_next_wave_starts`,
    /// `a_failed_row_load_fails_the_wave_12064`.
    pub(crate) async fn plan_deferred_group(
        &self,
        pass: &mut DeferredEmbedPass,
        wave: usize,
    ) -> Result<Option<DeferredEmbedPlan>> {
        let wave = wave.max(1);
        let (to_embed, from_corpus) = loop {
            if pass.next >= pass.owed.len() {
                return Ok(None);
            }
            let (mut to_embed, absent) = {
                let corpus = self
                    .read_corpus_view(BACKGROUND_REHYDRATE_CEILING)
                    .await
                    .context("load the next wave of owed chunks")?;
                let mut to_embed = Vec::with_capacity(wave.min(pass.owed.len() - pass.next));
                let mut absent = Vec::new();
                while to_embed.len() + absent.len() < wave && pass.next < pass.owed.len() {
                    let id = &pass.owed[pass.next];
                    match corpus.get(id) {
                        Some(chunk) => to_embed.push(chunk.clone()),
                        None => absent.push(id.clone()),
                    }
                    pass.next += 1;
                }
                (to_embed, absent)
            };
            // #12064: a corpus row the map lacks is still owed; read it from redb.
            let loaded = self.load_owed_rows(absent).await?;
            let from_corpus: HashSet<String> = loaded.iter().map(|c| c.id.clone()).collect();
            to_embed.extend(loaded);
            // A wave whose every id was removed meanwhile is skipped, not the end.
            if !to_embed.is_empty() {
                break (to_embed, from_corpus);
            }
        };
        // #10504: head each owed chunk that fits; stored text is never touched.
        let headers = self.catch_up_headers(&to_embed).await;
        Ok(Some(DeferredEmbedPlan {
            to_embed,
            headers,
            from_corpus,
            embed: pass.embed.clone(),
        }))
    }

    /// Commit the embedded prefix of `plan` (#6524, #8600).
    ///
    /// Why: a pause or drain leaves the tail `None`. `commit_vectors_batch`
    /// reads a `None` slot as a stale-embedding eviction, so committing the
    /// un-embedded remainder would undo work instead of deferring it.
    /// What: commits only the leading `Some` run; `paused` is true when that
    /// run is shorter than the plan. A stalled run (#8600) commits its prefix
    /// too, then returns the stall as the `Err` that settles the pass
    /// `Failed`; the caller checkpoints it (#10294). A DURABLE WRITE — the caller must hold the
    /// per-index teardown read-guard (#3049).
    ///
    /// #8761: the plan is a snapshot and the embed phase holds no lock, so a
    /// chunk can be removed or edited before this runs. Only chunks the live
    /// corpus still holds with the snapshot's content are committed, and a
    /// chunk removed while the upsert ran has its vector evicted afterwards.
    /// `embedded` counts the vectors kept. An evicted chunk map is waited
    /// for on [`BACKGROUND_REHYDRATE_CEILING`], again if it is reclaimed
    /// between the wait and the read; the commit errors on a read fault or at
    /// that ceiling, since neither check can be answered then.
    /// Test: `a_paused_pass_owes_work_and_a_resumed_one_embeds_only_the_gap`,
    /// `a_stalled_wave_commits_the_waves_before_it`,
    /// `a_file_removed_or_edited_during_the_embed_phase_gets_no_vector`,
    /// `a_file_removed_during_the_upsert_has_its_vector_evicted`,
    /// `a_rehydrate_slower_than_the_query_budget_is_waited_out`,
    /// `a_corpus_row_missing_from_the_chunk_map_gets_a_vector_12064`.
    pub(crate) async fn commit_deferred_embed(
        &self,
        plan: DeferredEmbedPlan,
        run: EmbedRun,
    ) -> Result<EmbedCatchUp> {
        let DeferredEmbedPlan {
            mut to_embed,
            headers: _,
            from_corpus,
            embed: _,
        } = plan;
        // #10294: `total` is this wave; the pass driver reports the corpus.
        let total = to_embed.len();
        if to_embed.is_empty() {
            return Ok(EmbedCatchUp::finished(0, 0));
        }
        let EmbedRun {
            mut embeddings,
            stalled,
        } = run;
        let done = embeddings.iter().take_while(|e| e.is_some()).count();
        let paused = done < to_embed.len();
        embeddings.truncate(done);
        to_embed.truncate(done);
        // #8761: the snapshot may name chunks removed or edited while it embedded.
        let (live, embeddings) = self
            .retain_live_snapshot(to_embed, embeddings, &from_corpus)
            .await?;
        let rejected = self.commit_vectors_batch(&live, &embeddings).await?;
        self.commit_embeddings_cache(&live, embeddings).await;
        let evicted = self
            .evict_vectors_removed_during_commit(&live, &from_corpus)
            .await?;
        if let Some(stall) = stalled {
            // #8600: the completed waves are committed; #10294: the pass
            // driver checkpoints them before the pass settles `Failed`.
            return Err(stall);
        }
        Ok(EmbedCatchUp {
            // #8761: the vectors this commit kept, not the chunks it embedded.
            embedded: live.len() - evicted,
            total,
            paused,
            rejected,
        })
    }

    /// Measure vector coverage by chunk id: the corpus ids the store holds no
    /// vector for (#8884).
    ///
    /// Why: a count comparison cannot tell a chunk no pass planned from one
    /// whose embedding the store refused, and an orphan vector hides a missing
    /// one. The settle of a deferred-embed pass must tell those apart.
    /// What: `NotApplicable` with no embedder or no store. Otherwise reads the
    /// durable corpus ids (the chunk map when no corpus is wired), then the
    /// store's size and membership (`contains_many`). A failed corpus id read,
    /// or a failed store size read over a non-empty corpus, is `Unreadable`; so
    /// is an unloaded index (`background_counts_of_an_unloaded_handle_are_unknown`).
    /// Test: `a_never_attempted_chunk_fails_the_stage_even_when_the_counts_match`,
    /// `an_unreadable_store_does_not_let_a_pass_settle_ready`.
    pub(crate) async fn vector_coverage(&self) -> VectorCoverage {
        let Some(store) = self.store.as_ref().filter(|_| self.embedder.is_some()) else {
            return VectorCoverage::NotApplicable;
        };
        let ids: Vec<String> = match self.corpus.clone() {
            Some(corpus) => {
                match tokio::task::spawn_blocking(move || corpus.list_chunk_ids()).await {
                    Ok(Ok(ids)) => ids.into_iter().collect(),
                    Ok(Err(e)) => {
                        let why = format!("the corpus chunk ids could not be read ({e:#})");
                        return VectorCoverage::Unreadable(why);
                    }
                    Err(e) => {
                        let why = format!("the corpus chunk id read did not finish ({e})");
                        return VectorCoverage::Unreadable(why);
                    }
                }
            }
            // #14545: the evicted map of an unloaded index is not an empty one.
            None => match self.refuse_if_corpus_unloaded() {
                Ok(()) => self.chunks.read().await.keys().cloned().collect(),
                Err(e) => return VectorCoverage::Unreadable(format!("{e:#}")),
            },
        };
        let chunks = ids.len();
        if chunks > 0 && store.len().await.is_err() {
            return VectorCoverage::Unreadable(format!(
                "the vector store's size could not be read, so the {chunks} corpus chunks \
                 cannot be reconciled against it"
            ));
        }
        let present = store.contains_many(&ids).await;
        let missing = ids
            .into_iter()
            .zip(present)
            .filter_map(|(id, has)| (!has).then_some(id))
            .collect();
        VectorCoverage::Measured { chunks, missing }
    }

    /// The wired embedder, so a caller can probe it without holding the
    /// indexer lock (#10551).
    ///
    /// Why: a probe is one embed call and a dead embedder can stall it; an
    /// indexer read guard held that long queues every writer behind it.
    /// What: a clone of the `Arc`, `None` when no embedder is wired.
    /// Test: `a_dead_embedder_is_refused_before_the_stage_is_touched`.
    pub(crate) fn embedder_arc(&self) -> Option<std::sync::Arc<dyn crate::core::embed::Embedder>> {
        self.embedder.clone()
    }

    /// Wait, on a background budget, until the chunk map is a view of the
    /// durable corpus (#8761).
    ///
    /// Why: `ensure_corpus_view_is_current` gives up after the ~27 s an
    /// interactive query can spend. A cold scan of a 315K-chunk NFS corpus
    /// took 27–40 s (see `idle_evict`), and a commit that gives up discards
    /// the whole embed pass, which the next boot then repeats.
    /// What: rejoins the detached rehydrate until the map is current. Returns
    /// the recorded read fault as soon as one is seen, since waiting will not
    /// clear it, and errors once `ceiling` elapses.
    /// Test: `a_rehydrate_slower_than_the_query_budget_is_waited_out`,
    /// `a_read_fault_during_the_commit_wait_fails_fast`,
    /// `the_commit_wait_gives_up_at_its_ceiling`.
    pub(crate) async fn wait_for_corpus_view(&self, ceiling: Duration) -> Result<()> {
        let waited = tokio::time::timeout(ceiling, async {
            loop {
                // #14545: a detached corpus ends the wait below at once, every
                // time, so without this the loop never yields.
                self.refuse_if_corpus_unloaded()?;
                self.ensure_chunks_loaded().await;
                if let Some(fault) = self.corpus_read_fault.error(&self.index_id) {
                    return Err(anyhow::Error::new(fault));
                }
                if !self.chunks_evicted.load(Ordering::Relaxed) {
                    return Ok(());
                }
            }
        })
        .await;
        waited.unwrap_or_else(|_| {
            Err(anyhow!(
                "index '{}': the evicted chunk map did not rehydrate within {}s",
                self.index_id,
                ceiling.as_secs_f64(),
            ))
        })
    }

    /// Read-lock the chunk map once it is a view of the whole corpus (#8761).
    ///
    /// Why: a reclaim can land after [`Self::wait_for_corpus_view`] returns and
    /// before the read lock is taken; the map then reads as an empty corpus.
    /// What: waits, takes the read guard, and re-checks `chunks_evicted` under
    /// it. `clear_in_memory_chunks` sets that flag before it releases its
    /// write guard, so a clear flag here means this guard sees a whole map. A
    /// set flag drops the guard and waits again; `ceiling` bounds the loop.
    /// Test: `a_reclaim_between_the_wait_and_the_pre_upsert_read_is_waited_out`,
    /// `a_reclaim_between_the_wait_and_the_post_upsert_read_is_waited_out`.
    async fn read_corpus_view(
        &self,
        ceiling: Duration,
    ) -> Result<RwLockReadGuard<'_, HashMap<String, RawChunk>>> {
        let deadline = tokio::time::Instant::now() + ceiling;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            self.wait_for_corpus_view(remaining).await?;
            let corpus = self.chunks.read().await;
            // #8761: a reclaim that landed since the wait set the flag first.
            if !self.chunks_evicted.load(Ordering::Relaxed) {
                return Ok(corpus);
            }
        }
    }

    /// Drop snapshot chunks the live corpus no longer holds unchanged (#8761).
    ///
    /// Why: an embedding of a removed chunk re-inserted an orphan vector that
    /// no removal path reclaims; an embedding of an edited chunk overwrote the
    /// vector of its current content with the pre-edit one.
    /// What: keeps each chunk whose id the corpus holds with identical
    /// content, with its embedding. Errors when the map cannot be read as the
    /// whole corpus within [`BACKGROUND_REHYDRATE_CEILING`]. #12064: a chunk
    /// in `from_corpus` the map still lacks is checked against its redb row.
    /// Test: `a_file_removed_or_edited_during_the_embed_phase_gets_no_vector`,
    /// `commit_refuses_when_the_chunk_map_cannot_be_rehydrated`.
    async fn retain_live_snapshot(
        &self,
        snapshot: Vec<RawChunk>,
        embeddings: Vec<Option<Vec<f32>>>,
        from_corpus: &HashSet<String>,
    ) -> Result<(Vec<RawChunk>, Vec<Option<Vec<f32>>>)> {
        let mut kept = Vec::with_capacity(snapshot.len());
        let mut unmapped = Vec::new();
        {
            let corpus = self
                .read_corpus_view(BACKGROUND_REHYDRATE_CEILING)
                .await
                .context("confirm the embedded chunks are still in the corpus")?;
            for pair in snapshot.into_iter().zip(embeddings) {
                match corpus.get(&pair.0.id) {
                    Some(now) if now.content == pair.0.content => kept.push(pair),
                    Some(_) => {}
                    // #12064: the row, not the map, says whether it is live.
                    None if from_corpus.contains(&pair.0.id) => unmapped.push(pair),
                    None => {}
                }
            }
        }
        kept.extend(self.retain_live_corpus_rows(unmapped).await?);
        Ok(kept.into_iter().unzip())
    }

    /// Evict the vectors of chunks removed while they were being upserted (#8761).
    ///
    /// Why: `retain_live_snapshot` reads the corpus before the upsert, so a
    /// removal that lands between the two finds no vector to remove and the
    /// upsert then inserts an orphan. Both removal paths —
    /// `drop_chunk_ids_from_memory` (`remove_file`) and `remove_chunk_ids_committed`
    /// (the file watcher) — drop the map entry before the vector, so a removal this
    /// check misses removes the vector itself.
    /// What: removes the vector and cached embedding of every committed chunk
    /// the corpus no longer holds, and returns how many it removed. Every id
    /// is attempted; the failures come back as one error. Errors too when the
    /// map cannot be read as the whole corpus. #12064: a chunk in
    /// `from_corpus` the map lacks is removed only when its redb row is gone.
    /// Test: `a_file_removed_during_the_upsert_has_its_vector_evicted`,
    /// `a_failed_eviction_after_the_upsert_is_an_error`,
    /// `one_failed_eviction_does_not_stop_the_others`,
    /// `post_upsert_check_refuses_when_the_chunk_map_cannot_be_rehydrated`.
    async fn evict_vectors_removed_during_commit(
        &self,
        committed: &[RawChunk],
        from_corpus: &HashSet<String>,
    ) -> Result<usize> {
        let Some(store) = &self.store else {
            return Ok(0);
        };
        let (mut removed, unmapped): (Vec<String>, Vec<String>) = {
            let corpus = self
                .read_corpus_view(BACKGROUND_REHYDRATE_CEILING)
                .await
                .context("find chunks removed during the vector upsert")?;
            committed
                .iter()
                .filter(|chunk| !corpus.contains_key(&chunk.id))
                .map(|chunk| chunk.id.clone())
                .partition(|id| !from_corpus.contains(id))
        };
        // #12064: a chunk read from redb is removed only once its row is gone.
        removed.extend(self.corpus_rows_gone(unmapped).await?);
        // #8761: one failed removal must not leave the rest as orphans.
        let mut failures = Vec::new();
        for id in &removed {
            self.chunk_embeddings.write().await.pop(id);
            if let Err(e) = store.remove(id).await {
                failures.push(format!("evict the vector of removed chunk {id}: {e:#}"));
            }
        }
        if !failures.is_empty() {
            bail!(
                "{} of {} removed chunks kept their vectors: {}",
                failures.len(),
                removed.len(),
                failures.join("; "),
            );
        }
        Ok(removed.len())
    }
}
