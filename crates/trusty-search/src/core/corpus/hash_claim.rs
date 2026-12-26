//! Storing a file's content hash only over the rows it names (#14269).
//!
//! Why: a stored hash makes every later pass skip the file. A hash over rows
//! that never landed, or that another writer changed, hides the file for good.
//! What: [`CorpusStore::upsert_claimed_file_hashes`] compares each file's rows
//! and writes its hash in one redb write transaction.
//! Test: `tests` below.

use anyhow::{Context, Result};
use redb::ReadableTable;
use sha2::{Digest, Sha256};

use super::store_impl::CorpusStore;
use super::tables::{CHUNKS_TABLE, FILE_HASHES_TABLE};
use crate::core::chunker::RawChunk;

/// #14269: test-only fault seam. The hash save fails before its commit for the
/// corpus at each path listed here.
#[cfg(test)]
pub(crate) static TEST_FAIL_HASH_SAVE: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// One file's hash and the chunks its content produced.
#[derive(Debug, Clone)]
pub(crate) struct HashClaim {
    pub(crate) file: String,
    pub(crate) hash: String,
    /// The id and row digest of every chunk; empty for content that yields none.
    pub(crate) rows: Vec<(String, [u8; 32])>,
}

impl HashClaim {
    /// Claim `hash` for `file` over `chunks`.
    ///
    /// What: keeps a digest per row, not the row, because a rescan holds its
    /// claims until the next vector snapshot.
    /// Test: `a_claim_is_stored_only_over_its_own_rows`.
    pub(crate) fn new(file: String, hash: String, chunks: &[RawChunk]) -> Result<Self> {
        let rows = chunks
            .iter()
            .map(|chunk| {
                let row = serde_json::to_vec(chunk)
                    .with_context(|| format!("serialize chunk {}", chunk.id))?;
                Ok((chunk.id.clone(), Sha256::digest(&row).into()))
            })
            .collect::<Result<_>>()?;
        Ok(Self { file, hash, rows })
    }
}

impl CorpusStore {
    /// Store the hash of each claim whose chunks redb holds, by row digest.
    ///
    /// Why: a refused batch write is reported as success (#13896), the chunk
    /// cap drops chunks, and a delete can run after the batch commit. Asking
    /// redb covers all three without trusting the writer's report.
    /// What: one write transaction, so no other write lands between the
    /// comparison and the hash row. A claim with a missing or different row is
    /// skipped. Returns, per claim, whether its hash was stored; an `Err`
    /// stores none.
    /// Test: `a_claim_is_stored_only_over_its_own_rows`,
    /// `a_failed_hash_save_leaves_no_hash_and_the_next_pass_indexes_again`.
    pub(crate) fn upsert_claimed_file_hashes(&self, claims: &[HashClaim]) -> Result<Vec<bool>> {
        let txn = self.db.begin_write().context("begin hash claim txn")?;
        let mut stored = Vec::with_capacity(claims.len());
        {
            let chunks = txn
                .open_table(CHUNKS_TABLE)
                .context("open chunks table for hash claim")?;
            let mut hashes = txn
                .open_table(FILE_HASHES_TABLE)
                .context("open file_hashes table for hash claim")?;
            for claim in claims {
                let mut held = true;
                for (id, want) in &claim.rows {
                    let row = chunks
                        .get(id.as_str())
                        .with_context(|| format!("read chunk {id}"))?;
                    if row.is_none_or(|r| <[u8; 32]>::from(Sha256::digest(r.value())) != *want) {
                        held = false;
                        break;
                    }
                }
                if held {
                    hashes
                        .insert(claim.file.as_str(), claim.hash.as_bytes())
                        .with_context(|| format!("insert file hash for {}", claim.file))?;
                }
                stored.push(held);
            }
        }
        #[cfg(test)]
        if TEST_FAIL_HASH_SAVE
            .lock()
            .is_ok_and(|f| f.iter().any(|p| p == self.path()))
        {
            txn.abort().context("abort hash claim txn")?;
            anyhow::bail!("injected file-hash save failure (#14269 test seam)");
        }
        txn.commit().context("commit hash claim txn")?;
        Ok(stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(file: &str, content: &str) -> RawChunk {
        RawChunk {
            id: format!("{file}:1:1"),
            file: file.to_string(),
            start_line: 1,
            end_line: 1,
            content: content.to_string(),
            ..serde_json::from_value(serde_json::json!({
                "id": "", "file": "", "start_line": 0, "end_line": 0, "content": "",
                "function_name": null, "language": null, "chunk_type": "Unknown",
                "calls": [], "inherits_from": [], "chunk_depth": 0,
                "parent_chunk_id": null, "child_chunk_ids": [],
                "nlp_keywords": [], "nlp_code_refs": []
            }))
            .expect("chunk")
        }
    }

    fn claim(file: &str, chunks: Vec<RawChunk>) -> HashClaim {
        HashClaim::new(file.to_string(), format!("hash-of-{file}"), &chunks).expect("claim")
    }

    /// Why: AC 3. A missing row and a row another write changed under the same
    /// id must each withhold the hash of that file only.
    /// Test: this test.
    #[test]
    fn a_claim_is_stored_only_over_its_own_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = CorpusStore::open(&dir.path().join("i.redb")).expect("open");
        let landed = chunk("landed.rs", "new");
        store
            .upsert_chunks(&[landed.clone(), chunk("stale.rs", "old")])
            .expect("rows");

        let stored = store
            .upsert_claimed_file_hashes(&[
                claim("landed.rs", vec![landed]),
                claim("stale.rs", vec![chunk("stale.rs", "new")]),
                claim("missing.rs", vec![chunk("missing.rs", "new")]),
                claim("empty.rs", Vec::new()),
            ])
            .expect("claims");

        assert_eq!(stored, [true, false, false, true]);
        let mut files: Vec<String> = store
            .load_file_hashes()
            .expect("hashes")
            .into_iter()
            .map(|(file, _)| file)
            .collect();
        files.sort();
        assert_eq!(files, ["empty.rs", "landed.rs"]);
    }
}
