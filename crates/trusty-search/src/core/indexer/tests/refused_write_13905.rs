//! #13905: a file whose last write a store refused, and what its removal leaves.
//!
//! Why: redb holds no row for a refused write, so a removal that lists its
//! files from redb missed the file. Memory kept its chunks, the shutdown flush
//! wrote them back, and every search kept the `index_changing` mark. A vector
//! store that refused the write left the file missing with no mark at all.
//! What: the batch removal, a single-file removal after an eviction, and a
//! failed vector upsert, each over a real redb corpus and vector store. The
//! other removal routes are tested beside their code, in
//! `watch_rescan_13896_tests`, `profile_10532_tests` and `prune_tests`.
//! #14194: each test runs on both word engines.
//! Test: `cargo test -p trusty-search --lib -- refused_write_13905`.

use super::batch_remove_10110::{
    map_ids_under, prefix, row_ids_under, with_stores, FlakyStore, ROOT,
};
use super::*;
use crate::core::lexical::{LexicalLane, WordEngine, WordFilter};

const DIR: &str = "vendor/acme";
const FILE: &str = "vendor/acme/a.rs";
const KEPT: &str = "src/keep.rs";
const TEXT: &str = "fn refused_q13905() -> u8 { 1 }\n";
/// The function moved, so its chunk id changes and the old row is deleted.
const MOVED: &str = "\n\n\nfn refused_q13905() -> u8 { 2 }\n";

/// An indexer on `engine` whatever `TRUSTY_LEXICAL_ENGINE` says, with the word
/// files beside `redb` and ready (#14194).
async fn on_engine(
    engine: WordEngine,
    id: &str,
    redb: &std::path::Path,
) -> (CodeIndexer, Arc<FlakyStore>) {
    let idx = CodeIndexer::new(id, ROOT);
    let idx = match engine {
        WordEngine::Memory => idx.with_memory_words(),
        WordEngine::Tantivy => {
            idx.with_lexical_lane(LexicalLane::new(id, redb.with_file_name("lexical")))
        }
    };
    let (idx, vectors) = with_stores(idx, redb);
    assert_eq!(idx.word_engine(), engine, "precondition: word engine");
    if let Some(lane) = idx.lexical_lane() {
        lane.settled().await.expect("the word index is built");
    }
    (idx, vectors)
}

/// The ids the word index itself gives for the test's word.
async fn word_ids(idx: &CodeIndexer) -> Vec<String> {
    let hits = match idx.lexical_lane() {
        Some(lane) => {
            let wait = std::time::Duration::from_secs(5);
            let filter = WordFilter::default();
            let answer = lane.search("refused_q13905", filter, 10, wait).await;
            let answer = answer.unwrap_or_else(|| panic!("no word index: {:?}", lane.status()));
            assert!(!answer.stale, "the word index kept the stale mark");
            answer.hits
        }
        None => idx.bm25.read().await.score_query_all("refused_q13905", 10),
    };
    hits.into_iter().map(|(id, _)| id).collect()
}

/// Write [`FILE`] while redb refuses it, and return the ids memory holds.
async fn refuse(idx: &CodeIndexer, vectors: &FlakyStore) -> Vec<String> {
    let corpus = idx.corpus_store().expect("corpus");
    set_batch_writes_fail(&corpus, true);
    let outcome = idx.index_file(FILE, TEXT).await;
    set_batch_writes_fail(&corpus, false);
    assert!(outcome.is_err(), "precondition: {outcome:?}");
    assert!(idx.has_unsaved_files(), "precondition: no mark");
    assert!(row_ids_under(idx, DIR).is_empty(), "precondition: a row");
    let ids = map_ids_under(idx, DIR).await;
    assert!(!ids.is_empty(), "precondition: no chunk in memory");
    for id in &ids {
        assert!(vectors.contains(id).await, "precondition: no vector {id}");
    }
    ids
}

/// Require that no store holds [`FILE`], also after a flush and a restart, and
/// that [`KEPT`] is still there.
async fn assert_gone(idx: &CodeIndexer, vectors: &FlakyStore, ids: &[String]) {
    let left = map_ids_under(idx, DIR).await;
    assert!(left.is_empty(), "the chunk map keeps {left:?}");
    let words = word_ids(idx).await;
    assert!(words.is_empty(), "the word lane keeps {words:?}");
    for id in ids {
        assert!(!vectors.contains(id).await, "the vector {id} stays");
    }
    assert!(!idx.entities.read().await.contains_key(FILE), "entities");
    assert!(!idx.has_unsaved_files(), "a removed file kept the mark");

    let flush = std::path::Path::new("/nonexistent/unused-with-a-corpus");
    idx.flush_corpus_to_disk(flush).await.expect("flush");
    let corpus = idx.corpus_store().expect("corpus");
    // In memory: a second Tantivy index would take the corpus from the first.
    let mut fresh = CodeIndexer::new("refused-13905-restarted", TEST_ROOT).with_memory_words();
    fresh.set_corpus_store(corpus);
    fresh.load_chunks_from_redb().await.expect("load chunks");
    assert_eq!(fresh.chunk_ids_for_file(FILE).await, Vec::<String>::new());
    assert!(!fresh.chunk_ids_for_file(KEPT).await.is_empty(), "control");
}

/// Why: `remove_files` planned from redb rows alone and answered success over
/// chunks the next shutdown wrote back. Red before the fix: the chunk stays.
/// What: the removal empties every store and ends the mark. For a second
/// refused write, a removal whose redb delete fails is an error that keeps the
/// mark and the chunk, and its retry finishes.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn remove_files_takes_a_file_whose_write_was_refused() {
    for engine in [WordEngine::Memory, WordEngine::Tantivy] {
        println!("word engine: {engine:?}");
        remove_files_on(engine).await;
    }
}

async fn remove_files_on(engine: WordEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "refused-remove-files-13905";
    let (idx, vectors) = on_engine(engine, id, &dir.path().join("index.redb")).await;
    idx.index_file(KEPT, "fn kept() {}\n").await.expect("seed");
    let ids = refuse(&idx, &vectors).await;
    let counts = idx.remove_files_matching(&prefix(DIR)).await;
    assert_eq!(
        counts.expect("remove").removed_chunks,
        0,
        "no row left redb"
    );
    assert_gone(&idx, &vectors, &ids).await;

    let ids = refuse(&idx, &vectors).await;
    let seam = &super::super::TEST_FAIL_SLICE_FROM;
    seam.lock().expect("seam").push((id.to_string(), 0));
    let refused = idx.remove_files_matching(&prefix(DIR)).await;
    seam.lock().expect("seam").retain(|(i, _)| i != id);
    assert!(refused.is_err(), "redb refused the delete: {refused:?}");
    assert!(idx.has_unsaved_files(), "an unfinished delete ended it");
    assert_eq!(map_ids_under(&idx, DIR).await, ids, "a retry needs them");

    let retry = idx.remove_files_matching(&prefix(DIR)).await;
    assert!(retry.is_ok(), "{retry:?}");
    assert_gone(&idx, &vectors, &ids).await;
}

/// Why: an eviction drops the refused chunks from memory, so neither the map
/// nor redb names the vectors. Red before the fix: the vector stays.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn removing_an_evicted_refused_file_takes_its_vectors() {
    for engine in [WordEngine::Memory, WordEngine::Tantivy] {
        println!("word engine: {engine:?}");
        remove_evicted_on(engine).await;
    }
}

async fn remove_evicted_on(engine: WordEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    let (idx, vectors) = on_engine(engine, "refused-evicted-13905", &redb).await;
    idx.index_file(KEPT, "fn kept() {}\n").await.expect("seed");
    let ids = refuse(&idx, &vectors).await;
    assert!(idx.reclaim_memory_now().await > 0, "precondition");

    idx.remove_file_committed(FILE).await.expect("remove");
    assert_gone(&idx, &vectors, &ids).await;
}

/// Why: the vector upsert runs after the delete of the old rows. When it
/// failed, the file was missing from every search with no mark. Red before the
/// fix at the mark.
/// What: an edit whose upsert fails must mark searches; the next write that
/// lands ends the mark, and so does a removal.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_vector_write_after_the_delete_marks_searches_until_a_write_lands() {
    for engine in [WordEngine::Memory, WordEngine::Tantivy] {
        println!("word engine: {engine:?}");
        failed_vector_write_on(engine).await;
    }
}

async fn failed_vector_write_on(engine: WordEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    let (idx, vectors) = on_engine(engine, "refused-vectors-13905", &redb).await;
    idx.index_file(KEPT, "fn kept() {}\n").await.expect("seed");
    idx.index_file(FILE, TEXT).await.expect("first version");
    let search = || async {
        let query = SearchQuery {
            text: "refused_q13905".into(),
            stage: Some(SearchStage::Lexical),
            ..Default::default()
        };
        let (hits, dropped) = idx.search_with_drops(&query).await.expect("search");
        let found = hits.iter().any(|h| h.file.ends_with(FILE));
        (found, dropped.index_changing)
    };
    assert_eq!(search().await, (true, false), "precondition");

    vectors.fail_upserts.store(true, Ordering::SeqCst);
    let outcome = idx.index_file(FILE, MOVED).await;
    vectors.fail_upserts.store(false, Ordering::SeqCst);
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(row_ids_under(&idx, DIR).is_empty(), "the old row left");
    assert_eq!(search().await, (false, true), "missing without a mark");

    idx.index_file(FILE, MOVED).await.expect("the next write");
    assert_eq!(search().await, (true, false), "the mark outlived it");

    vectors.fail_upserts.store(true, Ordering::SeqCst);
    let outcome = idx.index_file(FILE, TEXT).await;
    vectors.fail_upserts.store(false, Ordering::SeqCst);
    assert!(outcome.is_err(), "{outcome:?}");
    idx.remove_file_committed(FILE).await.expect("remove");
    assert_gone(&idx, &vectors, &[]).await;
}
