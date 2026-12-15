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
/// retryable, since no retry wires a store (#13424).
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
/// not retryable, since no retry wires an embedder (#13424).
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
/// `reason: no_vectors`, retryable because an embed pass can fill them.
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

/// The blocked gate during a queued rebuild is retryable: the rebuild
/// re-enables the lane (#13424).
/// Test: this test.
#[test]
fn a_vector_lane_blocked_during_a_queued_rebuild_is_retryable() {
    use crate::core::embedder_identity::EmbedderIdentity;
    use crate::core::indexer::vector_gate::VectorGate;
    let gate = VectorGate::default();
    gate.block(
        EmbedderIdentity::new("old-model", DIM, false),
        EmbedderIdentity::new("new-model", DIM, false),
    );
    let err = anyhow::Error::new(crate::core::indexer::VectorLaneBlocked {
        index_id: "semantic-blocked-13424".into(),
    });
    let (status, body) =
        super::degraded::vector_lane_refusal_from(&err, &gate).expect("a blocked refusal");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", body.0);
    assert_eq!(body.0["error"], "vector_lane_blocked", "{}", body.0);
    assert_eq!(
        body.0["vector_lane_block"]["rebuild"], "queued",
        "{}",
        body.0
    );
    assert_eq!(body.0["retryable"], true, "{}", body.0);
}
