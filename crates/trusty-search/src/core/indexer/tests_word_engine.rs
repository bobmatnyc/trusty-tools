//! The indexer on the Tantivy word engine (#14194): the same chunks as with
//! the in-memory index, and nothing of Tantivy while the setting is `memory`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{CodeIndexer, SearchQuery};
use crate::core::corpus::CorpusStore;
use crate::core::lexical::{LaneState, LexicalLane, WordEngine};

const FILES: [(&str, &str); 4] = [
    (
        "src/auth.rs",
        "pub struct MyType { x: u32 }\nfn authenticate() {}\n",
    ),
    ("src/token.rs", "fn verify_token() { authenticate(); }\n"),
    ("lib/token.rs", "fn issue_token() {}\n"),
    (
        "docs/token.md",
        "# Token\n\nHow to authenticate with a token.\n",
    ),
];

/// An index over `dir`, on `engine` whatever the setting says.
///
/// Why: these tests shared one id. With `TRUSTY_LEXICAL_ENGINE=tantivy` each
/// index also got a lane in that id's data directory, and one directory belongs
/// to one lane, so a parallel test closed this one's before it was ready.
/// What: the engine is named before the corpus is attached. The id follows
/// `dir`, so a reopen keeps it and no other test has it.
fn indexer(dir: &Path, engine: WordEngine) -> CodeIndexer {
    let corpus = CorpusStore::open(&dir.join("index.redb")).unwrap();
    let own = dir.file_name().unwrap().to_string_lossy();
    let id = format!("word-engine-14194-{}", own.trim_start_matches('.'));
    let idx = CodeIndexer::new(&*id, dir);
    let mut idx = match engine {
        WordEngine::Memory => idx.with_memory_words(),
        WordEngine::Tantivy => idx.with_lexical_lane(LexicalLane::new(id, dir.join("lexical"))),
    };
    idx.set_corpus_store(Arc::new(corpus));
    idx
}

async fn seeded(dir: &Path, engine: WordEngine) -> CodeIndexer {
    let idx = indexer(dir, engine);
    let files: Vec<_> = FILES
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
    idx.index_files_batch(&files).await.unwrap();
    wait_ready(&idx).await;
    idx
}

async fn wait_ready(idx: &CodeIndexer) {
    let Some(lane) = idx.lexical_lane() else {
        return;
    };
    for _ in 0..2_000 {
        if lane.state() == LaneState::Ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the word index never became ready: {:?}", lane.status());
}

/// Ids of the word lane alone, for `text` below `prefix` in `repos`.
async fn words(
    idx: &CodeIndexer,
    text: &str,
    prefix: Option<&str>,
    repos: &[&str],
) -> BTreeSet<String> {
    let query = SearchQuery {
        text: text.to_string(),
        repos: repos.iter().map(|r| r.to_string()).collect(),
        ..Default::default()
    };
    let shapes = idx.chunk_id_shapes();
    let admits = |id: &str| {
        crate::core::store::path_match::matches_chunk_id(id, prefix, &query.repos, shapes)
    };
    let hits = idx.word_search(&query, 50, Some(&admits), prefix).await;
    hits.unwrap().0.into_iter().map(|(id, _)| id).collect()
}

async fn finds(idx: &CodeIndexer, text: &str) -> bool {
    let query = SearchQuery {
        text: text.to_string(),
        top_k: 5,
        expand_graph: false,
        ..Default::default()
    };
    !idx.search(&query).await.unwrap().is_empty()
}

/// Both engines match the same chunks; only `memory` fills the BM25 index, and
/// only `tantivy` makes files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn both_engines_match_the_same_chunks() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let memory = seeded(a.path(), WordEngine::Memory).await;
    let tantivy = seeded(b.path(), WordEngine::Tantivy).await;

    assert_eq!(memory.word_engine(), WordEngine::Memory);
    assert!(!a.path().join("lexical").exists(), "memory made word files");
    assert!(memory.bm25.read().await.len() >= FILES.len());
    assert!(b.path().join("lexical").join("meta.json").exists());
    assert!(tantivy.bm25.read().await.is_empty(), "BM25 is not built");
    let truncation = tantivy.bm25_truncation().await.unwrap();
    assert!(!truncation.truncated, "{truncation:?}");

    let scopes: [(Option<&str>, &[&str]); 5] = [
        (None, &[]),
        (Some("src"), &[]),
        (Some("src/token.rs"), &[]),
        (None, &["lib", "docs"]),
        (Some("missing"), &[]),
    ];
    for text in ["authenticate", "token", "MyType", "verify_token", "absent"] {
        for (prefix, repos) in scopes {
            let want = words(&memory, text, prefix, repos).await;
            let got = words(&tantivy, text, prefix, repos).await;
            assert_eq!(got, want, "{text} in {prefix:?} {repos:?}");
        }
        let lane = tantivy.lexical_lane().unwrap();
        let all = CodeIndexer::lexical_containing_all(lane, text)
            .await
            .unwrap();
        let bm25 = memory.bm25.read().await;
        let want = bm25.docs_containing_all(&trusty_common::bm25::tokenize(text));
        let want: BTreeSet<String> = want.into_iter().flatten().map(str::to_string).collect();
        assert_eq!(
            all.0.into_iter().collect::<BTreeSet<_>>(),
            want,
            "all of {text}"
        );
        assert_eq!(all.1, bm25.len());
    }
}

/// A saved chunk is found and a removed one is gone with no flush in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_edit_and_a_removal_show_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let idx = seeded(dir.path(), WordEngine::Tantivy).await;
    idx.index_file("src/auth.rs", "fn freshly_named() {}\n")
        .await
        .unwrap();
    assert!(!words(&idx, "freshly_named", None, &[]).await.is_empty());
    assert!(words(&idx, "MyType", None, &[]).await.is_empty());
    idx.remove_file("src/auth.rs").await.unwrap();
    assert!(words(&idx, "freshly_named", None, &[]).await.is_empty());
    assert!(
        idx.lexical_status().unwrap().pending > 0,
        "nothing was flushed"
    );
}

/// Eviction writes the changes out, frees entities and leaves search working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_evicted_index_holds_no_writer_and_still_answers() {
    let dir = tempfile::tempdir().unwrap();
    let idx = seeded(dir.path(), WordEngine::Tantivy).await;
    idx.index_file("src/new.rs", "fn brand_new() {}\n")
        .await
        .unwrap();
    assert!(idx.lexical_lane().unwrap().has_writer());
    assert!(idx.reclaim_memory_now().await > 0);
    assert!(idx.entities.read().await.is_empty(), "entities are evicted");
    for _ in 0..2_000 {
        if !idx.lexical_lane().unwrap().has_writer() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!idx.lexical_lane().unwrap().has_writer());
    assert_eq!(idx.lexical_status().unwrap().pending, 0);
    assert!(finds(&idx, "brand_new").await);
    assert!(finds(&idx, "MyType").await);
    assert!(
        idx.bm25.read().await.is_empty(),
        "rehydrate built no BM25 index"
    );
    assert!(!idx.lane_degraded());
}

/// Tantivy, then `memory` with an edit, then Tantivy again: right each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn switching_the_setting_back_and_forth_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let idx = seeded(dir.path(), WordEngine::Tantivy).await;
    assert!(close(idx).await, "flushed");

    let idx = indexer(dir.path(), WordEngine::Memory);
    idx.load_chunks_from_redb().await.unwrap();
    assert!(
        idx.bm25.read().await.len() >= FILES.len(),
        "rebuilt from redb"
    );
    assert!(!words(&idx, "authenticate", None, &[]).await.is_empty());
    idx.index_file("src/auth.rs", "fn while_on_memory() {}\n")
        .await
        .unwrap();
    close(idx).await;

    let idx = indexer(dir.path(), WordEngine::Tantivy);
    wait_ready(&idx).await;
    assert!(idx.lexical_status().unwrap().rebuild_reason.is_some());
    assert!(!words(&idx, "while_on_memory", None, &[]).await.is_empty());
    assert!(words(&idx, "MyType", None, &[]).await.is_empty());
}

/// Flush and drop `idx`, and wait until its redb file is closed.
async fn close(mut idx: CodeIndexer) -> bool {
    let lane = idx.lexical_lane().cloned();
    let store = idx.take_corpus_store().unwrap();
    let flushed = lane.is_some_and(|lane| {
        let flushed = lane.flush_blocking();
        lane.discard();
        flushed
    });
    drop(idx);
    for _ in 0..2_000 {
        if Arc::strong_count(&store) == 1 {
            return flushed;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the corpus store is still held");
}

async fn outcome(idx: &CodeIndexer, text: &str) -> super::SearchOutcome {
    let query = SearchQuery {
        text: text.to_string(),
        ..Default::default()
    };
    idx.search_with_outcome(&query).await.unwrap()
}

/// M2: the answer says what this query got, although the index is ready again
/// before anyone reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_answer_without_the_word_lane_says_so_after_the_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let idx = seeded(dir.path(), WordEngine::Tantivy).await;
    let lane = idx.lexical_lane().unwrap();
    assert!(!outcome(&idx, "authenticate").await.word_lane_degraded);
    let queue = crate::core::lexical::hold_rebuilds();
    lane.rebuild_now();
    while lane.state() != LaneState::Rebuilding {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let during = outcome(&idx, "authenticate").await;
    drop(queue);
    wait_ready(&idx).await;
    assert!(during.word_lane_degraded);
    assert!(!outcome(&idx, "authenticate").await.word_lane_degraded);
}

/// M5: a batch redb refuses is in the chunk map only; answers are marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_refused_redb_write_marks_the_answers() {
    let dir = tempfile::tempdir().unwrap();
    let idx = seeded(dir.path(), WordEngine::Tantivy).await;
    let chunks = idx.corpus_store().unwrap().load_all_chunks().unwrap();
    crate::core::corpus::test_support::break_chunks_table(&idx.corpus_store().unwrap()).unwrap();
    assert!(!idx.commit_corpus_to_redb(&chunks[..1], &[]).await);
    let query = SearchQuery {
        text: "authenticate".to_string(),
        ..Default::default()
    };
    assert!(idx.word_search(&query, 5, None, None).await.unwrap().1);
}

/// Why: #14528 — a park between a warm's corpus step and its word step left
/// nothing to wait on, and the warm reported the index ready.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_warm_of_an_unloaded_index_does_not_report_its_words_ready_14528() {
    let dir = tempfile::tempdir().unwrap();
    let mut idx = seeded(dir.path(), WordEngine::Tantivy).await;
    assert!(idx.reclaim_memory_now().await > 0, "setup: evicted");
    drop(idx.take_corpus_store().expect("setup: a corpus"));
    let idx = tokio::sync::RwLock::new(idx);
    assert!(super::warm_words(&idx).await.is_err());
}
