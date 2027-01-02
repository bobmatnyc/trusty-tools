//! M005 — clear the corpus and re-chunk it so every named chunk id carries its
//! end line (issue #6581).
//!
//! Why: before #6581 a named chunk id was `{file}::{type}::{name}::{start}` and
//! omitted the end line, so two declarations sharing a name and a start line
//! shared an id. A minified bundle is one physical line, so
//! `app/hiring/static/assets/index.js` produced 225 distinct ids for its 2,299
//! declarations and #6571's dedupe dropped the other 2,070 — they were simply
//! absent from search. Carrying the end line changes the primary key of every
//! named chunk in redb, the BM25 document map, the HNSW key sidecar and the KG
//! tables, so an existing index cannot just start emitting the new shape.
//!
//! Why a re-chunk and not a key rewrite: the chunks that collided are not in the
//! store to rewrite. The chunker dropped them before any store was touched, so
//! recovering them means re-parsing the file — which is what the owner ruling of
//! 2026-09-05 settles: "corpus clear + full re-chunk".
//!
//! Why it costs nothing to embed: the ruling's re-embed budget is zero, and the
//! text is unchanged, so a re-chunked chunk's vector already exists — under the
//! OLD id. usearch keys its vectors by `u64` labels that never encode a chunk
//! id, so handing a stored vector to its new id is a rewrite of the JSON sidecar
//! alone ([`crate::core::indexer::CodeIndexer::remap_vector_store_keys`]).
//! Nothing is embedded; only text this corpus has never held would need to be,
//! and that is left to the ordinary embed catch-up rather than paid for here.
//!
//! Why it is crash-recoverable: the clear destroys the very evidence a
//! contents-based guard would read, so an interrupted pass used to look
//! identical to a finished one and `run_migrations` stamped `schema_version = 5`
//! over a partial or empty corpus. A durable [`plan::M005Plan`] written BEFORE
//! the clear and removed only after Step 7 is the evidence instead: present
//! means "a pass started and did not finish", whatever the corpus now holds.
//! Any failure leaves the marker, returns `Err`, and pins the version at 4.
//!
//! What: `apply` loads the corpus, resumes an outstanding plan or (absent one)
//! returns early unless the corpus still holds a pre-#6581 named id, records
//! `text hash → current id` durably, clears every
//! chunk-keyed structure (leaving the vector store alone), re-chunks every file
//! it knew about through the ordinary commit path — so `TRUSTY_MAX_CHUNKS`
//! applies exactly as it does on a fresh index — then re-points the sidecar from
//! old ids to the new ids that carry the same text and drops the entries nothing
//! claimed.
//!
//! Re-reading goes through [`crate::core::extract::read_content`], the seam the
//! ordinary ingest and watch paths read through (#6910). Reading raw UTF-8 here
//! instead failed on every `.docx`, `.pdf` and spreadsheet in the corpus, and
//! the resulting empty re-chunk made all of their chunks look like orphans:
//! one live index fell from 64,517 chunks to 3,526 on its first query after the
//! 0.54.0 upgrade. A file that still cannot be extracted keeps its vectors.
//!
//! Test: `m005::tests`.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::core::chunk_id;
use crate::core::chunker::chunk_ast;
use crate::core::indexer::ParsedBatch;
use crate::core::registry::IndexHandle;

use super::Migration;

mod plan;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod registry_layout_8438_tests;

/// Files re-chunked per commit, bounding per-batch memory. Mirrors M001.
const BATCH_SIZE: usize = 64;

/// Migration M005: re-chunk the corpus onto end-line-bearing named chunk ids
/// (issue #6581).
///
/// Why: see module-level doc.
/// What: a unit struct; all the work is in [`Migration::apply`].
/// Test: `m005_advances_exactly_one_version`, `m005_rechunks_the_whole_corpus`,
/// `m005_reuses_the_existing_vectors`.
pub struct M005ChunkIdEndLine;

#[async_trait]
impl Migration for M005ChunkIdEndLine {
    /// Why: M005 starts at schema_version 4 (after M004 has run).
    fn source_version(&self) -> u32 {
        4
    }

    /// Why: M005 advances the index to schema_version 5 — the marker the path
    /// filter reads to stop accepting the pre-#6581 named shape for this index.
    fn target_version(&self) -> u32 {
        5
    }

    fn description(&self) -> &'static str {
        "M005: clear + re-chunk so named chunk ids carry the end line (issue #6581)"
    }

    /// Apply M005 to `index` through [`M005ChunkIdEndLine::run`].
    async fn apply(&self, index: &IndexHandle) -> Result<(), anyhow::Error> {
        self.run(index).await.map(|_| ())
    }
}

/// What a finished M005 pass reports (#9447).
///
/// Why: `unembedded` is the number of migrated chunks left with no vector. It
/// was only ever logged, and it read 0 while 38,394 chunks had none.
/// What: `committed` chunks landed in the corpus; `unembedded` of them hold no
/// vector in the store. Both are 0 when the pass had nothing to do.
/// Test: `m005_reports_the_real_vector_gap`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct M005Report {
    pub committed: usize,
    pub unembedded: usize,
}

impl M005ChunkIdEndLine {
    /// Run M005 on `index` and report what it did.
    ///
    /// Why: see module-level doc.
    /// What: the seven steps below. Idempotent AND crash-recoverable: step 2
    /// reads the durable plan rather than the corpus, so an interrupted pass is
    /// resumed instead of mistaken for a finished one, and the sidecar remap in
    /// step 4 rewrites nothing when every id already maps to itself. Step 7
    /// retires the marker and is the only thing that records the pass as done.
    /// Test: `m005_is_a_no_op_on_an_already_migrated_corpus`,
    /// `m005_rechunks_the_whole_corpus`, `m005_reuses_the_existing_vectors`,
    /// `m005_resumes_after_a_crash_before_the_first_batch`,
    /// `m005_never_advances_the_schema_over_missing_chunks`,
    /// `m005_rechunks_office_documents_through_the_extractor`,
    /// `m005_keeps_the_vectors_of_a_file_it_cannot_extract`,
    /// `m005_drops_the_vectors_of_a_file_deleted_from_disk`,
    /// `m005_keeps_a_vector_for_every_duplicate_text_chunk`.
    pub(super) async fn run(&self, index: &IndexHandle) -> Result<M005Report> {
        let (corpus, root_path) = {
            let indexer = index.indexer.read().await;
            (indexer.corpus_store(), index.root_path.clone())
        };
        let Some(corpus) = corpus else {
            tracing::debug!(index_id = %index.id, "M005: no durable corpus, skipping");
            return Ok(M005Report::default());
        };

        // ── Step 1: read the corpus as it stands ──────────────────────────
        let old_chunks = tokio::task::spawn_blocking({
            let corpus = std::sync::Arc::clone(&corpus);
            move || corpus.load_all_chunks()
        })
        .await
        .context("M005: load_all_chunks task panicked")?
        .context("M005: failed to load chunks from corpus")?;

        // ── Step 2: is a pass outstanding? ────────────────────────────────
        // #6581: the corpus cannot answer this. Step 3 clears it, so after any
        // interruption no pre-#6581 id remains to find, and a contents-based
        // guard reports "already migrated" for an index whose chunks are
        // missing — `run_migrations` would then stamp schema_version = 5 over
        // the loss. The durable plan is the evidence instead, and it is written
        // before the clear so every crashable state already carries it.
        let plan = match plan::M005Plan::load(&corpus)
            .await?
            .filter(|p| !p.is_empty())
        {
            Some(plan) => {
                tracing::warn!(
                    index_id = %index.id,
                    files = plan.files.len(),
                    chunks_before = plan.old_count,
                    chunks_now = old_chunks.len(),
                    "M005: a previous pass did not finish — resuming from the durable plan \
                     rather than from the corpus, which that pass had already cleared"
                );
                drop(old_chunks);
                plan
            }
            None => {
                // No pass outstanding, so a corpus with no pre-#6581 named id
                // has nothing this migration can improve: a second run — and a
                // fresh index — does no work.
                let holds_legacy = old_chunks
                    .iter()
                    .any(|c| chunk_id::parse(&c.id).is_some_and(|p| p.is_legacy_named()));
                if !holds_legacy {
                    tracing::info!(
                        index_id = %index.id,
                        chunks = old_chunks.len(),
                        "M005: no pre-#6581 named chunk ids present, nothing to re-chunk"
                    );
                    return Ok(M005Report::default());
                }
                // #9447: every old id is recorded under its text hash, not just
                // the first — each duplicate-text chunk owns a vector to hand on.
                let plan = plan::M005Plan::from_chunks(&old_chunks);
                drop(old_chunks);
                plan.store(&corpus).await?;
                plan
            }
        };

        let mut vector_by_text = plan.vector_by_text_map();
        // #9447: only an old id the store holds a vector for can hand one on.
        // A vectorless claim would leave its chunk empty while a duplicate's
        // vector went to the orphan sweep.
        {
            let ids: Vec<String> = vector_by_text.values().flatten().cloned().collect();
            let present = index.indexer.read().await.vectors_present(&ids).await;
            let held: std::collections::HashSet<&String> = ids
                .iter()
                .zip(&present)
                .filter_map(|(id, &has)| has.then_some(id))
                .collect();
            for pool in vector_by_text.values_mut() {
                pool.retain(|id| held.contains(id));
            }
        }
        let old_count = plan.old_count;

        tracing::info!(
            index_id = %index.id,
            chunks = old_count,
            files = plan.files.len(),
            "M005: clearing the corpus and re-chunking (#6581)"
        );

        // ── Step 3: clear, then re-chunk through the ordinary commit path ──
        // #6581: a delete signalled before this pass touches anything. Stopping
        // HERE rather than at the first batch boundary is what keeps the corpus
        // intact — the clear is the next thing that happens — so a delete that
        // is later refused (#6380) or abandoned leaves a whole index behind.
        if crate::service::reindex::index_cancel_flag(&index.id)
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(cancel_stop(index, 0));
        }
        let indexer_arc = std::sync::Arc::clone(&index.indexer);
        // #6581: from here until this guard drops, the corpus is empty or
        // partial. A query landing in that window must be told so rather than
        // served an empty result set that reads as "nothing matched". The guard
        // is RAII because Steps 4 and 5 propagate with `?` — a manual clear
        // would leave a failed migration refusing every later query.
        let _window = crate::core::indexer::MigrationWindow::open({
            let indexer = indexer_arc.read().await;
            indexer.migration_flag()
        });
        {
            let indexer = indexer_arc.read().await;
            indexer.set_suppress_vector_eviction(true);
        }
        let outcome = rechunk_all(
            index,
            &indexer_arc,
            &root_path,
            &plan.files,
            &vector_by_text,
            old_count,
        )
        .await;
        {
            let indexer = indexer_arc.read().await;
            indexer.set_suppress_vector_eviction(false);
        }
        let Rechunked {
            remap,
            unreadable,
            committed,
            dropped_by_cap,
            new_ids,
        } = outcome?;

        // ── Step 4: hand every reused vector to the id that now holds its text
        let hnsw_path = resolve_hnsw_path(index).await?;
        let rekeyed = {
            let indexer = indexer_arc.read().await;
            indexer
                .remap_vector_store_keys(&hnsw_path, &|id| remap.get(id).cloned())
                .await
                .context("M005: could not re-point the HNSW key sidecar")?
        };

        // ── Step 5: drop sidecar entries nothing claimed ──────────────────
        // An old id no new chunk inherited names a vector for text this corpus
        // no longer holds. Left in place it would rank into results and then
        // resolve to no corpus row — the `unresolved_corpus` drop.
        //
        // #6910: an id from a file `rechunk_all` could not extract is NOT such
        // an id. That file is still on disk with its text intact, so its
        // vectors are still the right vectors for it; dropping them is the one
        // step of this pass that cannot be undone without re-embedding.
        let (orphans, retained) = partition_orphans(&plan.old_ids, &remap, &unreadable);
        if retained > 0 {
            tracing::warn!(
                index_id = %index.id,
                files = unreadable.len(),
                vectors = retained,
                "M005: {} file(s) are on disk but could not be extracted — keeping their \
                 {retained} vector(s) rather than dropping them as orphans (#6910). Reindex \
                 this index to rebuild their corpus rows.",
                unreadable.len()
            );
        }
        {
            let indexer = indexer_arc.read().await;
            if !orphans.is_empty() {
                indexer.remove_vectors(&orphans).await;
            }
            // #9450: rebuild the graph whatever the churn count, before the
            // save. A failure leaves the old graph serving; the load heal and
            // the churn threshold retry it.
            if let Err(e) = indexer.compact_vector_store().await {
                tracing::warn!(index_id = %index.id, "M005: graph compaction failed ({e:#})");
            }
            indexer
                .save_vector_store(&hnsw_path)
                .await
                .context("M005: could not flush the HNSW snapshot after compaction")?;
        }
        // #9447: the gap is read from the store, so it is exact — it used to be
        // claim bookkeeping that read 0 while 38,394 chunks had no vector.
        let unembedded = {
            let indexer = indexer_arc.read().await;
            let present = indexer.vectors_present(&new_ids).await;
            present.iter().filter(|has| !**has).count()
        };

        // ── Step 6: rebuild the graph the clear emptied ───────────────────
        {
            let indexer = indexer_arc.read().await;
            let _ = indexer.rebuild_symbol_graph_now().await;
        }
        index.indexer.read().await.set_chunk_ids_migrated();

        // ── Step 7: the pass finished — retire the marker ─────────────────
        // #6581: this is the ONLY thing that lets a later boot treat M005 as
        // done. It runs after every other step has succeeded, so any earlier
        // failure leaves the marker in place, `apply` returns Err, and
        // `run_migrations` never advances schema_version past 4.
        plan::M005Plan::clear(&corpus).await?;

        if dropped_by_cap > 0 {
            // Reported, not fatal — returning `Err` leaves schema_version at 4
            // and re-runs the whole pass at every boot, dropping the same tail.
            tracing::warn!(
                index_id = %index.id,
                dropped = dropped_by_cap,
                cap = crate::core::indexer::max_chunks_per_index(),
                "M005: the chunk cap discarded {dropped_by_cap} re-chunked chunks — this index \
                 is migrated but NOT fully re-chunked. Raise TRUSTY_MAX_CHUNKS and reindex."
            );
        }
        tracing::info!(
            index_id = %index.id,
            before = old_count,
            after = committed,
            rekeyed,
            orphans = orphans.len(),
            unembedded,
            "M005: re-chunk complete (#6581) — no text was re-embedded"
        );
        Ok(M005Report {
            committed,
            unembedded,
        })
    }
}

/// M005 stopped at a checkpoint because this index is being deleted (#6581).
///
/// Why: `unregister_index` signals the #3049 cancel flag and then waits
/// `DELETE_QUIESCE_TIMEOUT` for the teardown lock's EXCLUSIVE side —
/// `run_migrations_exclusive` holds the SHARED side for the pass's whole run.
/// With no checkpoint, M005 re-chunks the entire corpus before releasing, the
/// wait expires, and a `delete_data=true` DELETE takes the #3049 abandon branch:
/// the operator is told to re-issue a delete that will abandon again for as long
/// as the migration lasts. `reindex::runner`'s consumer loop polls the same flag
/// at its own batch boundaries for exactly this reason; this is that checkpoint.
/// What: a distinct type, so a caller can tell an abort from a failure. Raised
/// BEFORE Step 7, so the durable plan marker survives and the next boot resumes
/// the pass; `run_migrations` applies `?` to `apply` before it calls
/// `write_schema_version`, so the schema stays at 4 either way.
/// Test: `m005_stops_before_the_clear_when_a_delete_signals_cancel`,
/// `rechunk_all_stops_at_a_batch_boundary_when_a_delete_signals_cancel`.
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': M005 stopped at a checkpoint because this index is being deleted \
     (#3049 cancel). Nothing was recorded as migrated: the durable plan marker is kept and \
     the schema stays at 4, so the pass resumes from it if the index survives (#6581)."
)]
pub struct M005Cancelled {
    /// The index whose delete signalled the cancel.
    pub index_id: String,
}

/// Log the stop and build the [`M005Cancelled`] error for `index`.
///
/// Why/What/Test: see [`M005Cancelled`]. Factored out because `rechunk_all`
/// checks the flag at two points and both owe the same operator log.
fn cancel_stop(index: &IndexHandle, committed: usize) -> anyhow::Error {
    tracing::warn!(
        index_id = %index.id,
        committed,
        "M005: this index is being deleted — stopping at a checkpoint so the delete's \
         quiesce wait succeeds instead of expiring (#6581)"
    );
    anyhow::Error::new(M005Cancelled {
        index_id: index.id.to_string(),
    })
}

/// What one re-chunk pass produced.
///
/// Why: `apply` needs four numbers back from the pass and the pass has to run
/// between setting and clearing the eviction guard, so they travel as one value
/// rather than four out-parameters.
/// What: `remap` is `old id → new id` for every chunk whose text is unchanged;
/// `unreadable` is the root-relative path of every file that is still on disk
/// but yielded no chunks (#6910); `new_ids` is every chunk the corpus now holds
/// (#9447); the counts are for the operator log.
/// Test: covered through `apply` by `m005_rechunks_the_whole_corpus`,
/// `m005_keeps_the_vectors_of_a_file_it_cannot_extract` and
/// `m005_keeps_the_vectors_of_a_file_that_extracts_to_nothing`.
#[derive(Debug)]
struct Rechunked {
    remap: HashMap<String, String>,
    unreadable: BTreeSet<String>,
    committed: usize,
    dropped_by_cap: usize,
    new_ids: Vec<String>,
}

/// Clear the corpus and re-chunk `files` from disk, committing in batches.
///
/// Why: split out of `apply` so the eviction guard is set and cleared around one
/// call, and so the file-size cap is not spent on a single 200-line method.
/// What: clears every chunk-keyed structure (leaving the vector store alone),
/// then for each batch reads the files, chunks them, and commits with NO
/// embeddings — the ruling's zero re-embed budget.
///
/// Reads each batch concurrently through [`crate::core::extract::read_content`]
/// — the same seam, and the same `join_all` shape, as
/// `service::reindex::batch::prepare_batch_payload` — so `.docx`, `.pdf` and the
/// spreadsheet formats are extracted here exactly as they were when they were
/// first indexed, and a batch's wall time is its slowest file rather than the
/// sum of 64 `EXTRACT_TIMEOUT`s (#6910).
///
/// A file that yields no chunks is reported two ways. Gone from disk means its
/// chunks are correctly gone and its `old_ids` fall through to the orphan sweep.
/// Still on disk — whether extraction returned `Err`, or returned `Ok` with text
/// that chunks to nothing, as a scanned PDF does — means its path is returned in
/// [`Rechunked::unreadable`] so `apply` keeps its vectors instead.
///
/// Polls the #3049 cancel flag at every batch boundary and returns
/// [`M005Cancelled`] when it is set — see that type for why a pass with no
/// checkpoint makes a `delete_data=true` DELETE unservable for its duration.
/// `apply` takes the same check once more before it calls in, where stopping
/// still costs the corpus nothing. A batch redb refuses is an `Err` (#13905).
/// Test: `m005_rechunks_the_whole_corpus`, `m005_honours_the_chunk_cap`,
/// `m005_a_refused_batch_write_fails_the_pass_and_keeps_the_plan`,
/// `rechunk_all_stops_at_a_batch_boundary_when_a_delete_signals_cancel`,
/// `m005_rechunks_office_documents_through_the_extractor`,
/// `m005_keeps_the_vectors_of_a_file_it_cannot_extract`.
async fn rechunk_all(
    index: &IndexHandle,
    indexer_arc: &std::sync::Arc<tokio::sync::RwLock<crate::core::indexer::CodeIndexer>>,
    root_path: &std::path::Path,
    files: &BTreeSet<String>,
    vector_by_text: &HashMap<[u8; 32], Vec<String>>,
    old_count: usize,
) -> Result<Rechunked> {
    // #6581: fetched once, and AFTER `run_migrations_exclusive` took the index
    // permit — `index_cancel_flag`'s contract, so a flag left over from a delete
    // that has already finished is gone by now and this one is correctly false.
    let cancel = crate::service::reindex::index_cancel_flag(&index.id);
    let office_cap = index.size_caps.office;
    {
        let indexer = indexer_arc.read().await;
        let cleared = indexer
            .clear_corpus_for_rechunk()
            .await
            .context("M005: could not clear the corpus")?;
        tracing::debug!(index_id = %index.id, cleared, expected = old_count, "M005: corpus cleared");
    }

    let ordered: Vec<&String> = files.iter().collect();
    // `(new id, text hash)` for every chunk the pass committed.
    let mut new_chunks: Vec<(String, [u8; 32])> = Vec::new();
    let mut unreadable: BTreeSet<String> = BTreeSet::new();
    let mut committed = 0usize;
    let mut dropped_by_cap = 0usize;

    for batch in ordered.chunks(BATCH_SIZE) {
        // #6581: the same checkpoint `reindex::runner`'s consumer loop takes.
        // Without it a large corpus holds the teardown lock's shared side for the
        // whole pass, and the delete waiting on the exclusive side abandons.
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(cancel_stop(index, committed));
        }
        // #6910: read the batch concurrently, as
        // `service::reindex::batch::prepare_batch_payload` does. Sequentially a
        // batch costs the SUM of its files, so 64 files each hitting
        // `EXTRACT_TIMEOUT` hold the pass for ~32 minutes before the next cancel
        // checkpoint — and a delete's `DELETE_QUIESCE_TIMEOUT` is 30 seconds.
        // Concurrently the batch costs its slowest file.
        let reads = futures::future::join_all(batch.iter().map(|file| {
            let abs = root_path.join(file.as_str());
            async move {
                // #11655: the index's own office/PDF cap.
                let content = crate::core::extract::read_content_with_cap(&abs, office_cap).await;
                (abs, content)
            }
        }))
        .await;

        let mut chunks = Vec::new();
        let mut entities_by_file = Vec::new();
        for (file, (abs, content)) in batch.iter().zip(reads) {
            // #6910: route M005 re-reads through the extractor; raw UTF-8
            // dropped office docs
            let content = match content {
                Ok(c) => c,
                Err(e) => {
                    if file_is_gone(&abs).await {
                        tracing::warn!(
                            index_id = %index.id,
                            path = %abs.display(),
                            "M005: file is gone from disk, its chunks stay dropped ({e})"
                        );
                    } else {
                        unreadable.insert((*file).clone());
                        tracing::warn!(
                            index_id = %index.id,
                            path = %abs.display(),
                            "M005: file is on disk but could not be extracted ({e}) — keeping \
                             its existing vectors rather than dropping them (#6910)"
                        );
                    }
                    continue;
                }
            };
            let (file_chunks, entities) = chunk_ast(file.as_str(), &content);
            // #6910: extraction can succeed and still yield nothing usable — a
            // scanned PDF is `Ok(Extracted { text: "", .. })` from
            // `extract::pdf`, and `chunk_text` emits no chunk for empty content.
            // That reaches the orphan sweep by a different route than an `Err`
            // and drops the same vectors, so it is held back the same way.
            if file_chunks.is_empty() && !file_is_gone(&abs).await {
                unreadable.insert((*file).clone());
                tracing::warn!(
                    index_id = %index.id,
                    path = %abs.display(),
                    "M005: file is on disk but yielded no chunks (empty extraction?) — \
                     keeping its existing vectors rather than dropping them (#6910)"
                );
                continue;
            }
            entities_by_file.push((file.to_string(), entities));
            chunks.extend(file_chunks);
        }
        if chunks.is_empty() {
            let indexer = indexer_arc.read().await;
            indexer.commit_entities(entities_by_file).await;
            continue;
        }
        // #9447: claimed after the loop, once every new id is known, so an
        // unchanged id keeps its own vector and no old id is claimed twice.
        new_chunks.extend(chunks.iter().map(|c| (c.id.clone(), text_hash(&c.content))));
        let embeddings = vec![None; chunks.len()];
        let parsed = ParsedBatch {
            chunks,
            embeddings,
            entities_by_file,
            parse_ms: 0,
            embed_ms: 0,
            vector_count: 0,
        };
        let indexer = indexer_arc.read().await;
        let timings = indexer
            .commit_parsed_batch(parsed, /* defer_graph_rebuild */ true)
            .await
            .context("M005: commit_parsed_batch failed")?;
        // #13905: the batch is in memory only. Counting it retired the plan
        // and advanced the schema over a corpus the clear had emptied.
        if timings.corpus_write_failed {
            anyhow::bail!(
                "M005: redb refused a batch write after {committed} committed chunk(s); \
                 the plan is kept and the next start resumes the pass"
            );
        }
        committed += timings.chunks;
        dropped_by_cap += timings.chunks_dropped_by_cap;
    }

    if dropped_by_cap > 0 {
        // #9447: a chunk the cap dropped has no corpus row; a vector handed to
        // it would be an orphan, and counting it would overstate the gap.
        let corpus = indexer_arc.read().await.corpus_store();
        if let Some(corpus) = corpus {
            let landed = tokio::task::spawn_blocking(move || corpus.list_chunk_ids())
                .await
                .context("M005: corpus id listing task panicked")?
                .context("M005: could not list the re-chunked corpus ids")?;
            new_chunks.retain(|(id, _)| landed.contains(id));
        }
    }
    let remap = claim_vectors(&new_chunks, vector_by_text);

    Ok(Rechunked {
        remap,
        unreadable,
        committed,
        dropped_by_cap,
        new_ids: new_chunks.into_iter().map(|(id, _)| id).collect(),
    })
}

/// Hand each re-chunked chunk at most one old vector holding its text.
///
/// Why (#9447): the pass used to insert `remap[old] = new` per chunk, so a
/// second chunk with the same text overwrote the first one's claim. The first
/// chunk was left with no vector yet never counted, and when ids were
/// unchanged the re-pointed vector was then swept as an orphan too — 38,394
/// chunks of a 158k index lost their vectors while the log said
/// `unembedded=0`.
/// What: `vector_by_text` holds every old id per text hash. Pass 1 lets a chunk
/// whose id is itself an old id with the same text keep that vector; pass 2
/// gives each remaining chunk the next unclaimed old id for its text; a chunk
/// left with none gets no vector, and `apply` counts it from the store. Returns
/// `old id → new id`, identities included so a kept vector is not an orphan.
/// The map is injective: no old id is claimed twice and no new id receives two
/// vectors.
/// Test: `claim_vectors_gives_each_duplicate_its_own_vector`,
/// `m005_keeps_a_vector_for_every_duplicate_text_chunk`.
fn claim_vectors(
    new_chunks: &[(String, [u8; 32])],
    vector_by_text: &HashMap<[u8; 32], Vec<String>>,
) -> HashMap<String, String> {
    let old_hash: HashMap<&str, &[u8; 32]> = vector_by_text
        .iter()
        .flat_map(|(hash, ids)| ids.iter().map(move |id| (id.as_str(), hash)))
        .collect();
    let mut remap: HashMap<String, String> = HashMap::new();
    let mut pending: Vec<&(String, [u8; 32])> = Vec::new();
    for chunk in new_chunks {
        let (id, hash) = chunk;
        if old_hash.get(id.as_str()) == Some(&hash) && !remap.contains_key(id) {
            remap.insert(id.clone(), id.clone());
        } else {
            pending.push(chunk);
        }
    }
    let mut next: HashMap<&[u8; 32], usize> = HashMap::new();
    for (id, hash) in pending {
        let pool = vector_by_text.get(hash).map(Vec::as_slice).unwrap_or(&[]);
        let cursor = next.entry(hash).or_insert(0);
        while pool.get(*cursor).is_some_and(|old| remap.contains_key(old)) {
            *cursor += 1;
        }
        // `None`: text this corpus never held (the chunks #6571 dropped), or
        // more copies than it held vectors for. The ruling's budget forbids
        // embedding here; the #8726 backfill covers it.
        if let Some(old) = pool.get(*cursor) {
            remap.insert(old.clone(), id.clone());
            *cursor += 1;
        }
    }
    remap
}

/// `true` only when `abs` is affirmatively absent from disk.
///
/// Why (#6910): the orphan sweep is the pass's one irreversible step, so it may
/// only run on evidence that the file itself is gone. An `Err` from the
/// existence probe is not that evidence — a permission or I/O fault on the
/// parent directory answers "cannot tell", and `false` here keeps the vectors.
/// What: `tokio::fs::try_exists`, with `Err` folded into "still there".
/// Test: `file_is_gone_answers_no_when_the_probe_cannot_tell` covers the `Err`
/// arm directly; `m005_keeps_the_vectors_of_a_file_it_cannot_extract` and
/// `m005_drops_the_vectors_of_a_file_deleted_from_disk` cover it through `apply`.
async fn file_is_gone(abs: &std::path::Path) -> bool {
    matches!(tokio::fs::try_exists(abs).await, Ok(false))
}

/// Split the pre-pass ids into the ones whose vectors may be dropped and a
/// count of the ones held back.
///
/// Why (#6910): before this split every id no new chunk claimed was dropped,
/// which made "M005 could not read this file" indistinguishable from "this file
/// no longer exists" — and every `.docx`/`.pdf`/`.xlsx` in the corpus took the
/// first branch, because M005 read them as raw UTF-8. One live index fell from
/// 64,517 chunks to 3,526 on its first post-upgrade query.
/// What: an id is retained when [`chunk_id::parse`] resolves its file to one of
/// `unreadable`. An id that will not parse is treated as claimable — the sweep's
/// pre-#6910 behaviour, and no `unreadable` file can own it.
///
/// An unclaimed old id that is also a remap TARGET is skipped too (#9447):
/// Step 4 already re-pointed another vector onto that id and dropped the one
/// it held, so removing it by id would delete the vector just handed on.
/// Test: `m005_keeps_the_vectors_of_a_file_it_cannot_extract`,
/// `orphan_partition_retains_only_unreadable_files`,
/// `claim_vectors_gives_each_duplicate_its_own_vector`.
fn partition_orphans(
    old_ids: &[String],
    remap: &HashMap<String, String>,
    unreadable: &BTreeSet<String>,
) -> (Vec<String>, usize) {
    let targets: std::collections::HashSet<&String> = remap.values().collect();
    let mut orphans = Vec::new();
    let mut retained = 0usize;
    for id in old_ids {
        // #9447: a target's own vector was displaced by the remap; its id now
        // names the vector just re-pointed to it.
        if remap.contains_key(id) || targets.contains(id) {
            continue;
        }
        let held = !unreadable.is_empty()
            && chunk_id::parse(id).is_some_and(|p| unreadable.contains(&p.file));
        if held {
            retained += 1;
        } else {
            orphans.push(id.clone());
        }
    }
    (orphans, retained)
}

/// SHA-256 of a chunk's text — the identity M005 reuses a vector by.
///
/// Why: the ruling reuses an embedding when the text hash is unchanged. Content
/// equality is the only thing that makes an existing vector still correct, and
/// the id cannot express it because the id is positional.
/// What: the raw 32-byte digest, used as a map key (never rendered).
/// Test: `identical_text_hashes_equal`.
fn text_hash(text: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher.finalize().into()
}

/// Resolve the HNSW snapshot path for `index` from the registry-named layout.
///
/// Why (#8438): this used to prefer `<root>/.trusty-search/hnsw.usearch`
/// whenever that FILE existed, so a `colocated=false` index whose repo held
/// another instance's snapshot re-keyed and rewrote that snapshot in the repo.
/// What: `hnsw.usearch` inside the directory the indexer's `StorageLayout`
/// names, through the shared resolver and its write guard.
/// Test: `m005_rewrites_the_registry_named_snapshot_not_the_repo_copy` in
/// `m005::registry_layout_8438_tests`.
// #12402: M006 saves its snapshot to the same path.
pub(super) async fn resolve_hnsw_path(index: &IndexHandle) -> Result<std::path::PathBuf> {
    crate::service::storage_layout::handle_file(index, crate::service::storage_layout::HNSW_FILE)
        .await
        .context("M005: could not resolve the hnsw path")
}
