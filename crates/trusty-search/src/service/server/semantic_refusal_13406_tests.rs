//! #13406: a pinned semantic query whose vector lane cannot run is refused,
//! never answered with an empty success page.
//!
//! Why: the semantic stage is vector-only, so with no vector store, no query
//! vector, or a corpus whose chunks hold no vectors it has nothing to rank.
//! Before #13406 the BM25 lane filled the page; after it, the page came back
//! empty under a `200`, which reads as "nothing matched".
//! What: handler-level tests, one per missing piece, each expecting the
//! `503 vector_unavailable` family with its own `reason` (one of them over an
//! idle-evicted chunk map), plus a control: an index whose lane runs over an
//! empty corpus still answers an empty `200`.
//! Test: this file.

use super::*;
use crate::core::chunker::{ChunkType, RawChunk};
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::indexer::{CodeIndexer, ParsedBatch};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
use crate::core::store::{UsearchStore, VectorStore};
use axum::http::StatusCode;
use std::sync::Arc;
use tokio::sync::RwLock;

const DIM: usize = 8;

/// One lexically-findable chunk with no vector.
fn chunk() -> RawChunk {
    RawChunk {
        id: "auth.rs:1:3".into(),
        file: "auth.rs".into(),
        start_line: 1,
        end_line: 3,
        content: "fn authenticate_session_token() { verify_session_token(); }".into(),
        function_name: Some("authenticate_session_token".into()),
        language: Some("rust".into()),
        chunk_type: ChunkType::Code,
        calls: vec![],
        inherits_from: vec![],
        chunk_depth: 0,
        parent_chunk_id: None,
        child_chunk_ids: vec![],
        nlp_keywords: vec![],
        nlp_code_refs: vec![],
        virtual_terms: vec![],
    }
}

/// Commit [`chunk`] with no embedding, so the store gains no vector for it.
async fn commit_chunk(indexer: &CodeIndexer) {
    let parsed = ParsedBatch {
        chunks: vec![chunk()],
        embeddings: vec![None],
        entities_by_file: vec![],
        parse_ms: 0,
        embed_ms: 0,
        vector_count: 0,
    };
    indexer
        .commit_parsed_batch(parsed, false)
        .await
        .expect("commit");
}

/// Register `indexer` with every stage `Ready`, so the handler's own #5068
/// stage check passes and the query reaches the vector-only path.
async fn state_with(
    id: &str,
    indexer: CodeIndexer,
    root: &std::path::Path,
    with_chunk: bool,
) -> Arc<SearchAppState> {
    if with_chunk {
        commit_chunk(&indexer).await;
    }
    let handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(RwLock::new(indexer)),
        root.to_path_buf(),
    );
    {
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::Ready;
        stages.semantic.status = StageStatus::Ready;
        stages.graph.status = StageStatus::Ready;
    }
    let registry = IndexRegistry::new();
    registry.register(handle);
    Arc::new(SearchAppState::new(registry))
}

type SearchReply = Result<serde_json::Value, (StatusCode, serde_json::Value)>;

async fn semantic(state: &Arc<SearchAppState>, id: &str) -> SearchReply {
    let query = serde_json::from_value(serde_json::json!({
        "text": "authenticate session token",
        "stage": "semantic",
    }))
    .expect("SearchQuery");
    super::search_report(state, id, query).await
}

/// Assert the reply is the `503 vector_unavailable` refusal with `reason`
/// and the `retryable` verdict that reason earns (#13424).
fn assert_refused(reply: SearchReply, reason: &str, retryable: bool) {
    let (status, body) = reply.expect_err("a semantic lane that cannot run must refuse");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "vector_unavailable", "{body}");
    assert_eq!(body["reason"], reason, "{body}");
    assert_eq!(body["retryable"], retryable, "{body}");
}

/// No vector store wired: refused with `reason: no_vector_store`, not
/// retryable — a configuration state no retry clears (#13424).
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_with_no_vector_store_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-no-store-13406";
    let state = state_with(id, CodeIndexer::new(id, tmp.path()), tmp.path(), true).await;
    assert_refused(semantic(&state, id).await, "no_vector_store", false);
}

/// A store but no embedder, so no query vector: `reason: no_query_vector`,
/// not retryable — a configuration state no retry clears (#13424).
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_with_no_query_vector_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-no-vector-13406";
    let mut indexer = CodeIndexer::new(id, tmp.path());
    indexer.set_store(Arc::new(UsearchStore::new(DIM).expect("usearch")));
    let state = state_with(id, indexer, tmp.path(), true).await;
    assert_refused(semantic(&state, id).await, "no_query_vector", false);
}

/// The corpus holds a chunk but the store holds no vector for it:
/// `reason: no_vectors`, retryable — an embed pass fills them (#13424).
/// This is the shape the #10194 fixture had (#13406).
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_over_chunks_with_no_vectors_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-no-chunk-vectors-13406";
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM));
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let indexer = CodeIndexer::new(id, tmp.path()).with_components(embedder, store);
    let state = state_with(id, indexer, tmp.path(), true).await;
    assert_refused(semantic(&state, id).await, "no_vectors", true);
}

/// The chunk map is idle-evicted while the durable corpus holds the chunk and
/// the store holds no vector: still `reason: no_vectors`, never an empty `200`.
/// The test holds the corpus scan gate so the query's rehydrate cannot refill
/// the map before the guard reads it (#13406).
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_over_evicted_chunks_with_no_vectors_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-evicted-no-vectors-13406";
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM));
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let mut indexer = CodeIndexer::new(id, tmp.path()).with_components(embedder, store);
    let corpus = CorpusStore::open(&tmp.path().join("index.redb")).expect("open corpus");
    indexer.set_corpus_store(Arc::new(corpus));
    commit_chunk(&indexer).await;
    let evicted = indexer
        .evict_chunks_if_idle(std::time::Duration::from_nanos(1))
        .await;
    assert_eq!(evicted, 1, "the chunk map must be evicted for this test");
    assert_eq!(indexer.chunk_count(), 0, "the in-memory map reads empty");
    // Keep the detached rehydrate from refilling the map during the query.
    let _scan_hold = indexer.scan_gate_for_test().read_owned().await;
    let state = state_with(id, indexer, tmp.path(), false).await;
    let reply = tokio::time::timeout(std::time::Duration::from_secs(60), semantic(&state, id))
        .await
        .expect("the query must not wait on the held rehydrate");
    assert_refused(reply, "no_vectors", true);
}

/// Control: the lane runs over an empty corpus, so an empty `200` is the
/// correct answer and the refusal must not fire.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_over_an_empty_index_is_an_empty_200() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-empty-index-13406";
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM));
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let indexer = CodeIndexer::new(id, tmp.path()).with_components(embedder, store);
    let state = state_with(id, indexer, tmp.path(), false).await;
    let body = semantic(&state, id)
        .await
        .unwrap_or_else(|(s, b)| panic!("an empty index answers 200, got {s}: {b}"));
    let rows = body["results"].as_array().expect("results array");
    assert!(rows.is_empty(), "{body}");
}

/// A state serving one index with the given vector settings and semantic stage.
async fn stage_state(
    id: &str,
    lexical_only: bool,
    skip_vector: bool,
    semantic: StageStatus,
) -> Arc<SearchAppState> {
    let root = std::path::PathBuf::from(format!("/nonexistent/trusty-13424-{id}"));
    let indexer = CodeIndexer::new(id, &root);
    let mut handle = IndexHandle::bare(IndexId::new(id), Arc::new(RwLock::new(indexer)), root);
    handle.lexical_only = lexical_only;
    handle.skip_vector = skip_vector;
    {
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::Ready;
        stages.semantic.status = semantic;
    }
    let registry = IndexRegistry::new();
    registry.register(handle);
    Arc::new(SearchAppState::new(registry))
}

/// #13424: a `lexical_only` index never gets vectors, so its refusal is the
/// configuration one and a caller that honours `retryable` stops. The remedy
/// is to register the index again: `PATCH .../config` cannot add the vectors.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_on_a_lexical_only_index_is_not_retryable() {
    let id = "semantic-lexical-only-13424";
    let state = stage_state(id, true, false, StageStatus::Skipped).await;
    let reply = semantic(&state, id).await;
    assert_refused(reply.clone(), "skipped_by_config", false);
    let (_, body) = reply.expect_err("refused above");
    let message = body["message"].as_str().expect("message");
    assert!(message.contains("without lexical_only"), "{message}");
    assert!(!message.contains("PATCH"), "{message}");
}

/// #13424: the `skip_vector` remedy names the field `PATCH .../config` reads.
/// It is `vector`; an unknown `skip_vector` key is ignored without an error.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn the_skip_vector_remedy_names_the_config_field_that_exists() {
    let id = "semantic-skip-vector-13424";
    let state = stage_state(id, false, true, StageStatus::Skipped).await;
    let reply = semantic(&state, id).await;
    assert_refused(reply.clone(), "skipped_by_config", false);
    let (_, body) = reply.expect_err("refused above");
    let message = body["message"].as_str().expect("message");
    assert!(message.contains("{\"vector\": true}"), "{message}");
}

/// #13424 guard: no state that can still clear becomes permanent. With neither
/// setting on, every stage short of `Ready` stays retryable — `Skipped`
/// included, which a `PATCH {vector: false}` shows before its new handle is
/// registered. A running pass on a `lexical_only` index (a `vector` toggle off
/// and on starts one) also ends by itself.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_lane_that_can_still_become_ready_stays_retryable() {
    for (lexical_only, semantic_stage) in [
        (false, StageStatus::Pending),
        (false, StageStatus::InProgress),
        (false, StageStatus::Failed),
        (false, StageStatus::Skipped),
        (true, StageStatus::InProgress),
    ] {
        let id = "semantic-transient-13424";
        let state = stage_state(id, lexical_only, false, semantic_stage).await;
        assert_refused(semantic(&state, id).await, "stage_not_ready", true);
    }
}

/// #13424: `PATCH {vector: true}` sets the stage `InProgress` before it
/// registers the handle that carries `skip_vector: false`. A query in that
/// window reads the old flag beside the running stage and must be retryable.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_query_while_vectors_are_being_turned_on_is_retryable() {
    let id = "semantic-turning-on-13424";
    let state = stage_state(id, false, true, StageStatus::InProgress).await;
    assert_refused(semantic(&state, id).await, "stage_not_ready", true);
}

/// #13424: an unpinned query on a `lexical_only` index says the vector lane is
/// off by configuration, the same split the 503 body carries.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_unpinned_query_on_a_lexical_only_index_reports_the_config_state() {
    let id = "unpinned-lexical-only-13424";
    let state = stage_state(id, true, false, StageStatus::Skipped).await;
    let query =
        serde_json::from_value(serde_json::json!({ "text": "session" })).expect("SearchQuery");
    let body = super::search_report(&state, id, query)
        .await
        .unwrap_or_else(|(s, b)| panic!("an unpinned query degrades, got {s}: {b}"));
    assert_eq!(body["meta"]["vector_unavailable"], true, "{body}");
    assert_eq!(body["meta"]["vector_disabled_by_config"], true, "{body}");
}
