//! The batch writer, `index_files_batch[_no_rebuild]`, and its replacement of
//! each file's prior chunks (#12315).
//!
//! Why: the batch writer upserted by chunk id and never removed the rows a
//! file held from an earlier chunking. A long function committed whole kept
//! its parent row beside the windows #10481 split it into, and a line-shift
//! edit kept every old-span id. `index_file` already removes them (#8959).
//! What: parse and embed, remove each parsed file's superseded ids with the
//! fail-closed #8959 delete, then commit.
//! Test: `indexer::tests::window_split_12315`.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::super::{CodeIndexer, ParsedBatch};

/// #12315: test-only fault seam. The batch commit fails after the superseded
/// rows are removed, for each index id listed here.
#[cfg(test)]
pub(crate) static TEST_FAIL_BATCH_COMMIT: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

impl CodeIndexer {
    /// Parse, embed, replace each file's prior chunks, and commit one batch.
    ///
    /// Why: the watcher's dropped-event rescan commits here; see the module doc.
    /// What: superseded ids are removed after the embed, so a failed embed
    /// leaves the old rows, and before the commit, as in `index_file`. A
    /// failed redb delete fails the batch with the old ids still held. A failed
    /// redb write fails it too (#13896), with the new chunks left in memory:
    /// the caller records no hash and sends the files again.
    /// Test: `a_redb_write_logged_as_a_warning_does_not_stamp`, `a_batch_write_after_an_unsplit_commit_leaves_only_the_windows`,
    /// `a_line_shift_through_the_batch_writer_leaves_no_old_span_id`,
    /// `a_chunk_the_tokenizer_cannot_split_keeps_its_parent_id`.
    pub(super) async fn index_files_batch_inner(
        &self,
        files: &[(String, String)],
        defer_graph_rebuild: bool,
    ) -> Result<usize> {
        if files.is_empty() {
            return Ok(0);
        }
        // #10738: the watcher rescan commits here; in a staged swap's detach
        // window the batch would land in memory only and answer `Ok`, so the
        // rescan recorded fingerprints for content live never got. The
        // reindex's own batches call `commit_parsed_batch` on staging directly.
        let _live_write = self.admit_live_write()?; // #12064: seen by the carryover check
        let parsed = self.parse_and_embed_files(files.to_vec()).await?;
        // #12315: drop each file's rows from an earlier chunking first.
        let superseded = self.batch_superseded_ids(&parsed).await?;
        // #8959: durable stale mark before the delete mutates the corpus.
        let _graph_write = if self.skip_kg || superseded.is_empty() {
            None
        } else {
            Some(self.begin_graph_write().await?)
        };
        self.remove_superseded_chunks(&superseded).await?;
        #[cfg(test)]
        if TEST_FAIL_BATCH_COMMIT
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected batch commit failure (#12315 test seam)");
        }
        let timings = self
            .commit_parsed_batch(parsed, defer_graph_rebuild)
            .await?;
        // #13896: the chunks are in memory only; `Ok` let the rescan record
        // hashes over them.
        if timings.corpus_write_failed {
            anyhow::bail!(
                "index '{}': the redb corpus write failed; the batch of {} file(s) is not durable",
                self.index_id,
                files.len()
            );
        }
        // #9230: the watcher rescan commits here; stamp what reached redb.
        // #12315: a delete of superseded rows is a durable commit too.
        if timings.chunks > 0 || !superseded.is_empty() {
            self.record_incremental_commit("index_files_batch").await;
        }
        Ok(timings.chunks)
    }

    /// Ids each parsed file holds that its new chunks do not reuse.
    ///
    /// Why (#12315): the per-file `superseded_chunk_ids` over a whole batch.
    /// What: the file list comes from `entities_by_file`, one entry per parsed
    /// file, so a file that now parses to zero chunks loses all its old rows.
    /// A failed read of a file's current ids is an `Err`.
    async fn batch_superseded_ids(&self, parsed: &ParsedBatch) -> Result<Vec<String>> {
        let mut fresh: HashMap<&str, HashSet<&str>> = parsed
            .entities_by_file
            .iter()
            .map(|(path, _)| (path.as_str(), HashSet::new()))
            .collect();
        for chunk in &parsed.chunks {
            fresh
                .entry(chunk.file.as_str())
                .or_default()
                .insert(chunk.id.as_str());
        }
        let mut superseded = Vec::new();
        for (file, keep) in fresh {
            superseded.extend(
                self.file_chunk_ids(file)
                    .await?
                    .into_iter()
                    .filter(|id| !keep.contains(id.as_str())),
            );
        }
        Ok(superseded)
    }
}
