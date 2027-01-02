//! Commit-phase helpers for the ingestion pipeline.
//!
//! Why: the phase 3+4 commit work (BM25, HNSW, embeddings cache, corpus map,
//! redb persistence, symbol graph rebuild) is orthogonal to the parse/embed
//! phase and benefits from a dedicated module so reviewers can focus on either
//! phase in isolation.
//! What: `commit_parsed_batch`, `commit_vectors_batch`, `commit_bm25_batch`,
//! `commit_embeddings_cache`, `commit_corpus`, `commit_corpus_to_redb`,
//! `commit_entities`, `chunk_count`, `symbol_graph`, `corpus_arc`, and
//! convenience accessors.
//! Test: covered indirectly by `test_index_files_batch_*` and
//! `test_corpus_store_roundtrip` in `indexer::tests`.

use std::sync::Arc;

use anyhow::{Context, Result};

use crate::core::chunker::RawChunk;
use crate::core::entity::RawEntity;
use crate::core::symbol_graph::SymbolGraph;

use super::super::{CodeIndexer, CommitTimings, ParsedBatch};
use super::refusals::content_fingerprint;

impl CodeIndexer {
    /// Phase 3+4 of the bulk pipeline: commit a [`ParsedBatch`] into the index.
    ///
    /// Why: this is the **only** phase that mutates shared state (BM25 index,
    /// corpus map, chunk_embeddings cache, HNSW store, entities map). By
    /// isolating it from the parse+embed work, the write-lock window shrinks
    /// from "minutes per batch" to "milliseconds per batch", letting concurrent
    /// searches and the next batch's parse+embed phase overlap freely.
    /// What: single-pass BM25 upsert, single-call HNSW `upsert_batch`, one
    /// corpus write lock for the whole batch, one entities write lock, then
    /// the (optional) graph rebuild.
    ///
    /// **The returned `chunks_dropped_by_cap` is the batch's only report that
    /// part of it did not land, and it is the whole truth about that batch.**
    /// Two places can drop a chunk for the `TRUSTY_MAX_CHUNKS` cap: the
    /// pre-filter below (read lock, before any subsystem is touched) and
    /// [`Self::commit_corpus`]'s re-check under the write lock, which catches
    /// a corpus that grew between the two. Both totals are summed here, and
    /// `chunks` counts only what actually reached the corpus — a caller that
    /// treats `Ok` as "the whole batch landed" is wrong whenever
    /// `chunks_dropped_by_cap` is non-zero. `CodeIndexer::index_file` turns a
    /// non-zero count into an `Err` for exactly that reason.
    /// Test: covered indirectly by `test_index_files_batch_*`;
    /// `commit_parsed_batch_reports_cap_drops_in_timings` in
    /// `indexer::tests::chunk_cap` pins the drop accounting.
    pub async fn commit_parsed_batch(
        &self,
        parsed: ParsedBatch,
        defer_graph_rebuild: bool,
    ) -> Result<CommitTimings> {
        // Rehydrate an idle-evicted map before the cap check / insert below.
        self.ensure_chunks_loaded().await;
        // Issue #2162: also rehydrate BM25/entities before this batch's
        // commit_bm25_batch / commit_entities writes below, or an idle
        // eviction that raced this commit would leave BM25/entities holding
        // only the new batch instead of the full corpus.
        self.ensure_bm25_entities_loaded().await;
        self.touch_activity();
        let ParsedBatch {
            chunks: mut all_chunks,
            mut embeddings,
            entities_by_file,
            parse_ms: _,
            embed_ms: _,
            vector_count: _,
        } = parsed;

        // Issue #82 (180GB RSS fix): enforce the per-index chunk cap BEFORE
        // ingesting anything into BM25, HNSW, or the embedding cache. Without
        // this pre-filter, dropped chunks leaked into every downstream structure.
        let cap = self.chunk_cap(); // #6369: per-index, not the process env
        let pre_filter_dropped = {
            let corpus = self.chunks.read().await;
            let mut keep_mask: Vec<bool> = Vec::with_capacity(all_chunks.len());
            let mut new_count = corpus.len();
            let mut dropped = 0usize;
            for chunk in &all_chunks {
                let is_update = corpus.contains_key(&chunk.id);
                if is_update {
                    keep_mask.push(true);
                } else if new_count < cap {
                    new_count += 1;
                    keep_mask.push(true);
                } else {
                    dropped += 1;
                    keep_mask.push(false);
                }
            }
            drop(corpus);
            if dropped > 0 {
                let mut kept_chunks: Vec<RawChunk> = Vec::with_capacity(all_chunks.len() - dropped);
                let mut kept_embeddings: Vec<Option<Vec<f32>>> =
                    Vec::with_capacity(all_chunks.len() - dropped);
                for ((chunk, vec_opt), keep) in all_chunks
                    .drain(..)
                    .zip(embeddings.drain(..))
                    .zip(keep_mask)
                {
                    if keep {
                        kept_chunks.push(chunk);
                        kept_embeddings.push(vec_opt);
                    }
                }
                all_chunks = kept_chunks;
                embeddings = kept_embeddings;
            }
            dropped
        };
        if pre_filter_dropped > 0 {
            tracing::warn!(
                "index '{}' chunk cap ({}) reached — pre-filtered {} chunks before commit \
                 (prevents leak into BM25/HNSW/embedding cache)",
                self.index_id,
                cap,
                pre_filter_dropped
            );
        }

        let chunk_total = all_chunks.len();
        if chunk_total == 0 {
            let _fence = self.rehydrate_write_fence().await; // #10209
            self.commit_entities(entities_by_file).await;
            return Ok(CommitTimings {
                chunks_dropped_by_cap: pre_filter_dropped,
                ..CommitTimings::default()
            });
        }

        let vec_start = std::time::Instant::now();
        if let Err(e) = self.commit_vectors_batch(&all_chunks, &embeddings).await {
            // #13905: the caller deleted the files' old rows before this call,
            // so a search misses them until a later write lands.
            self.mark_unsaved(&all_chunks);
            return Err(e);
        }
        let vector_upsert_ms = vec_start.elapsed().as_millis() as u64;

        // #10209: BM25, redb, the chunk map and entities land wholly before a
        // rehydrate's scan or wholly after its publish, never in between.
        // Released before the graph rebuild, which can take a minute.
        let fence = self.rehydrate_write_fence().await;
        let bm25_start = std::time::Instant::now();
        self.commit_bm25_batch(&all_chunks).await;
        let bm25_ms = bm25_start.elapsed().as_millis() as u64;

        self.commit_embeddings_cache(&all_chunks, embeddings).await;
        // #9230: an incremental write stamps the corpus only when this landed.
        if self.corpus.is_none() {
            self.mark_words_unsaved(&all_chunks); // #14194
        }
        let corpus_write_failed = self.corpus.is_some()
            && !self
                .commit_corpus_to_redb(&all_chunks, &entities_by_file)
                .await;
        // #13905: searches carry a mark until these files are saved.
        if corpus_write_failed {
            self.mark_unsaved(&all_chunks);
        } else {
            self.clear_unsaved(all_chunks.iter().map(|c| c.file.as_str()));
        }
        // The pre-filter above read the corpus under a READ lock and released
        // it; `commit_corpus` re-checks under the write lock. A concurrent
        // commit that filled the remaining headroom in that window makes the
        // two disagree, and the write-lock verdict is the authoritative one.
        // Its count must reach the caller or that race is a silent drop.
        let late_dropped = self.commit_corpus(&mut all_chunks).await;
        self.commit_entities(entities_by_file).await;
        drop(fence);

        let kg_ms = if defer_graph_rebuild {
            0
        } else {
            let kg_start = std::time::Instant::now();
            self.rebuild_symbol_graph().await;
            kg_start.elapsed().as_millis() as u64
        };

        // Issue #85: fire-and-forget incremental persistence. Issue #29:
        // throttled — only actually spawns the HNSW snapshot every
        // `HNSW_SNAPSHOT_BATCH_INTERVAL` batches.
        self.spawn_incremental_persist(false);

        Ok(CommitTimings {
            chunks: chunk_total.saturating_sub(late_dropped),
            bm25_ms,
            vector_upsert_ms,
            kg_ms,
            chunks_dropped_by_cap: pre_filter_dropped.saturating_add(late_dropped),
            corpus_write_failed,
        })
    }

    /// Single batched HNSW upsert across all chunks that have an embedding.
    ///
    /// Why: drops 3N lock acquisitions to 3 for a batch of N chunks. Also
    /// guards against NaN / zero vectors (issue #764) — inserting them silently
    /// poisons the HNSW graph so every subsequent cosine-similarity search
    /// returns 0.0 for the affected neighbours.
    /// What: filters chunks without embeddings (BM25-only mode), validates each
    /// vector for NaN/all-zero content, then delegates to `store.upsert_batch`.
    /// No-op when no store is wired or no embeddings were computed. Returns
    /// the ids whose vector was refused as NaN or all-zero (#8884), and folds
    /// the refused and accepted ids into the durable refusal record
    /// (`CodeIndexer::record_vector_refusals`) so a restore can tell a refusal
    /// from a gap.
    ///
    /// Issue #2984 Phase 1 delta-review HIGH finding (stale-embedding-on-
    /// re-enable): a chunk committed here WITHOUT an embedding (vector lane
    /// disabled via `skip_vector`/`lexical_only`/`defer_embed`, or simply a
    /// deferred fast pass) may still have a STALE vector left over in `store`
    /// from before the lane was disabled. Chunk ids are positional
    /// (`{path}:{start}:{end}`), not content-addressed, so an edit that
    /// preserves a chunk's line range keeps its id — `store.contains(id)`
    /// would then report "embedded" forever even though the stored vector
    /// describes the PRE-edit content. Every chunk that reaches this function
    /// comes from a file that was actually (re-)parsed, so its content is the
    /// current truth: we evict any pre-existing vector for an un-embedded
    /// chunk's id so the invariant "id present in `store` ⇒ vector matches
    /// CURRENT content" holds unconditionally, regardless of which caller or
    /// mode routed this chunk through without an embedding. A later catch-up
    /// pass (`CodeIndexer::embed_deferred_chunks`) then sees the evicted id as
    /// needs-embedding and re-embeds it from the current content. Uses a
    /// single bulk `contains_many` read pass so the common case (brand-new
    /// chunks, or `lexical_only` indexes that never had a vector) pays no
    /// extra write-lock acquisitions.
    /// Test: `nan_vector_rejected_loudly` and `zero_vector_rejected_loudly`
    /// in `tests.rs`; `test_index_files_batch_*` covers the healthy path;
    /// `stale_vector_evicted_when_chunk_recommitted_without_embedding` and
    /// `stale_vector_eviction_then_catch_up_reembeds_current_content` in
    /// `indexer::tests::branch_and_corpus` cover the eviction/re-embed cycle.
    pub(crate) async fn commit_vectors_batch(
        &self,
        chunks: &[RawChunk],
        embeddings: &[Option<Vec<f32>>],
    ) -> Result<Vec<String>> {
        let Some(store) = &self.store else {
            return Ok(Vec::new());
        };
        let mut items: Vec<(String, Vec<f32>)> = Vec::new();
        let mut unembedded_ids: Vec<String> = Vec::new();
        let mut rejected: Vec<String> = Vec::new();
        // #8884: each refusal keyed by the content refused, for the durable record.
        let mut refused: Vec<(String, String)> = Vec::new();
        for (chunk, vec_opt) in chunks.iter().zip(embeddings.iter()) {
            let Some(v) = vec_opt.as_ref() else {
                // No embedding was computed for this chunk in this batch —
                // see the stale-embedding-eviction note above.
                unembedded_ids.push(chunk.id.clone());
                continue;
            };
            // Issue #764: reject NaN vectors loudly.
            if v.iter().any(|x| x.is_nan()) {
                tracing::warn!(
                    chunk_id = %chunk.id,
                    "commit_vectors_batch: NaN component in embedding vector — \
                     skipping HNSW upsert for this chunk (issue #764). \
                     This indicates a sidecar or model defect; \
                     check embedderd logs."
                );
                rejected.push(chunk.id.clone());
                refused.push((chunk.id.clone(), content_fingerprint(&chunk.content)));
                continue;
            }
            // Issue #764: reject all-zero vectors.
            if v.iter().all(|x| *x == 0.0_f32) {
                tracing::warn!(
                    chunk_id = %chunk.id,
                    "commit_vectors_batch: all-zero embedding vector — \
                     skipping HNSW upsert for this chunk (issue #764). \
                     This indicates a sidecar or model defect; \
                     check embedderd logs."
                );
                rejected.push(chunk.id.clone());
                refused.push((chunk.id.clone(), content_fingerprint(&chunk.content)));
                continue;
            }
            items.push((chunk.id.clone(), v.clone()));
        }

        // #6581: M005 recommits unchanged text with no embedding on purpose;
        // evicting there would destroy the vectors it is reusing.
        if self
            .suppress_vector_eviction
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            unembedded_ids.clear();
        }

        if !unembedded_ids.is_empty() {
            let already_present = store.contains_many(&unembedded_ids).await;
            for (id, present) in unembedded_ids.iter().zip(already_present) {
                if !present {
                    continue;
                }
                if let Err(e) = store.remove(id).await {
                    tracing::warn!(
                        chunk_id = %id,
                        "commit_vectors_batch: failed to evict stale vector entry \
                         for a chunk committed without an embedding ({e}) — the \
                         next catch-up pass will still attempt to re-embed it"
                    );
                }
            }
        }

        // #8884: recorded before the upsert. A crash between the two leaves an
        // accepted id with no excuse and no vector, which reads as a real gap.
        let accepted = items.iter().map(|(id, _)| id.clone()).collect();
        self.record_vector_refusals(accepted, refused).await;

        if items.is_empty() {
            return Ok(rejected);
        }
        store
            .upsert_batch(&items)
            .await
            .context("batch upsert chunk vectors")?;
        Ok(rejected)
    }

    /// Upsert every chunk's BM25 document under a single write lock.
    ///
    /// Why: doing this before moving chunks into the corpus avoids a second
    /// clone of each chunk.
    /// What: holds the BM25 write lock once and walks `chunks` to upsert
    /// `body + virtual_terms` for each.
    /// Test: BM25 search correctness is covered by every search test.
    pub(crate) async fn commit_bm25_batch(&self, chunks: &[RawChunk]) {
        if self.lexical.is_some() {
            return; // #14194: the redb write tells Tantivy.
        }
        let mut bm25 = self.bm25.write().await;
        for chunk in chunks {
            let text = Self::bm25_doc_text(chunk);
            bm25.upsert_document(&chunk.id, &text);
        }
    }

    /// Cache per-chunk embeddings for MMR diversity (#28).
    ///
    /// Why: MMR needs vectors for already-ranked chunks without paying a
    /// re-embed or HNSW round-trip per candidate. Skip entirely when no
    /// embedder is wired (BM25-only mode).
    /// What: walks chunks and their (consumed) embeddings, inserts each
    /// `(id, vec)` pair under one write lock.
    /// Test: covered indirectly by `test_get_embedding_returns_some_after_indexing`.
    pub(crate) async fn commit_embeddings_cache(
        &self,
        chunks: &[RawChunk],
        embeddings: Vec<Option<Vec<f32>>>,
    ) {
        if self.embedder.is_none() {
            return;
        }
        let mut emb_cache = self.chunk_embeddings.write().await;
        for (chunk, vec_opt) in chunks.iter().zip(embeddings) {
            if let Some(vec) = vec_opt {
                emb_cache.put(chunk.id.clone(), vec);
            }
        }
    }

    /// Drain `chunks` into the corpus under a single write lock.
    ///
    /// Why: single-lock insertion shrinks the write-lock window to milliseconds
    /// even for large batches.
    /// What: consumes `chunks` via `drain` so callers don't keep a stale copy.
    /// Honours `max_chunks_per_index()` (issue #75) and RETURNS how many chunks
    /// that cap dropped, so [`Self::commit_parsed_batch`] can fold the number
    /// into `CommitTimings::chunks_dropped_by_cap`. The return value is
    /// `#[must_use]`: dropping it is what made this cap silent, and the caller
    /// reporting `Ok` while chunks vanished is the whole defect.
    /// Test: `at_cap_index_file_is_an_error_not_a_silent_success` and
    /// `commit_parsed_batch_reports_cap_drops_in_timings` in
    /// `indexer::tests::chunk_cap`; covered indirectly by every search test.
    #[must_use = "the cap-drop count is the only report that part of the batch \
                  did not land; discarding it reports data loss as success"]
    pub(crate) async fn commit_corpus(&self, chunks: &mut Vec<RawChunk>) -> usize {
        let cap = self.chunk_cap(); // #6369: per-index, not the process env
        let mut corpus = self.chunks.write().await;
        let mut dropped = 0usize;
        for chunk in chunks.drain(..) {
            if !corpus.contains_key(&chunk.id) && corpus.len() >= cap {
                dropped += 1;
                continue;
            }
            corpus.insert(chunk.id.clone(), chunk);
        }
        if dropped > 0 {
            tracing::warn!(
                "index '{}' chunk cap ({}) reached — dropped {} new chunks in batch",
                self.index_id,
                cap,
                dropped
            );
        }
        dropped
    }

    /// Persist a committed batch to the durable redb corpus store (issue #28).
    ///
    /// Why: replaces the old full-rewrite `chunks.json` snapshot. Each batch is
    /// written in its own redb write transaction, so the on-disk corpus is
    /// always crash-consistent and the write cost is O(batch) rather than
    /// O(corpus). Issue #29: chunks and entities are now written via
    /// `CorpusStore::upsert_batch` in a single redb transaction.
    /// What: clones the chunks plus entities, moves them onto a blocking worker,
    /// and writes both tables in one atomic transaction. Failures are logged at
    /// `warn`; the return is `false` for one, so an incremental write does not
    /// stamp a corpus its rows never reached (#9230).
    ///
    /// Issue #4122: this is the single durable redb write, and the `None` arm
    /// below is what makes the UNGATED bulk-reindex path safe on a
    /// write-quarantined index — NOT any assumption that reindexes are
    /// operator-initiated (boot reconcile auto-fires them, see
    /// `core::indexer::quarantine`'s module docs). The `debug_assert!` pins
    /// that invariant so an in-process corpus reopen cannot silently
    /// reintroduce the data-loss hole.
    /// Test: `tests::test_corpus_store_roundtrip`.
    pub(crate) async fn commit_corpus_to_redb(
        &self,
        chunks: &[RawChunk],
        entities_by_file: &[(String, Vec<RawEntity>)],
    ) -> bool {
        let Some(corpus) = self.corpus.clone() else {
            return true;
        };
        debug_assert!(
            !self.corpus_open_failed,
            "index '{}': INVARIANT VIOLATED — durable corpus write attempted while \
             the index is write-quarantined (corpus_open_failed). A quarantined \
             index must hold no CorpusStore; see core::indexer::quarantine (issue \
             #4122).",
            self.index_id
        );
        let written = chunks;
        let chunks = chunks.to_vec();
        let entities = entities_by_file.to_vec();
        let index_id = self.index_id.clone();
        let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            corpus.upsert_batch(&chunks, &entities)
        })
        .await;
        match result {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => tracing::warn!(
                "index '{index_id}': redb corpus write failed ({e}) — \
                 in-memory commit succeeded; on-disk corpus will re-converge \
                 on the next batch or shutdown flush"
            ),
            Err(e) => tracing::warn!("index '{index_id}': redb corpus write task panicked ({e})"),
        }
        self.mark_words_unsaved(written); // #14194
        false
    }

    /// Insert each `(file_path, entities)` tuple into the per-file entity map.
    ///
    /// Why: factored so the early-return path (empty batch) and the main commit
    /// path share one implementation.
    /// What: holds the entities write lock once and inserts every tuple.
    /// Test: covered indirectly by `test_entity_exact_match_*`.
    pub(crate) async fn commit_entities(&self, entities_by_file: Vec<(String, Vec<RawEntity>)>) {
        let mut emap = self.entities.write().await;
        for (path, ents) in entities_by_file {
            emap.insert(path, ents);
        }
    }

    /// Number of chunks currently held in the corpus.
    ///
    /// Why: used by service health endpoints and test assertions.
    /// What: non-blocking try_read on the corpus map.
    /// Test: every test that tracks chunk counts uses this.
    pub fn chunk_count(&self) -> usize {
        self.chunks.try_read().map(|g| g.len()).unwrap_or(0)
    }

    /// How many resident chunks the BM25 lane is missing, and under which cap.
    ///
    /// Why: #9235 — the chunk cap exceeds the BM25 corpus cap at the top of
    /// every memory tier, so a converged index can hold chunks BM25 refused.
    /// Only the rehydrate path counted them, and only into a gauge;
    /// `index_status` and the search `meta` block need the figure too.
    /// What: resident, `chunks.len() - bm25.len()` (saturating). Evicted (either
    /// map), or a reclaim caught between the two reads, there is nothing
    /// settled to compare, so it reports what the next rehydrate admits: the
    /// durable chunk count minus the cap, saturating. `None` when that durable
    /// count cannot be read — unknown, never "not truncated".
    /// Test: `ingest_over_the_bm25_cap_reports_truncation`,
    /// `ingest_under_the_bm25_cap_reports_no_truncation`,
    /// `rehydrate_over_the_bm25_cap_reports_truncation`,
    /// `rehydrate_under_the_bm25_cap_reports_no_truncation`,
    /// `a_reclaim_between_the_reads_does_not_report_truncation_under_the_cap`,
    /// `status_reports_bm25_truncation_unavailable_when_the_durable_count_errors`.
    pub async fn bm25_truncation(&self) -> Option<crate::core::bm25::Bm25Truncation> {
        use crate::core::bm25::{Bm25Truncation, CodeBm25Index};
        // #14545: evicted maps with the corpus taken out hold no count, with
        // either word engine.
        self.refuse_if_corpus_unloaded().ok()?;
        if let Some(none_dropped) = self.lexical_truncation() {
            return Some(none_dropped); // #14194
        }
        let cap = CodeBm25Index::corpus_cap();
        let Some(corpus) = self.corpus.as_ref() else {
            // Nothing evicts without a durable corpus: the maps are the index.
            let (chunk_count, bm25_len) = self.resident_counts().await;
            return Some(Bm25Truncation::from_counts(chunk_count, bm25_len, cap));
        };
        if !self.corpus_evicted() {
            let (chunk_count, bm25_len) = self.resident_counts().await;
            // #9235: a reclaim can land between the two reads. It flags the
            // chunk map before releasing it, but empties BM25 before flagging
            // it, so re-read the flags AND treat an empty BM25 beside resident
            // chunks as a reclaim in flight — the cap is never 0, so the cap
            // alone cannot leave BM25 empty.
            let raced = self.corpus_evicted() || (bm25_len == 0 && chunk_count > 0);
            if !raced {
                return Some(Bm25Truncation::from_counts(chunk_count, bm25_len, cap));
            }
        }
        // #9235: an unreadable count is unknown, not "nothing dropped".
        let durable = corpus
            .chunk_count()
            .inspect_err(
                |e| tracing::warn!(index = %self.index_id, "bm25_truncation: corpus count: {e:#}"),
            )
            .ok()?;
        Some(Bm25Truncation::from_counts(durable, durable.min(cap), cap))
    }

    /// `(chunks.len(), bm25.len())`, each under its own read lock (#9235).
    async fn resident_counts(&self) -> (usize, usize) {
        let chunk_count = self.chunks.read().await.len();
        (chunk_count, self.bm25.read().await.len())
    }

    /// Snapshot the current symbol graph. Cheap (`Arc::clone`); intended for
    /// read-only KG queries from concurrent search handlers.
    ///
    /// Why: callers must not hold the symbol_graph write lock — handing out an
    /// `Arc` lets them read the graph without a lock.
    /// What: acquires the symbol_graph read lock, clones the `Arc`, releases.
    /// Test: covered indirectly by every KG search test.
    pub async fn symbol_graph(&self) -> Arc<SymbolGraph> {
        Arc::clone(&*self.symbol_graph.read().await)
    }

    /// Borrow the durable redb corpus (issue #41 phase 4).
    ///
    /// Why: exposes the `Arc<CorpusStore>` to callers (e.g. `server.rs`) that
    /// need direct access to the on-disk chunk + symbol tables without holding
    /// the indexer's internal `RwLock`.
    /// What: returns `None` for BM25-only / test indexers; `Some(Arc::clone)`
    /// otherwise.
    /// Test: covered indirectly by search integration tests.
    pub fn corpus_arc(&self) -> Option<Arc<crate::core::corpus::CorpusStore>> {
        self.corpus.as_ref().map(Arc::clone)
    }
}
