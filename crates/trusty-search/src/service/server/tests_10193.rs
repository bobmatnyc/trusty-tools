//! #10193: the vector lane answers within `TRUSTY_VECTOR_LANE_DEADLINE_MS`,
//! or the reply comes from the lexical lanes, flagged degraded.
//!
//! Why: a first query on an idle, large mmap-view index traversed cold pages
//! for up to 34 s, past the 30 s query timeout, while BM25 had its answer.
//! What: handler-level tests against an index whose vector store takes
//! [`COLD_TRAVERSE`] to answer, on a paused tokio clock, so the times below
//! are virtual and exact.
//! Test: this file.

use super::*;
use crate::core::chunker::{ChunkType, RawChunk};
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::indexer::{CodeIndexer, ParsedBatch};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
use crate::core::store::{UsearchStore, VectorHit, VectorStore};
use axum::http::StatusCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::Instant;

/// How long the cold store's search takes: past the 30 s query timeout, like
/// the measured 34 s traversal.
const COLD_TRAVERSE: Duration = Duration::from_secs(40);
/// The default vector-lane deadline (`DEFAULT_VECTOR_LANE_DEADLINE_MS`).
/// The tests leave `TRUSTY_VECTOR_LANE_DEADLINE_MS` unset: every search reads
/// it, so a test that wrote it would race every other search test.
/// #10193 critic: 600 ms, so the whole reply fits [`REPLY_BUDGET`].
const DEADLINE: Duration = Duration::from_millis(600);
/// Allowed time past the deadline for fusion and the reply. Pre-fix the reply
/// waits out [`COLD_TRAVERSE`], or the old 1.5 s deadline, which this bound
/// excludes.
const SLACK: Duration = Duration::from_millis(500);
/// #10193 acceptance criterion 1: the whole reply, not the lane alone.
const REPLY_BUDGET: Duration = Duration::from_millis(1_500);

/// A `UsearchStore` whose searches wait `delay` first, standing in for a
/// traversal that page-faults through a cold mmap view.
struct ColdTraverseStore {
    inner: UsearchStore,
    delay: Duration,
}

#[async_trait::async_trait]
impl VectorStore for ColdTraverseStore {
    async fn upsert(&self, id: &str, embedding: Vec<f32>) -> anyhow::Result<()> {
        self.inner.upsert(id, embedding).await
    }
    async fn search(&self, query: &[f32], top_k: usize) -> anyhow::Result<Vec<VectorHit>> {
        tokio::time::sleep(self.delay).await;
        self.inner.search(query, top_k).await
    }
    async fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.inner.remove(id).await
    }
    async fn len(&self) -> anyhow::Result<usize> {
        self.inner.len().await
    }
    async fn upsert_batch(&self, items: &[(String, Vec<f32>)]) -> anyhow::Result<()> {
        self.inner.upsert_batch(items).await
    }
    async fn contains(&self, id: &str) -> bool {
        self.inner.contains(id).await
    }
    async fn contains_many(&self, ids: &[String]) -> Vec<bool> {
        self.inner.contains_many(ids).await
    }
    async fn ids_where(
        &self,
        keep: &(dyn for<'a> Fn(&'a str) -> bool + Send + Sync),
    ) -> anyhow::Result<Vec<String>> {
        self.inner.ids_where(keep).await
    }
}

/// One index with a lexically-findable chunk whose stored vector is the one
/// every query embeds to, every stage `Ready`, and a store whose searches
/// take `delay`.
async fn state_with_store_delay(
    id: &str,
    delay: Duration,
) -> (Arc<SearchAppState>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn VectorStore> = Arc::new(ColdTraverseStore {
        inner: UsearchStore::new(8).expect("usearch"),
        delay,
    });
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));
    let indexer = CodeIndexer::new(id, tmp.path()).with_components(Arc::clone(&embedder), store);
    let chunk = RawChunk {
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
    };
    let parsed = ParsedBatch {
        chunks: vec![chunk],
        embeddings: vec![Some(vec![0.5; 8])],
        entities_by_file: vec![],
        parse_ms: 0,
        embed_ms: 0,
        vector_count: 1,
    };
    indexer
        .commit_parsed_batch(parsed, false)
        .await
        .expect("commit");
    let handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    );
    {
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::Ready;
        stages.semantic.status = StageStatus::Ready;
        stages.graph.status = StageStatus::Ready;
    }
    let registry = IndexRegistry::new();
    registry.register(handle);
    let state = Arc::new(SearchAppState::new(registry).with_embedder(embedder));
    (state, tmp)
}

type SearchReply = Result<serde_json::Value, (StatusCode, serde_json::Value)>;

async fn search(state: &Arc<SearchAppState>, id: &str, text: &str) -> SearchReply {
    let query = serde_json::from_value(serde_json::json!({ "text": text })).expect("SearchQuery");
    super::search_report(state, id, query).await
}

/// A vector lane slower than its deadline: the reply arrives at the
/// deadline, carries the lexical hit, and says the vector lane is missing.
///
/// Pre-fix the reply waited out [`COLD_TRAVERSE`] (or the 30 s query timeout
/// on the real store, whose traversal blocked the async worker).
/// Test: this test.
#[tokio::test(start_paused = true)]
// #9684: reaches the registry through `search_report`.
#[serial_test::parallel]
async fn a_cold_vector_lane_answers_lexically_at_its_deadline() {
    let id = "cold-vector-10193";
    let (state, _tmp) = state_with_store_delay(id, COLD_TRAVERSE).await;

    let started = Instant::now();
    let body = search(&state, id, "authenticate session token")
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= DEADLINE && elapsed < DEADLINE + SLACK,
        "the reply must arrive at the vector-lane deadline, not after the \
         traversal: {elapsed:?}"
    );
    assert!(
        DEADLINE + SLACK < REPLY_BUDGET,
        "the deadline leaves room for post-lane work inside the reply budget"
    );
    let results = body["results"].as_array().expect("results array");
    assert!(
        results.iter().any(|r| r["id"] == "auth.rs:1:3"),
        "the lexical lane must answer: {body}"
    );
    let meta = &body["meta"];
    assert_eq!(
        meta["vector_unavailable"], true,
        "degraded, not full: {body}"
    );
    let why = meta["embedder_error"].as_str().unwrap_or_default();
    assert!(
        why.contains("vector lane") && why.contains("TRUSTY_VECTOR_LANE_DEADLINE_MS"),
        "the reply names the missing lane and its deadline: {body}"
    );
    assert_eq!(meta["timings"]["vector_deadline_missed"], true, "{body}");
}

/// A vector lane inside its deadline is not flagged: the deadline degrades
/// only a lane that missed it.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_vector_lane_inside_its_deadline_is_not_flagged() {
    let id = "warm-vector-10193";
    let (state, _tmp) = state_with_store_delay(id, Duration::from_millis(200)).await;

    let body = search(&state, id, "authenticate session token")
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    let meta = &body["meta"];
    assert_eq!(meta["vector_unavailable"], false, "{body}");
    assert_eq!(meta["embedder_error"], serde_json::Value::Null, "{body}");
    assert_eq!(meta["timings"]["vector_deadline_missed"], false, "{body}");
}

/// #10193 critic finding 1: the all-index fan-out carries a per-index vector
/// lane miss into `partial`, and names the index.
///
/// Pre-fix the fan-out kept only the rows and answered `partial: false`.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_cold_vector_lane_marks_the_fan_out_partial() {
    let id = "cold-fanout-10193";
    let (state, _tmp) = state_with_store_delay(id, COLD_TRAVERSE).await;
    let req: GlobalSearchRequest =
        serde_json::from_value(serde_json::json!({ "query": "authenticate session token" }))
            .expect("request");

    let body = super::search_global::global_search_report(&state, req)
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    assert_eq!(body["indexes_searched"], serde_json::json!([id]), "{body}");
    assert_eq!(body["partial"], true, "a lane miss is partial: {body}");
    assert_eq!(
        body["vector_degraded_index_ids"],
        serde_json::json!([id]),
        "{body}"
    );
}

/// A fan-out whose vector lanes answer stays full.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_warm_vector_lane_keeps_the_fan_out_full() {
    let id = "warm-fanout-10193";
    let (state, _tmp) = state_with_store_delay(id, Duration::from_millis(10)).await;
    let req: GlobalSearchRequest =
        serde_json::from_value(serde_json::json!({ "query": "authenticate session token" }))
            .expect("request");

    let body = super::search_global::global_search_report(&state, req)
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    assert_eq!(body["partial"], false, "{body}");
    assert_eq!(
        body["vector_degraded_index_ids"],
        serde_json::json!([]),
        "{body}"
    );
}

/// #10193 critic finding 2: blended typeahead says it is partial when the
/// vector lane missed. Pre-fix the body had no such field.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_cold_vector_lane_marks_blended_typeahead_partial() {
    use crate::core::indexer::typeahead::TypeaheadMode;
    let id = "cold-typeahead-10193";
    let (state, _tmp) = state_with_store_delay(id, COLD_TRAVERSE).await;
    let params = super::typeahead::TypeaheadParams {
        q: "authenticate session".into(),
        limit: None,
        mode: Some(TypeaheadMode::Blended),
    };

    let reply = super::typeahead::typeahead_report(&state, id, params)
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    let body = serde_json::to_value(&reply).expect("serialise");
    assert_eq!(body["partial"], true, "{body}");
    let why = body["partial_reason"].as_str().unwrap_or_default();
    assert!(why.contains("vector lane"), "{body}");
}

/// #10193 critic finding 2: chat context built from a degraded search tells
/// the model, and reports the reason. Pre-fix the context read as full.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_cold_vector_lane_marks_chat_context_partial() {
    let id = "cold-chat-10193";
    let (state, _tmp) = state_with_store_delay(id, COLD_TRAVERSE).await;

    let (context, sources, partial) =
        crate::service::ui::search_for_context(&state, id, "authenticate session token", 5)
            .await
            .expect("context");
    assert!(!sources.is_empty(), "the lexical hit is context");
    assert!(context.starts_with("[Partial results"), "{context}");
    assert!(
        partial.is_some_and(|why| why.contains("vector lane")),
        "the reason reaches the chat reply"
    );
}

/// A chat provider that answers one fixed delta, so `chat_report` runs to its
/// reply without a network call.
struct CannedChatProvider;

#[async_trait::async_trait]
impl trusty_common::ChatProvider for CannedChatProvider {
    fn name(&self) -> &str {
        "canned"
    }
    fn model(&self) -> &str {
        "canned-model"
    }
    async fn chat_stream(
        &self,
        _messages: Vec<trusty_common::ChatMessage>,
        _tools: Vec<trusty_common::ToolDef>,
        tx: tokio::sync::mpsc::Sender<trusty_common::ChatEvent>,
    ) -> anyhow::Result<()> {
        let _ = tx.send(trusty_common::ChatEvent::Delta("ok".into())).await;
        let _ = tx.send(trusty_common::ChatEvent::Done).await;
        Ok(())
    }
}

/// Why: #10193 reviewer: the `search.chat` reply's `context_partial` fields
/// (`service::ui::chat_report`) had no test; only `search_for_context` did.
/// What: a cold vector lane, then an unknown index, each answer a chat reply
/// with `context_partial: true` and a reason. Pre-fix the reply had neither
/// field, so the first assertion fails on `Null`.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_cold_vector_lane_marks_the_chat_reply_partial_10193() {
    let id = "cold-chat-reply-10193";
    let (state, _tmp) = state_with_store_delay(id, COLD_TRAVERSE).await;
    let provider: Arc<dyn trusty_common::ChatProvider> = Arc::new(CannedChatProvider);
    assert!(
        state.chat_provider.set(Some(provider)).is_ok(),
        "fresh cell"
    );
    let ask = |index_id: &str| -> crate::service::ui::ChatRequest {
        serde_json::from_value(serde_json::json!({
            "index_id": index_id,
            "message": "authenticate session token",
        }))
        .expect("ChatRequest")
    };

    let body = crate::service::ui::chat_report(&state, ask(id))
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    assert_eq!(
        body["context_partial"], true,
        "a vector-lane miss makes the chat reply partial: {body}"
    );
    let why = body["context_partial_reason"].as_str().unwrap_or_default();
    assert!(
        why.contains("vector lane"),
        "the reply names the lane: {body}"
    );
    assert_eq!(body["reply"], "ok", "{body}");

    let body = crate::service::ui::chat_report(&state, ask("absent-10193"))
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));
    assert_eq!(
        body["context_partial"], true,
        "a reply with no context is partial: {body}"
    );
    assert_eq!(body["context_partial_reason"], "index not found", "{body}");
}
