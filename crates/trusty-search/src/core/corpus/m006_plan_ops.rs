//! The outstanding-M006-pass marker in a corpus's `_meta` table, and the one
//! transaction that deletes a planned file's stale rows (#12402).
//!
//! Why: M006 deletes rows in batches. A pass that stops between batches must
//! be finished, not re-planned from a corpus it already changed, so the plan
//! is written before the first delete and removed after the last step.
//! What: read, write and remove the bytes under `META_KEY_M006_PLAN`, each in
//! one redb transaction. Parsing belongs to `core::migration::m006::plan`.
//! `delete_proven_stale_rows` checks the proof and deletes in one commit.
//! Test: `m006_plan_roundtrips_through_the_corpus_meta_table`.

use anyhow::{Context, Result};
use redb::{ReadableDatabase, ReadableTable};

use super::store_impl::CorpusStore;
use super::tables::{CHUNKS_TABLE, FILE_HASHES_TABLE};
use crate::core::migration::m006::plan::PlanFile;
use crate::core::migration::{META_KEY_M006_PLAN, META_TABLE};

impl CorpusStore {
    /// Delete `file`'s stale rows if they are still proven stale.
    ///
    /// Why: every writer of a file forgets its hash before it changes its
    /// rows, so the recorded hash and the replacement rows, read in the same
    /// transaction as the delete, prove which revision is stored.
    /// What: `Ok(false)`, with nothing changed, unless the recorded hash is
    /// the plan's and every row of `replaced_by` is stored. Otherwise deletes
    /// `stale`, and the hash row too when `recheck` is set. Deleting an absent
    /// id is a no-op, so a resumed pass repeats this safely.
    /// Test: `a_resumed_plan_keeps_a_row_whose_replacement_is_gone`,
    /// `a_partly_pruned_file_is_finished_by_the_next_reindex`.
    pub(crate) fn delete_proven_stale_rows(&self, file: &PlanFile) -> Result<bool> {
        let txn = self
            .db
            .begin_write()
            .context("begin stale row delete txn")?;
        {
            let mut chunks = txn.open_table(CHUNKS_TABLE)?;
            let mut hashes = txn.open_table(FILE_HASHES_TABLE)?;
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
            for id in &file.stale {
                chunks
                    .remove(id.as_str())
                    .with_context(|| format!("delete chunk {id}"))?;
            }
            if file.recheck {
                hashes
                    .remove(file.path.as_str())
                    .context("delete file hash")?;
            }
        }
        txn.commit().context("commit stale row delete txn")?;
        Ok(true)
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
