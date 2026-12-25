//! [`CorpusStore`] chunk and entity CRUD operations.
//!
//! Why: split from the monolithic `store_impl` to keep each file under 500
//! lines. This file owns all chunk/entity upsert, load, delete, and query
//! methods — nothing else.
//! What: `impl CorpusStore` block covering `upsert_chunks`, `upsert_entities`,
//! `upsert_batch`, `list_indexed_files`, `list_chunk_ids`, `delete_file_hash_entries`,
//! `delete_chunks`, `delete_entities`, `load_all_chunks`, `get_chunks`,
//! `load_all_entities`, `chunk_count`, and `db`.
//! Test: covered by the `tests` submodule.

use anyhow::{Context, Result};
use redb::{Database, ReadableDatabase, ReadableTable, ReadableTableMetadata};

use super::change_stamp::stamp_change;
use super::store_impl::CorpusStore;
use super::tables::{CHUNKS_TABLE, ENTITIES_TABLE, FILE_HASHES_TABLE};
use crate::core::chunker::RawChunk;
use crate::core::entity::RawEntity;

/// One planned absolute → root-relative rewrite (#7923).
///
/// Why: the decision to apply it is taken inside the write transaction, so it
/// must carry what the row looked like when it was planned.
/// What: the source key, the source row's `file` at planning time, and the
/// rewritten chunk (`chunk.id == old_id` for an in-place `file` rewrite). The
/// planned source row is `chunk` with `old_id`/`old_file` put back.
#[derive(Debug, Clone)]
pub struct PathRewrite {
    pub old_id: String,
    pub old_file: String,
    pub chunk: RawChunk,
}

/// True when `current` is exactly the row `rw` was planned from (#7923).
///
/// Why: comparing only `file` let a row whose content was updated under the
/// same id and path be replaced by the stale planned chunk.
/// What: `current` with the planned `id`/`file` must serialize to the same
/// bytes as `rw.chunk`, and its own `id`/`file` must be the planned source.
/// `RawChunk` has no `PartialEq`, and both sides pass through the same serde
/// derive, so the byte comparison covers every field.
/// Test: `migration::relativize::tests::rows_updated_in_place_after_the_load_keep_their_new_content`.
fn row_matches_plan(mut current: RawChunk, rw: &PathRewrite) -> bool {
    if current.id != rw.old_id || current.file != rw.old_file {
        return false;
    }
    current.id.clone_from(&rw.chunk.id);
    current.file.clone_from(&rw.chunk.file);
    match (serde_json::to_vec(&current), serde_json::to_vec(&rw.chunk)) {
        (Ok(now), Ok(planned)) => now == planned,
        _ => false,
    }
}

/// What [`CorpusStore::apply_path_rewrites`] committed (#7923).
///
/// Why: a declined rewrite must be visible as a count, never a silent drop.
/// What: rows rewritten; source ids kept because their target id was held;
/// rewrites skipped because the source row changed or vanished since planning.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PathRewriteOutcome {
    pub rewritten: usize,
    pub kept_on_collision: Vec<String>,
    pub skipped_changed: usize,
}

impl CorpusStore {
    /// Empty the `chunks` and `entities` tables in one transaction (#6581).
    ///
    /// Why: M005 rebuilds an index's primary keys, so it has to start from an
    /// empty corpus — re-ingesting new keys on top of the old rows would leave
    /// both, and `commit_parsed_batch`'s cap pre-filter would count the corpus
    /// twice. `delete_chunks` cannot serve this: it needs the id list, and the
    /// in-memory chunk map an indexer holds is not guaranteed to be populated,
    /// so a caller deriving ids from it can silently delete nothing.
    /// What: `retain(false)` over both tables in a single write transaction, so
    /// a reader never observes a half-emptied corpus. Idempotent.
    /// Test: `core::migration::m005::tests::m005_rechunks_the_whole_corpus`.
    pub fn clear_chunks_and_entities(&self) -> Result<()> {
        let order = self.change_order();
        let txn = self.db().begin_write().context("begin corpus clear txn")?;
        {
            let mut chunks = txn.open_table(CHUNKS_TABLE)?;
            chunks.retain(|_, _| false).context("clear chunks")?;
            let mut entities = txn.open_table(ENTITIES_TABLE)?;
            entities.retain(|_, _| false).context("clear entities")?;
        }
        stamp_change(&txn)?; // #14194
        txn.commit().context("commit corpus clear txn")?;
        order.cleared(self);
        Ok(())
    }

    /// Upsert a batch of chunks in a single redb write transaction.
    ///
    /// Why: a batch commit (`commit_parsed_batch`) lands up to a few hundred
    /// chunks at once. One transaction per batch keeps the write amplification
    /// proportional to the batch size, not the whole corpus, and makes the
    /// batch atomic — a crash mid-commit rolls the whole batch back.
    /// What: serializes each [`RawChunk`] with `serde_json` and inserts it
    /// under its `id`. Existing ids are overwritten (upsert semantics).
    /// Test: `roundtrip` writes then reads; `delete_removes_chunk` re-upserts.
    pub fn upsert_chunks(&self, chunks: &[RawChunk]) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let order = self.change_order();
        let txn = self.db.begin_write().context("begin chunk upsert txn")?;
        {
            let mut table = txn.open_table(CHUNKS_TABLE)?;
            for chunk in chunks {
                let bytes = serde_json::to_vec(chunk)
                    .with_context(|| format!("serialize chunk {}", chunk.id))?;
                table
                    .insert(chunk.id.as_str(), bytes.as_slice())
                    .with_context(|| format!("insert chunk {}", chunk.id))?;
            }
        }
        let step = stamp_change(&txn)?; // #14194
        txn.commit().context("commit chunk upsert txn")?;
        order.upserted(self, step, chunks);
        Ok(())
    }

    /// Upsert a batch of per-file entity lists in a single write transaction.
    ///
    /// Why: entity lists are committed alongside chunks; sharing the same
    /// one-txn-per-batch discipline keeps both tables consistent on a crash.
    /// What: serializes each `Vec<RawEntity>` and inserts it under its file
    /// path key.
    /// Test: `roundtrip` exercises this alongside `upsert_chunks`.
    pub fn upsert_entities(&self, entities: &[(String, Vec<RawEntity>)]) -> Result<()> {
        if entities.is_empty() {
            return Ok(());
        }
        let txn = self.db.begin_write().context("begin entity upsert txn")?;
        {
            let mut table = txn.open_table(ENTITIES_TABLE)?;
            for (file, ents) in entities {
                let bytes = serde_json::to_vec(ents)
                    .with_context(|| format!("serialize entities for {file}"))?;
                table
                    .insert(file.as_str(), bytes.as_slice())
                    .with_context(|| format!("insert entities for {file}"))?;
            }
        }
        txn.commit().context("commit entity upsert txn")?;
        Ok(())
    }

    /// Upsert a batch of chunks **and** their per-file entity lists in a
    /// single redb write transaction (issue #29).
    ///
    /// Why: `upsert_chunks` and `upsert_entities` each opened their own
    /// `begin_write()` transaction. A crash (or SIGTERM) landing between the
    /// two commits left the chunk corpus and the symbol-graph entity table
    /// inconsistent — a warm-boot would rehydrate chunks that the entity table
    /// no longer described, or vice versa. Folding both tables into one
    /// transaction makes the whole batch (chunks + entities) atomic: a crash
    /// either rolls back the entire batch or commits all of it.
    /// What: opens one write transaction, inserts every [`RawChunk`] into
    /// `CHUNKS_TABLE` and every per-file `Vec<RawEntity>` into `ENTITIES_TABLE`
    /// under that transaction, then commits once. Both table handles are
    /// dropped (inner scope closed) before `commit()` — redb requires every
    /// table opened in a write txn to be dropped before the txn can commit.
    /// Empty inputs on **both** sides are a no-op (no transaction opened); a
    /// non-empty input on either side still writes the other table even when
    /// it is empty, so callers get one consistent commit point.
    /// Test: `batch_upsert_is_atomic_roundtrip` writes chunks + entities via
    /// this method and reads them back from a reopened store.
    pub fn upsert_batch(
        &self,
        chunks: &[RawChunk],
        entities: &[(String, Vec<RawEntity>)],
    ) -> Result<()> {
        if chunks.is_empty() && entities.is_empty() {
            return Ok(());
        }
        let order = self.change_order();
        let txn = self.db.begin_write().context("begin batch upsert txn")?;
        {
            // Single atomic transaction covering both tables. Table handles
            // live only inside this scope so they are dropped before commit.
            let mut chunks_tbl = txn
                .open_table(CHUNKS_TABLE)
                .context("open chunks table for batch upsert")?;
            for chunk in chunks {
                let bytes = serde_json::to_vec(chunk)
                    .with_context(|| format!("serialize chunk {}", chunk.id))?;
                chunks_tbl
                    .insert(chunk.id.as_str(), bytes.as_slice())
                    .with_context(|| format!("insert chunk {}", chunk.id))?;
            }
            let mut entities_tbl = txn
                .open_table(ENTITIES_TABLE)
                .context("open entities table for batch upsert")?;
            for (file, ents) in entities {
                let bytes = serde_json::to_vec(ents)
                    .with_context(|| format!("serialize entities for {file}"))?;
                entities_tbl
                    .insert(file.as_str(), bytes.as_slice())
                    .with_context(|| format!("insert entities for {file}"))?;
            }
        }
        // #14194: a batch of entities alone changes no chunk.
        let step = match chunks {
            [] => None,
            _ => Some(stamp_change(&txn)?),
        };
        txn.commit().context("commit batch upsert txn")?;
        if let Some(step) = step {
            order.upserted(self, step, chunks);
        }
        Ok(())
    }

    /// Apply absolute → root-relative path rewrites in one write transaction
    /// (#7923).
    ///
    /// Why: the rewrite used to decide collisions from a load and then upsert
    /// and delete in two transactions. A row written after the load was
    /// overwritten with stale content, a crash between the two left duplicates,
    /// and a concurrent write made a before/after count comparison report lost
    /// rows that were not lost.
    /// What: see [`Self::apply_path_rewrites_with`], called with a no-op hook.
    /// Test: `migration::relativize::tests::rows_written_after_the_load_are_never_overwritten`.
    pub fn apply_path_rewrites(&self, rewrites: &[PathRewrite]) -> Result<PathRewriteOutcome> {
        self.apply_path_rewrites_with(rewrites, |_| Ok(()))
    }

    /// [`Self::apply_path_rewrites`] with a hook run after every move is staged
    /// and before the row count is verified.
    ///
    /// Why: the count check and the abort-on-failure contract need a test that
    /// can fault the transaction from inside; redb offers no other seam.
    /// What: inside one write transaction, per rewrite: skip it when the source
    /// row is gone or differs in any field from the row it was planned from
    /// (changed since the load — see [`row_matches_plan`]);
    /// keep the source and report `old_id` when the target id is held by any
    /// row now; otherwise insert the rewritten chunk and remove `old_id` (or
    /// overwrite in place when the id is unchanged). Then run `before_verify`,
    /// compare the table length with its value at the start of the
    /// transaction, and commit only when equal. Any `Err` drops the
    /// transaction, so nothing is committed.
    /// Test: `migration::relativize::tests::failed_rewrite_commits_nothing_and_retry_converges`,
    /// `migration::relativize::tests::rows_updated_in_place_after_the_load_keep_their_new_content`.
    pub(crate) fn apply_path_rewrites_with<F>(
        &self,
        rewrites: &[PathRewrite],
        before_verify: F,
    ) -> Result<PathRewriteOutcome>
    where
        F: FnOnce(&mut redb::Table<'_, &'static str, &'static [u8]>) -> Result<()>,
    {
        let mut outcome = PathRewriteOutcome::default();
        if rewrites.is_empty() {
            return Ok(outcome);
        }
        let order = self.change_order();
        let txn = self.db.begin_write().context("begin path rewrite txn")?;
        let (mut left, mut written) = (Vec::new(), Vec::new());
        {
            let mut table = txn.open_table(CHUNKS_TABLE)?;
            let before = table.len().context("count chunks before rewrite")?;
            for rw in rewrites {
                // #7923: decide against the rows as they are now, inside the txn.
                let current = match table.get(rw.old_id.as_str())? {
                    Some(v) => serde_json::from_slice::<RawChunk>(v.value()).ok(),
                    None => None,
                };
                if !current.is_some_and(|c| row_matches_plan(c, rw)) {
                    outcome.skipped_changed += 1;
                    continue;
                }
                let moves_key = rw.chunk.id != rw.old_id;
                if moves_key && table.get(rw.chunk.id.as_str())?.is_some() {
                    outcome.kept_on_collision.push(rw.old_id.clone());
                    continue;
                }
                let bytes = serde_json::to_vec(&rw.chunk)
                    .with_context(|| format!("serialize chunk {}", rw.chunk.id))?;
                table
                    .insert(rw.chunk.id.as_str(), bytes.as_slice())
                    .with_context(|| format!("insert chunk {}", rw.chunk.id))?;
                if moves_key {
                    table
                        .remove(rw.old_id.as_str())
                        .with_context(|| format!("remove chunk {}", rw.old_id))?;
                }
                if moves_key {
                    left.push(rw.old_id.clone());
                }
                written.push(&rw.chunk);
                outcome.rewritten += 1;
            }
            before_verify(&mut table)?;
            let after = table.len().context("count chunks after rewrite")?;
            // #7923: every move inserts one key and removes a different one. A
            // changed count means a row would be lost — abort, commit nothing.
            anyhow::ensure!(
                after == before,
                "path rewrite would change the chunk count from {before} to {after}; \
                 aborted without committing (#7923)"
            );
        }
        let step = stamp_change(&txn)?; // #14194
        txn.commit().context("commit path rewrite txn")?;
        order.moved(self, step, &left, &written);
        Ok(outcome)
    }

    /// Return the distinct set of file paths present in the chunk corpus.
    ///
    /// Why: the non-force reindex prune pass (issue #848) needs to compare the
    /// walked file set against what is stored in the corpus so it can identify
    /// files that were deleted from disk but whose stale chunks were carried
    /// forward by `copy_all_from`. Only the STAGING corpus is queried (after
    /// carryover and after all batch writes), so the result reflects the full
    /// committed state that will be promoted.
    /// What: opens a read transaction and collects every distinct `RawChunk.file`
    /// value. Each row decodes ONLY its `file` field — #8266: grep lists files
    /// this way on a cold index, and decoding every chunk body to read one
    /// field is the cost it avoids. Rows whose `file` cannot be read are
    /// skipped with a `warn` to match `load_all_chunks`'s tolerance.
    /// Test: `list_indexed_files_returns_distinct_paths`,
    /// `a_cold_narrow_grep_does_not_materialize_the_corpus`.
    pub fn list_indexed_files(&self) -> Result<Vec<String>> {
        use std::collections::HashSet;
        /// The one field of a `RawChunk` row this listing needs.
        #[derive(serde::Deserialize)]
        struct FileField<'a> {
            #[serde(borrow)]
            file: std::borrow::Cow<'a, str>,
        }
        let txn = self.db.begin_read().context("begin list_files read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        let mut seen: HashSet<String> = HashSet::new();
        for entry in table.iter().context("iterate chunks for list_files")? {
            let (key, value) = entry.context("read chunk row for list_files")?;
            match serde_json::from_slice::<FileField<'_>>(value.value()) {
                Ok(row) => {
                    if !seen.contains(row.file.as_ref()) {
                        seen.insert(row.file.into_owned());
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "corpus: skipping corrupt chunk row '{}' in list_indexed_files ({e})",
                        key.value()
                    );
                }
            }
        }
        Ok(seen.into_iter().collect())
    }

    /// Return every chunk id present in the corpus, keys only.
    ///
    /// Why (#7004): a force reindex promotes a corpus that was staged EMPTY, so
    /// the promoted rows are the whole truth about what the index holds. The
    /// indexer's warm chunk map is not rebuilt by that promotion, and both
    /// `embed_deferred_chunks_gated` and `flush_corpus_to_disk` enumerate the
    /// warm map — so a chunk the rebuild dropped comes back as a vector, and
    /// then as a redb row on the next graceful shutdown. Reconciling needs the
    /// promoted id set, and `list_indexed_files` cannot serve it: it answers
    /// file paths, which cannot distinguish two chunks of one surviving file.
    /// What: iterates `CHUNKS_TABLE` and collects the KEYS. No row is
    /// deserialised, so a corrupt value cannot make an id invisible — the id
    /// still exists in the corpus and must still be retained.
    /// Test: `list_chunk_ids_returns_every_key` below;
    /// `service::reindex::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file`
    /// covers the reconciliation it feeds.
    ///
    /// The set this returns is a SNAPSHOT. A concurrent write can add a row the
    /// moment it is taken, so a caller acting on the absence of an id must
    /// re-confirm with [`Self::existing_chunk_ids`] before destroying anything.
    pub fn list_chunk_ids(&self) -> Result<std::collections::HashSet<String>> {
        let txn = self
            .db
            .begin_read()
            .context("begin list_chunk_ids read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        let mut ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for entry in table.iter().context("iterate chunks for list_chunk_ids")? {
            let (key, _) = entry.context("read chunk row for list_chunk_ids")?;
            ids.insert(key.value().to_string());
        }
        Ok(ids)
    }

    /// Of `ids`, return those that have a row in the corpus right now.
    ///
    /// Why (#7004): [`Self::list_chunk_ids`] is a snapshot, and the force
    /// reconciliation acts on ids ABSENT from it — a destructive decision. A
    /// concurrent `index_file` commits its redb row BEFORE its warm-map insert
    /// (`core::indexer::ingest::commit`), so an id that entered the warm map
    /// after the snapshot already has its row here. Re-confirming immediately
    /// before the drop therefore turns that interleaving into a no-op instead
    /// of unsearchable data.
    /// What: one read transaction, one point lookup per id, keys only. Empty
    /// input is a no-op returning an empty set.
    /// Test: `existing_chunk_ids_reports_only_rows_that_exist` below;
    /// `service::reindex::prune_tests::force_reconcile_keeps_a_chunk_written_after_the_id_snapshot`
    /// covers the interleaving it exists for.
    pub fn existing_chunk_ids(&self, ids: &[String]) -> Result<std::collections::HashSet<String>> {
        let mut present: std::collections::HashSet<String> = std::collections::HashSet::new();
        if ids.is_empty() {
            return Ok(present);
        }
        let txn = self
            .db
            .begin_read()
            .context("begin existing_chunk_ids read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        for id in ids {
            if table
                .get(id.as_str())
                .context("read chunk row for existing_chunk_ids")?
                .is_some()
            {
                present.insert(id.clone());
            }
        }
        Ok(present)
    }

    /// Delete `FILE_HASHES_TABLE` entries for the given file paths in one
    /// write transaction (issue #848 prune pass).
    ///
    /// Why: when a file is deleted from disk and its stale chunks are pruned
    /// from the staging corpus, the persisted file-hash entry must also be
    /// removed. Without this, the next reindex would load the stale hash,
    /// think the (now-absent) file is unchanged, and not re-index it — leaving
    /// the next promoted corpus with no chunks for a file that no longer exists.
    /// What: removes each path from `FILE_HASHES_TABLE`; unknown paths are
    /// silently ignored (idempotent). Empty input is a no-op.
    /// Test: covered transitively by `prune_deleted_files_removes_hashes` in
    /// `service::reindex::tests`.
    pub fn delete_file_hash_entries(&self, files: &[String]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let txn = self
            .db
            .begin_write()
            .context("begin file_hash delete txn")?;
        {
            let mut tbl = txn
                .open_table(FILE_HASHES_TABLE)
                .context("open file_hashes table for delete")?;
            for file in files {
                tbl.remove(file.as_str())
                    .with_context(|| format!("delete file hash entry for {file}"))?;
            }
        }
        txn.commit().context("commit file_hash delete txn")?;
        Ok(())
    }

    /// Delete a set of chunk ids in one write transaction.
    ///
    /// Why: `remove_file` / `remove_chunk_ids_committed` must evict from the durable store
    /// too, or a restart would resurrect deleted chunks.
    /// What: removes each id from `CHUNKS_TABLE`; unknown ids are a silent
    /// no-op (idempotent delete), matching the in-memory `HashMap::remove`.
    /// Test: `delete_removes_chunk`.
    pub fn delete_chunks(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let order = self.change_order();
        let txn = self.db.begin_write().context("begin chunk delete txn")?;
        {
            let mut table = txn.open_table(CHUNKS_TABLE)?;
            for id in ids {
                table
                    .remove(id.as_str())
                    .with_context(|| format!("delete chunk {id}"))?;
            }
        }
        let step = stamp_change(&txn)?; // #14194
        txn.commit().context("commit chunk delete txn")?;
        order.moved(self, step, ids, &[]);
        Ok(())
    }

    /// Delete one file's chunk rows and its file-hash row in one write
    /// transaction (#11096).
    ///
    /// Why: a delete in two transactions could leave the chunks gone and the
    /// hash kept. The next reindex then skips the unchanged file as unchanged,
    /// and it never comes back.
    /// What: removes each id from `CHUNKS_TABLE` and `file` from
    /// `FILE_HASHES_TABLE`, then commits once. Unknown ids or an unknown path
    /// are a no-op. Any error before the commit aborts the transaction, so
    /// neither table changes.
    /// Test: `delete_file_rows_removes_chunks_and_hash_together_11096`,
    /// `delete_file_rows_fault_before_commit_changes_neither_table_11096`.
    pub fn delete_file_rows(&self, ids: &[String], file: &str) -> Result<()> {
        self.delete_file_rows_txn(ids, file, false)
    }

    /// [`Self::delete_file_rows`] that fails after both removes and before
    /// the commit: the #11096 fault seam.
    #[cfg(test)]
    pub(crate) fn delete_file_rows_failing_before_commit(
        &self,
        ids: &[String],
        file: &str,
    ) -> Result<()> {
        self.delete_file_rows_txn(ids, file, true)
    }

    fn delete_file_rows_txn(
        &self,
        ids: &[String],
        file: &str,
        fail_before_commit: bool,
    ) -> Result<()> {
        let order = self.change_order();
        let txn = self
            .db
            .begin_write()
            .context("begin file rows delete txn")?;
        {
            let mut chunks = txn.open_table(CHUNKS_TABLE)?;
            for id in ids {
                chunks
                    .remove(id.as_str())
                    .with_context(|| format!("delete chunk {id}"))?;
            }
            let mut hashes = txn
                .open_table(FILE_HASHES_TABLE)
                .context("open file_hashes table for delete")?;
            hashes
                .remove(file)
                .with_context(|| format!("delete file hash entry for {file}"))?;
        }
        if fail_before_commit {
            txn.abort().context("abort file rows delete txn")?;
            anyhow::bail!("injected file-hash delete failure before commit (#11096 test seam)");
        }
        let step = stamp_change(&txn)?; // #14194
        txn.commit().context("commit file rows delete txn")?;
        order.moved(self, step, ids, &[]);
        Ok(())
    }

    /// Delete a per-file entity list. Idempotent.
    ///
    /// Why: `remove_file` drops the file's entities; the durable store must
    /// follow or the symbol graph would rebuild stale symbols on restart.
    /// What: removes the file key from `ENTITIES_TABLE`.
    /// Test: covered indirectly by `delete_removes_chunk` (same txn shape).
    pub fn delete_entities(&self, file: &str) -> Result<()> {
        let txn = self.db.begin_write().context("begin entity delete txn")?;
        {
            let mut table = txn.open_table(ENTITIES_TABLE)?;
            table
                .remove(file)
                .with_context(|| format!("delete entities for {file}"))?;
        }
        txn.commit().context("commit entity delete txn")?;
        Ok(())
    }

    /// Load every chunk in the corpus into a `Vec`.
    ///
    /// Why: the warm-boot path rehydrates the in-memory `HashMap` (and rebuilds
    /// BM25 + the symbol graph) from this. A streaming iterator would avoid the
    /// transient `Vec`, but the caller already needs an owned `RawChunk` per
    /// entry to insert into the map, so the `Vec` is not extra peak RAM beyond
    /// the map itself.
    /// What: opens a read transaction, walks `CHUNKS_TABLE`, and deserializes
    /// each value. A single corrupt row is skipped with a `warn` rather than
    /// failing the whole load — one bad chunk must not brick the daemon.
    /// Test: `roundtrip`.
    pub fn load_all_chunks(&self) -> Result<Vec<RawChunk>> {
        let txn = self.db.begin_read().context("begin chunk read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter().context("iterate chunks table")? {
            let (key, value) = entry.context("read chunk row")?;
            match serde_json::from_slice::<RawChunk>(value.value()) {
                Ok(chunk) => out.push(chunk),
                Err(e) => {
                    tracing::warn!("corpus: skipping corrupt chunk row '{}' ({e})", key.value())
                }
            }
        }
        Ok(out)
    }

    /// Batch point-read a set of chunks by `chunk_id`.
    ///
    /// Why: the search hot path reads top-k chunk text straight out of redb at
    /// materialization time, letting the daemon drop the in-memory
    /// `HashMap<String, RawChunk>` from the query path entirely. redb values
    /// are mmap-backed, so a point lookup is served from the OS page cache
    /// rather than process heap, cutting steady-state RSS significantly.
    /// What: opens a single redb read transaction and fetches each requested
    /// id. Missing ids are skipped (not an error); corrupt rows are skipped
    /// with a `warn`. The returned `Vec` preserves the input `ids` order for
    /// the ids that were found.
    /// Test: `get_chunks_batch_reads_subset` round-trips a corpus and asserts
    /// only the requested ids come back, in order, with missing ids skipped.
    pub fn get_chunks(&self, ids: &[&str]) -> Result<Vec<RawChunk>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let txn = self.db.begin_read().context("begin chunk point-read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(value) = table
                .get(*id)
                .with_context(|| format!("point-read chunk {id}"))?
            else {
                tracing::warn!("corpus: chunk '{id}' not found in redb — skipping");
                continue;
            };
            match serde_json::from_slice::<RawChunk>(value.value()) {
                Ok(chunk) => out.push(chunk),
                Err(e) => {
                    tracing::warn!("corpus: skipping corrupt chunk row '{id}' ({e})")
                }
            }
        }
        Ok(out)
    }

    /// Cursor-paginate the chunk corpus in ascending `chunk_id` key order
    /// (issue #1325).
    ///
    /// Why: deep offset pagination (`GET /indexes/{id}/chunks?offset=304000`)
    /// previously loaded the *entire* corpus into memory and re-sorted it on
    /// every page request — O(N log N) per page, which times out (and 502s
    /// behind a proxy) on large indexes. redb's `CHUNKS_TABLE` is a B-tree
    /// keyed by `chunk_id`, so a `range(after..)` is an indexed seek: O(log N)
    /// to position the cursor plus O(page) to read. Paging forward by passing
    /// the previous page's last id as `after` is therefore O(page) per call
    /// instead of O(offset).
    /// What: opens a read transaction and walks `CHUNKS_TABLE` starting
    /// *strictly after* `after` (when `Some`) or from the first key (when
    /// `None`), deserialising up to `limit` rows. The cursor is exclusive and
    /// need not be an exact stored key — redb seeks to the next-greater key, so
    /// a client may pass back any opaque string and still resume correctly.
    /// Corrupt rows are skipped with a `warn`, matching `load_all_chunks`.
    /// `limit == 0` returns an empty `Vec` without opening the table iterator.
    /// Test: `chunks_after_cursor_seeks_and_pages_in_key_order`.
    pub fn chunks_after(&self, after: Option<&str>, limit: usize) -> Result<Vec<RawChunk>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        use std::ops::Bound;
        let txn = self
            .db
            .begin_read()
            .context("begin chunk cursor read txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        // Exclusive lower bound on the cursor id; unbounded upper end. redb
        // walks the B-tree from the seek point, so we never touch the rows
        // before `after`.
        let lower = match after {
            Some(cursor) => Bound::Excluded(cursor),
            None => Bound::Unbounded,
        };
        let mut out = Vec::with_capacity(limit);
        let range = table
            .range::<&str>((lower, Bound::Unbounded))
            .context("range chunks table by cursor")?;
        for entry in range {
            let (key, value) = entry.context("read chunk row in cursor page")?;
            match serde_json::from_slice::<RawChunk>(value.value()) {
                Ok(chunk) => out.push(chunk),
                Err(e) => {
                    tracing::warn!(
                        "corpus: skipping corrupt chunk row '{}' in cursor page ({e})",
                        key.value()
                    )
                }
            }
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Load every per-file entity list.
    ///
    /// Why: counterpart of [`Self::load_all_chunks`] for the entities table;
    /// the warm-boot path needs both to rebuild the symbol graph.
    /// What: walks `ENTITIES_TABLE`, deserializing each `Vec<RawEntity>`. A
    /// corrupt row is skipped with a `warn`.
    /// Test: `roundtrip`.
    pub fn load_all_entities(&self) -> Result<Vec<(String, Vec<RawEntity>)>> {
        let txn = self.db.begin_read().context("begin entity read txn")?;
        let table = txn.open_table(ENTITIES_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter().context("iterate entities table")? {
            let (key, value) = entry.context("read entity row")?;
            let file = key.value().to_string();
            match serde_json::from_slice::<Vec<RawEntity>>(value.value()) {
                Ok(ents) => out.push((file, ents)),
                Err(e) => {
                    tracing::warn!("corpus: skipping corrupt entity row '{file}' ({e})")
                }
            }
        }
        Ok(out)
    }

    /// Number of chunks currently stored.
    ///
    /// Why: lets the warm-boot path log a count and lets callers cheaply check
    /// "is the durable corpus empty?" (first-run / post-upgrade case) without
    /// materializing every row.
    /// What: returns `CHUNKS_TABLE.len()`.
    /// Test: `roundtrip` asserts the count after upsert.
    pub fn chunk_count(&self) -> Result<usize> {
        let txn = self.db.begin_read().context("begin count txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        Ok(table.len().context("count chunks")? as usize)
    }

    /// Borrow the underlying `redb::Database` (issue #41 phase 2).
    ///
    /// Why: the `SymbolGraph` persistence helpers (`save_to_corpus`,
    /// `load_from_corpus`, …) need direct access to the KG tables that live
    /// alongside the chunk corpus in the same redb file. Exposing the
    /// `Database` here means we don't duplicate the file-open dance on every
    /// graph save and avoids opening a second .redb file per index.
    /// What: returns a borrow of `self.db`. Callers can begin read/write
    /// transactions against the KG tables exported as
    /// `pub(crate) const KG_*_TABLE` in this module.
    /// Test: covered indirectly by every `SymbolGraph::*_corpus` test.
    #[allow(dead_code)]
    pub(crate) fn db(&self) -> &Database {
        &self.db
    }
}
