//! Content hashes that wait for a vector snapshot (#14269).
//!
//! Why: a batch commits its chunk rows to redb at once, but the vector store
//! reaches disk on a separate cadence. A hash stored with the rows let a kill
//! keep the hash beside a snapshot with the old vectors, and every later pass
//! skipped the file.
//! What: [`PendingHashes`] keeps each batch's claims in memory, writes the
//! vector snapshot on the deferred-embed cadence and at the end of the pass,
//! and stores the claims only after a snapshot that was written.
//! Test: `service::watch_rescan::watch_rescan_tests::watch_rescan_14269_vectors_tests`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::RwLock;

use super::super::CodeIndexer;
use super::deferred_stream::{checkpoint, Cadence};
use crate::core::corpus::HashClaim;
use crate::core::registry::IndexId;
use crate::service::reindex::hash;

/// One pass's claims whose vectors are not in a snapshot yet.
///
/// Why: a kill repeats the work since the last snapshot, and a snapshot
/// rewrites the whole vector file. The deferred-embed cadence (16 384 chunks
/// or 120 s, `TRUSTY_EMBED_CHECKPOINT_*`) bounds both.
/// Test: `a_saved_hash_has_its_vector_in_the_snapshot_after_a_kill`.
pub(crate) struct PendingHashes {
    claims: Vec<HashClaim>,
    cadence: Cadence,
}

impl PendingHashes {
    pub(crate) fn new() -> Self {
        Self {
            claims: Vec::new(),
            cadence: Cadence::from_env(),
        }
    }

    /// Hold one batch's claims; settle all of them when a snapshot is due.
    pub(crate) async fn add(
        &mut self,
        indexer: &Arc<RwLock<CodeIndexer>>,
        claims: Vec<HashClaim>,
        chunks: usize,
    ) {
        if claims.is_empty() {
            return;
        }
        self.claims.extend(claims);
        if self.cadence.record(chunks) {
            self.settle(indexer, false).await;
            self.cadence.reset();
        }
    }

    /// Write the live vector snapshot, then store the held hashes.
    ///
    /// What: a failed or refused save stores none and keeps the claims for the
    /// next call. During a staged reindex nothing is saved, because a snapshot
    /// then goes to staging. Claims still held when the pass ends are dropped,
    /// and their files are indexed again. `last` also compacts a churned graph.
    /// Test: `a_refused_snapshot_save_stores_no_hash`.
    pub(crate) async fn settle(&mut self, indexer: &Arc<RwLock<CodeIndexer>>, last: bool) {
        if self.claims.is_empty() || indexer.read().await.is_reindex_staging() {
            return;
        }
        match checkpoint(&|| indexer.read(), last).await {
            Ok(true) => {
                let claims = std::mem::take(&mut self.claims);
                indexer.read().await.save_unchanged_claims(claims).await;
            }
            Ok(false) => {
                tracing::warn!(
                    files = self.claims.len(),
                    "no vector snapshot was written; these files' hashes are not stored (#14269)"
                );
            }
            Err(err) => {
                tracing::warn!(
                    files = self.claims.len(),
                    "the vector snapshot failed; these files' hashes are not stored (#14269): {err:#}"
                );
            }
        }
    }
}

impl CodeIndexer {
    /// Whether a kill now could bring back a vector this index no longer holds
    /// or lose one it does (#14269).
    ///
    /// What: true for an index with vectors, and for a `skip_vector` index that
    /// still holds some from before the lane was turned off. A store that does
    /// not answer counts as holding some.
    /// Test: `a_rescan_of_a_skip_vector_index_calls_no_embedder_and_leaves_no_stale_vector`.
    pub(super) async fn vectors_need_a_snapshot(&self) -> bool {
        match &self.store {
            None => false,
            // No corpus: the hashes die with the process, so nothing can outlive it.
            Some(_) if self.corpus.is_none() => false,
            Some(_) if !self.skip_vector => true,
            Some(store) => store.len().await.map_or(true, |n| n > 0),
        }
    }

    /// [`Self::save_claimed_hashes`] for claims made under locks since released.
    ///
    /// Why: another writer may have changed a file since its batch.
    /// What: under the files' write locks, drops each claim whose file no
    /// longer holds exactly the claimed chunk ids; the row digests catch a
    /// changed row under the same id.
    /// Test: `a_claim_over_a_file_changed_since_its_batch_is_dropped`.
    async fn save_unchanged_claims(&self, mut claims: Vec<HashClaim>) {
        let _path_locks = self
            .lock_paths_for_write(claims.iter().map(|c| c.file.as_str()))
            .await;
        let files: BTreeSet<String> = claims.iter().map(|c| c.file.clone()).collect();
        let held: HashMap<String, Vec<String>> = match self.chunk_ids_by_file(files).await {
            Ok(held) => held.into_iter().collect(),
            Err(err) => {
                tracing::warn!("could not read the files' chunk ids; their hashes are not stored (#14269): {err:#}");
                return;
            }
        };
        claims.retain(|claim| {
            let want: HashSet<&str> = claim.rows.iter().map(|(id, _)| id.as_str()).collect();
            let have: HashSet<&str> = held
                .get(&claim.file)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            want == have
        });
        self.save_claimed_hashes(claims).await;
    }

    /// Store each claim's hash in redb. The caller holds the files' write locks.
    ///
    /// Why: a hash that is not stored costs one more embed; a hash over rows
    /// redb does not hold hides the file. So every doubt withholds it.
    /// What: redb stores a hash only over the claimed rows (#13896: a refused
    /// batch write answers `Ok`). A failed save is logged and stores none. The
    /// in-process cache is written only when there is no corpus: a reindex
    /// that resumes from staging owns the cache, and a live hash in it would
    /// make the reindex skip a file its staging lacks.
    /// Test: `a_batch_write_redb_refused_keeps_no_hash`,
    /// `a_failed_hash_save_leaves_no_hash_and_the_next_pass_indexes_again`,
    /// `a_rescan_adds_nothing_to_a_resumed_reindexs_hash_cache`.
    pub(super) async fn save_claimed_hashes(&self, claims: Vec<HashClaim>) {
        if claims.is_empty() {
            return;
        }
        let Some(corpus) = self.corpus.clone() else {
            let cached = hash::hashes_for(&IndexId::new(self.index_id.as_str()));
            for claim in claims {
                cached.insert(claim.file.into(), claim.hash);
            }
            return;
        };
        // #12064: a hash row is live state; seen by the carryover check.
        let _live_write = self.count_live_write();
        let index_id = &self.index_id;
        let save = move || corpus.upsert_claimed_file_hashes(&claims);
        match tokio::task::spawn_blocking(save).await {
            Ok(Ok(stored)) => {
                let withheld = stored.iter().filter(|held| !**held).count();
                if withheld > 0 {
                    tracing::warn!(index_id = %index_id, withheld, "redb does not hold every chunk of these files; their hashes are not stored (#14269)");
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(index_id = %index_id, "batch file hashes not stored; the files are indexed again (#14269): {err:#}");
            }
            Err(err) => {
                tracing::warn!(index_id = %index_id, %err, "batch file-hash task did not complete (#14269)");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::corpus::CorpusStore;

    /// Why: a claim waits with no lock held. A later write that keeps the
    /// claimed rows and adds one leaves every digest intact, so only the id
    /// set shows that the file is no longer the claimed content.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn a_claim_over_a_file_changed_since_its_batch_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let corpus = Arc::new(CorpusStore::open(&dir.path().join("i.redb")).expect("open"));
        let mut idx = CodeIndexer::new("pending-14269", dir.path());
        idx.set_corpus_store(corpus.clone());
        let write = |files: &[(&str, &str)]| -> Vec<(String, String)> {
            files
                .iter()
                .map(|(f, c)| (f.to_string(), c.to_string()))
                .collect()
        };
        let one = "fn alpha() -> u8 { 1 }\n";
        let files = write(&[("grown.rs", one), ("kept.rs", one)]);
        idx.index_files_batch_no_rebuild(&files)
            .await
            .expect("batch");
        let mut claims = Vec::new();
        for file in ["grown.rs", "kept.rs"] {
            let chunks: Vec<_> = corpus
                .load_all_chunks()
                .expect("rows")
                .into_iter()
                .filter(|c| c.file == file)
                .collect();
            assert!(!chunks.is_empty(), "{file}");
            claims.push(HashClaim::new(file.into(), "old".into(), &chunks).expect("claim"));
        }
        let mut extra = corpus.load_all_chunks().expect("rows");
        extra.retain(|c| c.file == "grown.rs");
        extra.truncate(1);
        extra[0].id = "grown.rs:9:9".to_string();
        corpus.upsert_chunks(&extra).expect("another writer's row");

        idx.save_unchanged_claims(claims).await;

        let saved = corpus.load_file_hashes().expect("hashes");
        assert_eq!(saved, vec![("kept.rs".to_string(), "old".to_string())]);
    }
}
