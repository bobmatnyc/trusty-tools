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
use super::outcome::IndexFileOutcome;
use crate::core::corpus::HashClaim;
use crate::core::registry::IndexId;
use crate::service::reindex::hash;

/// #12315: test-only fault seam. The batch commit fails after the superseded
/// rows are removed, for each index id listed here.
#[cfg(test)]
pub(crate) static TEST_FAIL_BATCH_COMMIT: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

impl CodeIndexer {
    /// [`Self::index_files_batch_no_rebuild`] that also replaces each file's
    /// content hash, in memory and in redb (#14269).
    ///
    /// Why: the watcher's rescan kept its hashes in memory only, so every
    /// restart embedded the whole tree again.
    /// What: `hashes` holds `(file, hash of its content)` for `files`. Each is
    /// forgotten before the batch changes a row and stored after its commit,
    /// under the files' write locks.
    /// Test: `a_restart_after_a_rescan_reindexes_no_unchanged_file`,
    /// `a_failed_batch_leaves_no_stored_hash_across_a_restart`.
    pub(crate) async fn index_files_batch_with_hashes(
        &self,
        files: &[(String, String)],
        hashes: &[(String, String)],
    ) -> Result<usize> {
        self.index_files_batch_inner(files, true, hashes).await
    }

    /// Parse, embed, replace each file's prior chunks, and commit one batch.
    ///
    /// Why: the watcher's dropped-event rescan commits here; see the module doc.
    /// What: superseded ids are removed after the embed, so a failed embed
    /// leaves the old rows, and before the commit, as in `index_file`. A
    /// failed redb delete fails the batch with the old ids still held.
    /// Test: `a_batch_write_after_an_unsplit_commit_leaves_only_the_windows`,
    /// `a_line_shift_through_the_batch_writer_leaves_no_old_span_id`,
    /// `a_chunk_the_tokenizer_cannot_split_keeps_its_parent_id`,
    /// `a_rescan_of_a_skip_vector_index_calls_no_embedder_and_leaves_no_stale_vector`.
    pub(super) async fn index_files_batch_inner(
        &self,
        files: &[(String, String)],
        defer_graph_rebuild: bool,
        hashes: &[(String, String)],
    ) -> Result<usize> {
        if files.is_empty() {
            return Ok(0);
        }
        // #10738: the watcher rescan commits here; in a staged swap's detach
        // window the batch would land in memory only and answer `Ok`, so the
        // rescan recorded fingerprints for content live never got. The
        // reindex's own batches call `commit_parsed_batch` on staging directly.
        let _live_write = self.admit_live_write()?; // #12064: seen by the carryover check
                                                    // #14269: a vector-off index never embeds, as `index_file` (#3048). The
                                                    // commit then drops any older vector a re-committed chunk id still has.
        let parsed = if self.skip_vector {
            self.parse_files_only(files.to_vec()).await?
        } else {
            self.parse_and_embed_files(files.to_vec()).await?
        };
        // #14269: taken after the slow embed. No other write of these files
        // lands between the hash forget, the commit and the hash save.
        let _path_locks = self
            .lock_paths_for_write(files.iter().map(|(file, _)| file.as_str()))
            .await;
        let index_id = IndexId::new(self.index_id.as_str());
        if !hashes.is_empty() {
            // #12315, #10738: forgotten before any row changes, so a failure or
            // an exit below leaves no hash over rows that are gone.
            let rows = hashes.iter().map(|(file, _)| file.clone()).collect();
            hash::forget_file_hash_batch(&index_id, self, rows).await?;
        }
        let (claims, unsettled) = hash_claims(files, hashes, &parsed);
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
        // #9230: the watcher rescan commits here; stamp what reached redb.
        // #12315: a delete of superseded rows is a durable commit too.
        if (timings.chunks > 0 || !superseded.is_empty()) && !timings.corpus_write_failed {
            self.record_incremental_commit("index_files_batch").await;
        }
        self.save_claimed_hashes(&index_id, claims).await;
        // Cached for this process only, as before #14269: the next boot parses
        // the file again.
        let cached = hash::hashes_for(&index_id);
        for (file, hash) in unsettled {
            cached.insert(file.into(), hash);
        }
        Ok(timings.chunks)
    }

    /// Store each claim's hash in redb, then in the in-process cache (#14269).
    ///
    /// Why: a hash that is not stored costs one more embed; a hash over rows
    /// redb does not hold hides the file. So every doubt withholds it.
    /// What: redb stores a hash only over the claimed rows (#13896: a refused
    /// batch write answers `Ok`), and only a stored hash is cached. A failed
    /// save is logged and caches none. With no corpus the cache is the only
    /// record and takes every hash.
    /// Test: `a_batch_write_redb_refused_keeps_no_hash`,
    /// `a_failed_hash_save_leaves_no_hash_and_the_next_pass_indexes_again`.
    async fn save_claimed_hashes(&self, index_id: &IndexId, claims: Vec<HashClaim>) {
        if claims.is_empty() {
            return;
        }
        let keys: Vec<(String, String)> = claims
            .iter()
            .map(|c| (c.file.clone(), c.hash.clone()))
            .collect();
        let stored = match self.corpus.clone() {
            None => vec![true; keys.len()],
            Some(corpus) => {
                let save = move || corpus.upsert_claimed_file_hashes(&claims);
                match tokio::task::spawn_blocking(save).await {
                    Ok(Ok(stored)) => stored,
                    Ok(Err(err)) => {
                        tracing::warn!(index_id = %index_id, "batch file hashes not stored; the files are indexed again (#14269): {err:#}");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(index_id = %index_id, %err, "batch file-hash task did not complete (#14269)");
                        return;
                    }
                }
            }
        };
        let withheld = stored.iter().filter(|held| !**held).count();
        if withheld > 0 {
            tracing::warn!(index_id = %index_id, withheld, "redb does not hold every chunk of these files; their hashes are not stored (#14269)");
        }
        let cached = hash::hashes_for(index_id);
        for ((file, hash), held) in keys.into_iter().zip(stored) {
            if held {
                cached.insert(file.into(), hash);
            }
        }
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

/// Pair each hash with the chunks its file parsed into (#14269).
///
/// What: `(claims, unsettled)`. A non-empty file that yields no chunk is not
/// final (#8976), so its hash is returned apart and is never stored in redb.
fn hash_claims(
    files: &[(String, String)],
    hashes: &[(String, String)],
    parsed: &ParsedBatch,
) -> (Vec<HashClaim>, Vec<(String, String)>) {
    let (mut claims, mut unsettled) = (Vec::new(), Vec::new());
    if hashes.is_empty() {
        return (claims, unsettled);
    }
    let mut by_file: HashMap<&str, Vec<_>> = HashMap::new();
    for chunk in &parsed.chunks {
        by_file
            .entry(chunk.file.as_str())
            .or_default()
            .push(chunk.clone());
    }
    let contents: HashMap<&str, &str> = files
        .iter()
        .map(|(file, content)| (file.as_str(), content.as_str()))
        .collect();
    for (file, hash) in hashes {
        let chunks = by_file.remove(file.as_str()).unwrap_or_default();
        let settled = !chunks.is_empty()
            || contents.get(file.as_str()).is_some_and(|content| {
                IndexFileOutcome::classify(file, content, 0).zero_chunks_is_final()
            });
        if settled {
            claims.push(HashClaim {
                file: file.clone(),
                hash: hash.clone(),
                chunks,
            });
        } else {
            unsettled.push((file.clone(), hash.clone()));
        }
    }
    (claims, unsettled)
}
