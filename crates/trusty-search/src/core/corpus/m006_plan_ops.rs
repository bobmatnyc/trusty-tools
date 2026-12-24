//! The outstanding-M006-pass marker in a corpus's `_meta` table, the one
//! transaction that deletes a planned file's stale rows, and the list of the
//! files M006 kept (#12402).
//!
//! Why: M006 deletes rows in batches. A pass that stops between batches must
//! be finished, not re-planned from a corpus it already changed, so the plan
//! is written before the first delete and removed after the last step.
//! What: read, write and remove the bytes under `META_KEY_M006_PLAN`, each in
//! one redb transaction. Parsing belongs to `core::migration::m006::plan`.
//! `delete_proven_stale_rows` checks the proof and deletes in one commit.
//! `keep_m006_files`, `settle_m006_files` and `count_m006_kept` own the
//! `m006_kept_files` table.
//! Test: `m006_plan_roundtrips_through_the_corpus_meta_table`,
//! `the_kept_file_count_survives_a_restart_and_falls_at_a_reindex`.

use anyhow::{Context, Result};
use redb::{ReadableDatabase, ReadableTable};

use super::store_impl::CorpusStore;
use super::tables::{CHUNKS_TABLE, FILE_HASHES_TABLE, M006_KEPT_TABLE};
use crate::core::chunker::RawChunk;
use crate::core::migration::m006::plan::{rows_digest, PlanFile};
use crate::core::migration::{META_KEY_M006_PLAN, META_TABLE};

/// The [`rows_digest`] of the stored rows of `ids`, in that order; `None` when
/// a row is absent or does not parse. A failed read is an `Err`.
fn stored_digest<'a>(
    chunks: &redb::Table<'_, &'static str, &'static [u8]>,
    ids: impl Iterator<Item = &'a String>,
) -> Result<Option<String>> {
    let mut rows: Vec<(&str, String)> = Vec::new();
    for id in ids {
        let Some(row) = chunks.get(id.as_str()).context("read chunk row")? else {
            return Ok(None);
        };
        let Ok(chunk) = serde_json::from_slice::<RawChunk>(row.value()) else {
            return Ok(None);
        };
        rows.push((id.as_str(), chunk.content));
    }
    rows_digest(&rows).map(Some)
}

impl CorpusStore {
    /// Delete `file`'s stale rows if they are still proven stale.
    ///
    /// Why: every writer of a file forgets its hash before it changes its
    /// rows, so the recorded hash and the replacement rows, read in the same
    /// transaction as the delete, prove which revision is stored. A file with
    /// no matching hash is proven by the text of its rows instead.
    /// What: `Ok(false)`, with nothing changed, unless the proof still holds:
    /// with no `rows_digest`, the recorded hash is the plan's and every row of
    /// `replaced_by` is stored; with one, the text of `replaced_by` and
    /// `stale` is what the plan read. Otherwise deletes `stale`. The hash row
    /// goes too after a proof by text or when `recheck` is set, and the file
    /// is listed as kept exactly when `recheck` is set. Safe to repeat: an
    /// absent id is a no-op, and a file proven by text whose stale rows are
    /// all gone was finished by an earlier run, so nothing is written.
    /// Test: `a_resumed_plan_keeps_a_row_whose_replacement_is_gone`,
    /// `a_partly_pruned_file_is_finished_by_the_next_reindex`,
    /// `a_row_rewritten_after_the_proof_by_content_keeps_the_file`,
    /// `a_delete_by_content_resumes_after_a_failed_vector_drop`.
    pub(crate) fn delete_proven_stale_rows(&self, file: &PlanFile) -> Result<bool> {
        let txn = self
            .db
            .begin_write()
            .context("begin stale row delete txn")?;
        {
            let mut chunks = txn.open_table(CHUNKS_TABLE)?;
            let mut hashes = txn.open_table(FILE_HASHES_TABLE)?;
            let mut kept = txn.open_table(M006_KEPT_TABLE)?;
            if let Some(planned) = &file.rows_digest {
                let mut left = false;
                for id in &file.stale {
                    left |= chunks.get(id.as_str()).context("read chunk row")?.is_some();
                }
                if !left {
                    return Ok(true);
                }
                let rows = file.replaced_by.iter().chain(&file.stale);
                if stored_digest(&chunks, rows)?.as_ref() != Some(planned) {
                    return Ok(false);
                }
            } else {
                let recorded = hashes
                    .get(file.path.as_str())
                    .context("read file hash")?
                    .is_some_and(|h| h.value() == file.content_hash.as_bytes());
                if !recorded {
                    return Ok(false);
                }
                for id in &file.replaced_by {
                    if chunks.get(id.as_str()).context("read chunk row")?.is_none() {
                        return Ok(false);
                    }
                }
            }
            for id in &file.stale {
                chunks
                    .remove(id.as_str())
                    .with_context(|| format!("delete chunk {id}"))?;
            }
            if file.recheck || file.rows_digest.is_some() {
                hashes
                    .remove(file.path.as_str())
                    .context("delete file hash")?;
            }
            if file.recheck {
                kept.insert(file.path.as_str(), b"".as_slice())
                    .context("list kept file")?;
            } else {
                kept.remove(file.path.as_str())
                    .context("unlist a kept file")?;
            }
        }
        txn.commit().context("commit stale row delete txn")?;
        Ok(true)
    }

    /// List `files` as kept by M006 and drop their hash rows, in one
    /// transaction (#12402).
    ///
    /// Why: with its hash gone the next reindex re-chunks the file whatever
    /// its content then is. One commit, so no file is counted without that.
    /// What: `replace` empties the list first; a new plan states it in full.
    /// Test: `the_kept_file_count_survives_a_restart_and_falls_at_a_reindex`.
    pub(crate) fn keep_m006_files(&self, files: &[String], replace: bool) -> Result<()> {
        let txn = self.db.begin_write().context("begin m006 kept txn")?;
        {
            let mut kept = txn.open_table(M006_KEPT_TABLE)?;
            let mut hashes = txn.open_table(FILE_HASHES_TABLE)?;
            if replace {
                kept.retain(|_, _| false).context("empty the kept list")?;
            }
            for file in files {
                kept.insert(file.as_str(), b"".as_slice())
                    .with_context(|| format!("list kept file {file}"))?;
                hashes
                    .remove(file.as_str())
                    .with_context(|| format!("delete file hash entry for {file}"))?;
            }
        }
        txn.commit().context("commit m006 kept txn")?;
        Ok(())
    }

    /// Take `files` off the M006 kept list: their rows were replaced (#12402).
    ///
    /// What: writes nothing when the list is empty or absent.
    /// Test: `a_rescan_of_a_kept_file_lowers_the_count`.
    pub(crate) fn settle_m006_files(&self, files: &[String]) -> Result<()> {
        if self.count_m006_kept()? == 0 {
            return Ok(());
        }
        let txn = self.db.begin_write().context("begin m006 settle txn")?;
        {
            let mut kept = txn.open_table(M006_KEPT_TABLE)?;
            for file in files {
                kept.remove(file.as_str())
                    .with_context(|| format!("unlist kept file {file}"))?;
            }
        }
        txn.commit().context("commit m006 settle txn")?;
        Ok(())
    }

    /// How many files M006 kept unproven and nothing re-indexed since (#12402).
    ///
    /// What: a listed file counts while it has a chunk row and no recorded
    /// hash; an empty (withheld) hash is none. Every reindex of a file records
    /// its hash, and a prune takes its rows. No table is 0.
    /// Test: `the_kept_file_count_survives_a_restart_and_falls_at_a_reindex`.
    pub(crate) fn count_m006_kept(&self) -> Result<usize> {
        let txn = self.db.begin_read().context("begin m006 kept read txn")?;
        let kept = match txn.open_table(M006_KEPT_TABLE) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(0),
            Err(e) => return Err(anyhow::anyhow!("open m006_kept_files table: {e}")),
        };
        let hashes = txn.open_table(FILE_HASHES_TABLE)?;
        let chunks = txn.open_table(CHUNKS_TABLE)?;
        let mut count = 0;
        for entry in kept.iter().context("iterate m006_kept_files")? {
            let (key, _) = entry.context("read m006_kept_files row")?;
            let hash = hashes.get(key.value()).context("read file hash")?;
            if hash.is_some_and(|h| !h.value().is_empty()) {
                continue;
            }
            // Every chunk id is its file, a colon, then the rest.
            let prefix = format!("{}:", key.value());
            let mut rows = chunks
                .range::<&str>(prefix.as_str()..)
                .context("range chunks")?;
            if let Some(row) = rows.next() {
                let (id, _) = row.context("read chunk row")?;
                count += usize::from(id.value().starts_with(&prefix));
            }
        }
        Ok(count)
    }

    /// The M006 plan bytes, or `None` when no pass is outstanding.
    pub(crate) fn read_m006_plan_sync(&self) -> Result<Option<Vec<u8>>> {
        let txn = self.db.begin_read().context("begin _meta read txn")?;
        let table = match txn.open_table(META_TABLE) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(anyhow::anyhow!("open _meta table: {e}")),
        };
        let value = table.get(META_KEY_M006_PLAN).context("read m006_plan")?;
        Ok(value.map(|v| v.value().to_vec()))
    }

    /// Write the M006 plan, replacing any earlier one.
    pub(crate) fn write_m006_plan_sync(&self, bytes: &[u8]) -> Result<()> {
        let txn = self.db.begin_write().context("begin _meta write txn")?;
        {
            let mut table = txn.open_table(META_TABLE).context("open _meta table")?;
            table
                .insert(META_KEY_M006_PLAN, bytes)
                .context("insert m006_plan")?;
        }
        txn.commit().context("commit _meta write txn")?;
        Ok(())
    }

    /// Remove the M006 plan; removing an absent key is a no-op.
    pub(crate) fn clear_m006_plan_sync(&self) -> Result<()> {
        let txn = self.db.begin_write().context("begin _meta write txn")?;
        {
            let mut table = txn.open_table(META_TABLE).context("open _meta table")?;
            table
                .remove(META_KEY_M006_PLAN)
                .context("remove m006_plan")?;
        }
        txn.commit().context("commit _meta write txn")?;
        Ok(())
    }
}
