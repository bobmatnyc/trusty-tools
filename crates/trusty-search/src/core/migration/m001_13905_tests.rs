//! #13905: a batch redb refuses must not pass as a finished M001.
//!
//! Why: M001 ignored the commit's `corpus_write_failed` flag, so `apply`
//! answered `Ok` and `run_migrations` advanced the schema over chunks only
//! memory held.
//! What: seeds a corpus whose Rust file has no `Constant` chunk, refuses the
//! batch write, then lets redb write and requires the next pass to land it.
//! Test: `cargo test -p trusty-search --lib -- m001_13905_tests`.

use std::sync::Arc;

use tokio::sync::RwLock;

use super::*;
use crate::core::chunker::chunk_ast;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::reindex::set_batch_writes_fail;

/// What the corpus held before v0.11.1: no per-declaration chunk.
const OLD: &str = "pub fn alpha() -> u32 {\n    1\n}\n";
/// The file on disk now: a `pub const` M001 splits into its own chunk.
const NOW: &str = "pub const LIMIT: u32 = 7;\n\npub fn alpha() -> u32 {\n    1\n}\n";

/// Why: the defect itself. Red before the fix at the first assertion.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn m001_a_refused_batch_write_fails_the_pass_and_the_next_one_lands_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    std::fs::write(root.join("src/lib.rs"), NOW).expect("write lib.rs");
    let corpus = Arc::new(CorpusStore::open(&root.join("index.redb")).expect("open corpus store"));
    let (seed, _) = chunk_ast("src/lib.rs", OLD);
    corpus.upsert_chunks(&seed).expect("seed corpus");

    let mut indexer = CodeIndexer::new("m001-13905", root.to_string_lossy().as_ref());
    indexer.set_corpus_store(Arc::clone(&corpus));
    let handle = IndexHandle::bare(
        IndexId::new("m001-13905"),
        Arc::new(RwLock::new(indexer)),
        root.clone(),
    );
    let has_constant = || {
        corpus
            .load_all_chunks()
            .expect("chunk rows")
            .iter()
            .any(|c| c.chunk_type == ChunkType::Constant)
    };
    assert!(!has_constant(), "precondition: no Constant chunk yet");

    set_batch_writes_fail(&corpus, true);
    let failed = M001PerPubConstRust.apply(&handle).await;
    set_batch_writes_fail(&corpus, false);
    assert!(
        failed.is_err(),
        "a batch redb refused must fail the pass: {failed:?}"
    );
    assert!(!has_constant(), "redb took no row");

    M001PerPubConstRust.apply(&handle).await.expect("retry");
    assert!(has_constant(), "the next pass must land the Constant chunk");
}
