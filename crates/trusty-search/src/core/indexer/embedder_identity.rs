//! `CodeIndexer` access to the embedder-identity stamp (#10664).
//!
//! Why: the stamp lives in the corpus and the running identity in the
//! embedder; the indexer holds both, so the build, load and status paths
//! all ask it rather than each pairing the two.
//! What: read the running identity, compare it with the corpus stamp, log the
//! load-time result, and write the stamp after a full rebuild.
//! Test: `core::indexer::tests::embedder_identity_10664`.

use crate::core::embedder_identity::{EmbedderIdentity, IdentityCheck, StampRead};

use super::CodeIndexer;
use crate::core::corpus::CorpusStore;

impl CodeIndexer {
    /// The running embedder's identity, `None` when none is wired or exposed.
    pub fn active_embedder_identity(&self) -> Option<EmbedderIdentity> {
        self.embedder.as_ref().and_then(|e| e.identity())
    }

    /// Compare the corpus stamp with the running embedder (#10664).
    ///
    /// Why: criterion (2); one comparison serves the load WARN and the
    /// status field, so the two cannot disagree.
    /// What: no corpus reads as `Unknown`; a failed blocking read is
    /// `Unreadable`, never a match.
    /// Test: `an_unstamped_index_reports_unknown_and_still_loads`,
    /// `an_unreadable_stamp_reports_unreadable_not_match`.
    pub async fn embedder_identity_check(&self) -> IdentityCheck {
        let stored = match self.corpus_store() {
            None => StampRead::Absent,
            Some(corpus) => {
                tokio::task::spawn_blocking(move || corpus.read_embedder_identity_sync())
                    .await
                    .unwrap_or_else(|e| StampRead::Unreadable(format!("stamp read task: {e}")))
            }
        };
        IdentityCheck::compare(stored, self.active_embedder_identity())
    }

    /// Compare at load, log one WARN on a mismatch or unreadable stamp, and
    /// block the vector lane on a model or dimension mismatch (#10664 D3b).
    ///
    /// What: returns `true` when it blocked the lane, so the loader queues the
    /// automatic rebuild. A precision-only difference, an unknown and an
    /// unreadable stamp WARN or stay silent exactly as before and never block.
    /// Test: `a_mismatched_stamp_is_reported_and_the_index_still_loads`,
    /// `a_model_mismatch_answers_text_only_and_skips_the_vector_lane`.
    pub async fn report_embedder_identity_at_load(&self) -> bool {
        let check = self.embedder_identity_check().await;
        check.log_at_load(&self.index_id);
        let blocks = check.blocks_vectors();
        match check {
            IdentityCheck::Mismatch { stored, active } if blocks => {
                self.vector_gate.block(stored, active);
                true
            }
            _ => false,
        }
    }

    /// Start a full rebuild's stamp (#10664): pin the identity it may stamp,
    /// and clear the stamp the staging corpus carried over.
    ///
    /// Why: the critic MEDIUM on #12174 — a full rebuild that copied the old
    /// stamp into staging and then failed its stamp write promoted the old
    /// stamp onto new vectors.
    /// What: `None` for an incremental run or when no identity is exposed.
    /// The clear runs only on a staging corpus; a direct-write run keeps the
    /// live stamp, so a restart mid-run still reads the old (blocking) stamp.
    /// A failed clear is logged; the finish step clears again before writing.
    /// Test: `a_full_rebuild_whose_stamp_write_fails_leaves_no_stale_stamp`.
    pub async fn begin_embedder_stamp(
        &self,
        full_rebuild: bool,
        staged: bool,
    ) -> Option<EmbedderIdentity> {
        if !full_rebuild {
            return None;
        }
        let identity = self.active_embedder_identity()?;
        if staged {
            self.clear_embedder_stamp().await;
        }
        Some(identity)
    }

    /// Stamp `expected`, the identity captured at the rebuild's start (#10664).
    ///
    /// What: clears the old stamp first, then writes `expected` only when the
    /// running embedder still reports it: an embedder that changed mid-run
    /// produced mixed vectors, which must never read as a match. A write
    /// failure is logged at WARN and leaves no stamp (`unknown`).
    /// Test: `a_completed_reindex_stamps_the_embedder_identity`,
    /// `an_embedder_change_mid_rebuild_is_not_stamped_as_a_match`.
    pub async fn stamp_embedder_identity(&self, expected: &EmbedderIdentity) {
        let Some(corpus) = self.corpus_store() else {
            return;
        };
        self.clear_embedder_stamp().await;
        let active = self.active_embedder_identity();
        if active.as_ref() != Some(expected) {
            tracing::warn!(
                "reindex[{}]: the embedder changed during the rebuild (started as [{expected}]); \
                 not stamped, see #10664",
                self.index_id
            );
            return;
        }
        let index_id = self.index_id.clone();
        let id = index_id.clone();
        let identity = expected.clone();
        let written =
            tokio::task::spawn_blocking(move || stamp_write(&corpus, &id, &identity)).await;
        match written {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!("reindex[{index_id}]: embedder identity not stamped: {e:#}")
            }
            Err(e) => tracing::warn!("reindex[{index_id}]: embedder stamp task failed: {e}"),
        }
    }

    async fn clear_embedder_stamp(&self) {
        let Some(corpus) = self.corpus_store() else {
            return;
        };
        let cleared =
            tokio::task::spawn_blocking(move || corpus.clear_embedder_identity_sync()).await;
        if !matches!(cleared, Ok(Ok(()))) {
            tracing::warn!(
                "reindex[{}]: embedder identity stamp not cleared ({cleared:?}); see #10664",
                self.index_id
            );
        }
    }
}

#[cfg(test)]
/// Test-only (#10664 item 7): index ids whose stamp write is made to fail.
pub(crate) static FAIL_STAMP_WRITE: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// The write the stamp step runs; the test list above makes it fail.
fn stamp_write(
    corpus: &CorpusStore,
    index_id: &str,
    identity: &EmbedderIdentity,
) -> anyhow::Result<()> {
    #[cfg(test)]
    if FAIL_STAMP_WRITE
        .lock()
        .is_ok_and(|ids| ids.iter().any(|i| i == index_id))
    {
        anyhow::bail!("injected stamp write failure");
    }
    let _ = index_id;
    corpus.write_embedder_identity_sync(identity)
}
