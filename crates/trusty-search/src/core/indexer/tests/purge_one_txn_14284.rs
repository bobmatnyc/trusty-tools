//! #14284: a file's chunk, hash and entity rows leave redb in one transaction.
//!
//! Why: the entity row left in a second transaction. A kill between the two
//! left it for good, because no later removal looks for a file with no chunks.
//! Test: the function below.

use std::time::Duration;

use super::*;
use crate::core::corpus::test_support::real_wait_until;
use crate::core::registry::IndexId;

/// Why: see the module doc. Red before the fix: the entity row stays.
/// What: a held read guard on the in-memory entity map stops the purge after
/// its first redb commit. Dropping the purge there is the kill; the durable
/// rows are then what a restart would load.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_kill_after_the_first_delete_commit_leaves_no_entity_row() {
    const FILE: &str = "src/a.rs";
    let dir = tempfile::tempdir().expect("tempdir");
    let corpus = Arc::new(CorpusStore::open(&dir.path().join("index.redb")).expect("open"));
    let mut idx = CodeIndexer::new("purge-one-txn-14284", dir.path());
    idx.set_corpus_store(corpus.clone());
    idx.index_file(FILE, "fn alpha() -> u8 { 1 }\n")
        .await
        .expect("seed");
    corpus
        .upsert_entities(&[(FILE.to_string(), Vec::new())])
        .expect("entity row");
    corpus
        .upsert_file_hashes(&[(FILE, "aa")])
        .expect("hash row");
    let chunks_left = || !corpus.load_all_chunks().expect("chunks").is_empty();
    assert!(chunks_left(), "precondition");

    let id = IndexId::new("purge-one-txn-14284");
    let held = idx.entities.read().await;
    tokio::select! {
        done = idx.purge_file_committed(&id, FILE) => {
            panic!("the purge finished past the held entity map: {done:?}")
        }
        gone = real_wait_until(Duration::from_secs(30), || std::future::ready(!chunks_left())) => {
            assert!(gone, "the purge never committed");
        }
    }
    drop(held);

    let entities = corpus.load_all_entities().expect("entity rows");
    assert!(entities.is_empty(), "an entity row stays: {entities:?}");
    let hashes = corpus.load_file_hashes().expect("hash rows");
    assert!(hashes.is_empty(), "a hash row stays: {hashes:?}");
}
