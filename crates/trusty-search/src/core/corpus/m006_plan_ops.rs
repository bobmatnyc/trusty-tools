//! The outstanding-M006-pass marker in a corpus's `_meta` table (#12402).
//!
//! Why: M006 deletes rows in batches. A pass that stops between batches must
//! be finished, not re-planned from a corpus it already changed, so the plan
//! is written before the first delete and removed after the last step.
//! What: read, write and remove the bytes under `META_KEY_M006_PLAN`, each in
//! one redb transaction. Parsing belongs to `core::migration::m006::plan`.
//! Test: `m006_plan_roundtrips_through_the_corpus_meta_table`.

use anyhow::{Context, Result};
use redb::ReadableDatabase;

use super::store_impl::CorpusStore;
use crate::core::migration::{META_KEY_M006_PLAN, META_TABLE};

impl CorpusStore {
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
