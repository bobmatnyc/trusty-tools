//! The durable M006 plan: which rows the pass deletes, held in `_meta` until
//! the pass finishes (#12402).
//!
//! Why: M006 deletes in batches, and after a stop the corpus can no longer say
//! which rows the pass meant to delete: a row already deleted from redb looks
//! like a row that never existed, while its vector is still in the HNSW
//! snapshot. The plan is the record instead. Present means a pass started and
//! did not finish.
//! What: [`M006Plan`] lists, per file, the content hash the plan was computed
//! from and the stale ids to delete. It is written before the first delete and
//! removed after the last step. An unreadable plan is an error, never "no
//! plan", as for M005's marker (#6581).
//! Test: `m006_plan_roundtrips_through_the_corpus_meta_table`,
//! `an_unreadable_m006_plan_fails_closed`.

use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::core::corpus::CorpusStore;

/// One file's share of the plan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PlanFile {
    /// The stored (root-relative) path, as in each chunk's `file` field.
    pub path: String,
    /// The recorded hash of the indexed revision, which the content the stale
    /// set was computed from matched.
    pub content_hash: String,
    /// Stored ids the current chunker no longer produces for that content.
    pub stale: Vec<String>,
    /// The stored current ids that cover `stale`; all must still be stored.
    pub replaced_by: Vec<String>,
    /// The file keeps another row the current chunker does not produce, so its
    /// hash is forgotten with the delete and the next reindex re-chunks it.
    pub recheck: bool,
}

/// Everything M006 deletes, captured before the first delete (#12402).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct M006Plan {
    pub files: Vec<PlanFile>,
}

impl M006Plan {
    /// `true` when the plan deletes nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.files.iter().all(|f| f.stale.is_empty())
    }

    /// Stale ids across every file.
    pub(crate) fn stale_count(&self) -> usize {
        self.files.iter().map(|f| f.stale.len()).sum()
    }

    /// Read the plan an unfinished pass left, `Ok(None)` when there is none.
    ///
    /// What: a blob that does not parse is an `Err`: a marker exists, so a pass
    /// started, and its delete list is gone.
    pub(crate) async fn load(corpus: &Arc<CorpusStore>) -> Result<Option<Self>> {
        let corpus = Arc::clone(corpus);
        let read = tokio::task::spawn_blocking(move || corpus.read_m006_plan_sync())
            .await
            .context("M006: plan read task panicked")?;
        let Some(bytes) = read.context("M006: could not read the plan")? else {
            return Ok(None);
        };
        serde_json::from_slice::<Self>(&bytes)
            .map(Some)
            .map_err(|e| {
                anyhow::anyhow!(
                    "M006: an outstanding plan is unreadable ({e}). A pass started and did not \
                 finish, and its delete list cannot be recovered. Refusing to advance the \
                 schema version; reindex this index with --force to rebuild it."
                )
            })
    }

    /// Persist the plan, durably, before the first delete.
    pub(crate) async fn store(&self, corpus: &Arc<CorpusStore>) -> Result<()> {
        let bytes = serde_json::to_vec(self).context("M006: could not serialize the plan")?;
        let corpus = Arc::clone(corpus);
        tokio::task::spawn_blocking(move || corpus.write_m006_plan_sync(&bytes))
            .await
            .context("M006: plan write task panicked")?
            .context("M006: could not persist the plan")
    }

    /// Remove the marker. The only step that records the pass as done.
    pub(crate) async fn clear(corpus: &Arc<CorpusStore>) -> Result<()> {
        let corpus = Arc::clone(corpus);
        tokio::task::spawn_blocking(move || corpus.clear_m006_plan_sync())
            .await
            .context("M006: plan clear task panicked")?
            .context("M006: could not clear the plan")
    }
}
