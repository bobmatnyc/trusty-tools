//! #13406: a pinned semantic query whose vector lane cannot run is refused,
//! never answered with an empty success page.
//!
//! Why: the semantic stage is vector-only, so with no vector store, no query
//! vector, or a corpus whose chunks hold no vectors it has nothing to rank.
//! Before #13406 the BM25 lane filled the page; after it, the page came back
//! empty under a `200`, which reads as "nothing matched".
//! What: handler-level tests, one per missing piece, each expecting the
//! `503 vector_unavailable` family with its own `reason`, plus a control: an
//! index whose lane runs over an empty corpus still answers an empty `200`.
//! Test: this file.

use super::*;
use crate::core::chunker::{ChunkType, RawChunk};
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

/// Register `indexer` with every stage `Ready`, so the handler's own #5068
/// stage check passes and the query reaches the vector-only path.
async fn state_with(
    id: &str,
    indexer: CodeIndexer,
    root: &std::path::Path,
    with_chunk: bool,
) -> Arc<SearchAppState> {
    if with_chunk {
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

/// Assert the reply is the `503 vector_unavailable` refusal with `reason`.
fn assert_refused(reply: SearchReply, reason: &str) {
    let (status, body) = reply.expect_err("a semantic lane that cannot run must refuse");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "vector_unavailable", "{body}");
    assert_eq!(body["reason"], reason, "{body}");
    assert_eq!(body["retryable"], true, "{body}");
}

/// No vector store wired: refused with `reason: no_vector_store`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_with_no_vector_store_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-no-store-13406";
    let state = state_with(id, CodeIndexer::new(id, tmp.path()), tmp.path(), true).await;
    assert_refused(semantic(&state, id).await, "no_vector_store");
}

/// A store but no embedder, so no query vector: `reason: no_query_vector`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_semantic_query_with_no_query_vector_is_503_not_an_empty_page() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let id = "semantic-no-vector-13406";
    let mut indexer = CodeIndexer::new(id, tmp.path());
    indexer.set_store(Arc::new(UsearchStore::new(DIM).expect("usearch")));
    let state = state_with(id, indexer, tmp.path(), true).await;
    assert_refused(semantic(&state, id).await, "no_query_vector");
}

/// The corpus holds a chunk but the store holds no vector for it:
/// `reason: no_vectors`. This is the shape the #10194 fixture had (#13406).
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
    assert_refused(semantic(&state, id).await, "no_vectors");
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
