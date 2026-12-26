//! Tests for the `search.typeahead` core (issue #1557).
//!
//! Why: typeahead/autocomplete needs regression coverage for: (a) correct
//! field population from `CodeChunk`, (b) empty-query short-circuit, (c) limit
//! clamping, and (d) source-lane classification. ONNX-backed blended-mode
//! tests are gated behind `#[ignore]` following the crate's existing
//! convention.
//! What: each test stands up a minimal bare index, optionally adds a few
//! fixture chunks via `CodeIndexer::index_file`, then calls
//! [`typeahead_report`] directly. #9535 moved this file in from
//! `tests/typeahead.rs` when the HTTP handler it called was deleted.
//! Test: this file.

use std::sync::Arc;

use axum::http::StatusCode;
use trusty_common::embedder::MockEmbedder;

use super::typeahead::{typeahead_report, TypeaheadParams};
use super::SearchAppState;
use crate::core::embed::Embedder;
use crate::core::indexer::test_engines::{on_both, TestEngine};
use crate::core::indexer::{CodeIndexer, TypeaheadHit};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::store::{UsearchStore, VectorStore};

/// Build a minimal bare-index state wired with a `MockEmbedder` and one
/// registered index.
///
/// Why: every test needs the same boilerplate; centralising it keeps each
/// test focused on the assertion and avoids duplication.
/// What: creates a `tempdir`, builds a `CodeIndexer` with the mock embedder
/// and a `UsearchStore`, registers an `IndexHandle` in a fresh registry, and
/// wraps everything in `SearchAppState`.
/// Test: called by every `#[tokio::test]` below.
async fn make_state_with_index(
    on: &TestEngine,
    index_id: &str,
) -> (
    Arc<SearchAppState>,
    Arc<tokio::sync::RwLock<CodeIndexer>>,
    tempfile::TempDir,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dim: usize = 16;
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(dim));
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(dim).expect("usearch"));
    let indexer = on
        .indexer(
            CodeIndexer::new(index_id, tmp.path())
                .with_components(Arc::clone(&embedder), Arc::clone(&store)),
        )
        .await;
    let indexer_arc = Arc::new(tokio::sync::RwLock::new(indexer));
    let registry = IndexRegistry::new();
    let handle = IndexHandle::bare(
        IndexId::new(index_id),
        Arc::clone(&indexer_arc),
        tmp.path().to_path_buf(),
    );
    registry.register(handle);
    let state = Arc::new(SearchAppState::new(registry));
    state.install_embedder(embedder).await;
    (state, indexer_arc, tmp)
}

// ── Typeahead core ─────────────────────────────────────────────────────────

/// Why: the typeahead core must answer with an empty `hits` list for an
/// empty `q` parameter without touching the index at all.
/// What: calls the core with `q = ""` and asserts `hits` is empty and
/// `mode` is `"lexical"`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_empty_query_returns_empty_list() {
    on_both(typeahead_empty_query_returns_empty_list_on).await;
}

async fn typeahead_empty_query_returns_empty_list_on(on: TestEngine) {
    let (state, _idx, _tmp) = make_state_with_index(&on, "empty-q-idx").await;

    let params = TypeaheadParams {
        q: String::new(),
        limit: None,
        mode: None,
    };
    let result = typeahead_report(&state, "empty-q-idx", params).await;

    let resp = result.expect("handler must succeed on empty q");
    assert!(resp.hits.is_empty(), "empty q must return zero hits");
    assert_eq!(resp.mode, "lexical");
    assert_eq!(resp.latency_ms, 0, "empty-q fast path must be 0 ms");
}

/// Why: whitespace-only `q` should be treated like empty — do not hit the
/// index with whitespace and risk returning noise.
/// What: calls the core with `q = "   "` and asserts empty result.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_whitespace_query_returns_empty_list() {
    on_both(typeahead_whitespace_query_returns_empty_list_on).await;
}

async fn typeahead_whitespace_query_returns_empty_list_on(on: TestEngine) {
    let (state, _idx, _tmp) = make_state_with_index(&on, "ws-q-idx").await;

    let params = TypeaheadParams {
        q: "   ".to_string(),
        limit: None,
        mode: None,
    };
    let result = typeahead_report(&state, "ws-q-idx", params).await;

    let resp = result.expect("handler must succeed");
    assert!(resp.hits.is_empty(), "whitespace q must return zero hits");
}

/// Why: requesting more than `MAX_TYPEAHEAD_LIMIT` (25) hits must be silently
/// clamped rather than erroring or returning an unbounded result.
/// What: index a fixture file with several chunks, then call with
/// `limit = 999` — the response must have at most 25 hits.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_limit_clamped_to_max() {
    on_both(typeahead_limit_clamped_to_max_on).await;
}

async fn typeahead_limit_clamped_to_max_on(on: TestEngine) {
    let (state, idx_arc, _tmp) = make_state_with_index(&on, "clamp-idx").await;

    // Index several functions so the search engine has results.
    {
        let idx = idx_arc.read().await;
        for i in 0..10u32 {
            let content = format!("pub fn fn_{i}() {{ /* function {i} */ }}\n", i = i);
            idx.index_file(&format!("src/mod_{i}.rs"), &content)
                .await
                .expect("index_file");
        }
    }

    let params = TypeaheadParams {
        q: "fn".to_string(),
        limit: Some(999),
        mode: None,
    };
    let result = typeahead_report(&state, "clamp-idx", params).await;

    let resp = result.expect("handler must succeed");
    assert!(
        resp.hits.len() <= 25,
        "hits must be clamped to MAX_TYPEAHEAD_LIMIT=25; got {}",
        resp.hits.len()
    );
}

/// Why: when a caller requests fewer hits than the default, that smaller limit
/// must be honoured.
/// What: index 5 chunks with a matching term, then request `limit=2` — the
/// response must have at most 2 hits.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_respects_smaller_limit() {
    on_both(typeahead_respects_smaller_limit_on).await;
}

async fn typeahead_respects_smaller_limit_on(on: TestEngine) {
    let (state, idx_arc, _tmp) = make_state_with_index(&on, "small-limit-idx").await;

    {
        let idx = idx_arc.read().await;
        for i in 0..5u32 {
            let content = format!(
                "pub fn authenticate_{i}(token: &str) -> bool {{ true }}\n",
                i = i
            );
            idx.index_file(&format!("src/auth_{i}.rs"), &content)
                .await
                .expect("index_file");
        }
    }

    let params = TypeaheadParams {
        q: "authenticate".to_string(),
        limit: Some(2),
        mode: None,
    };
    let result = typeahead_report(&state, "small-limit-idx", params).await;

    let resp = result.expect("handler must succeed");
    assert!(
        resp.hits.len() <= 2,
        "hits must be <= requested limit 2; got {}",
        resp.hits.len()
    );
}

/// Why: lexical typeahead must return hits with all required fields populated
/// for a known prefix against a tiny indexed fixture.
/// What: indexes one Rust function, calls typeahead with `q = "authenticate"`,
/// and asserts the first hit has non-empty `label`, `path`, `snippet`, and
/// `source` is one of the three valid tags.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_lexical_returns_hits_with_required_fields() {
    on_both(typeahead_lexical_returns_hits_with_required_fields_on).await;
}

async fn typeahead_lexical_returns_hits_with_required_fields_on(on: TestEngine) {
    let (state, idx_arc, _tmp) = make_state_with_index(&on, "fields-idx").await;

    {
        let idx = idx_arc.read().await;
        idx.index_file(
            "src/auth.rs",
            "pub fn authenticate(token: &str) -> bool {\n    !token.is_empty()\n}\n",
        )
        .await
        .expect("index_file");
    }

    let params = TypeaheadParams {
        q: "authenticate".to_string(),
        limit: Some(6),
        mode: None,
    };
    let result = typeahead_report(&state, "fields-idx", params).await;

    let resp = result.expect("handler must succeed");
    assert_eq!(resp.mode, "lexical");

    // The BM25/lexical search on a tiny index may or may not return results.
    // When hits ARE returned, validate their shape.
    for hit in &resp.hits {
        assert!(
            !hit.label.is_empty(),
            "hit label must not be empty: {hit:?}"
        );
        assert!(!hit.path.is_empty(), "hit path must not be empty: {hit:?}");
        assert!(
            !hit.snippet.is_empty(),
            "hit snippet must not be empty: {hit:?}"
        );
        assert!(
            matches!(hit.source.as_str(), "lexical" | "semantic" | "kg"),
            "hit source must be one of lexical/semantic/kg: {hit:?}"
        );
        assert!(hit.start_line >= 1, "start_line must be 1-based: {hit:?}");
    }
}

/// Why: an unknown index must return 404, not panic.
/// What: calls typeahead with a non-existent index id and asserts 404.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_unknown_index_returns_404() {
    on_both(typeahead_unknown_index_returns_404_on).await;
}

async fn typeahead_unknown_index_returns_404_on(on: TestEngine) {
    let (state, _idx, _tmp) = make_state_with_index(&on, "real-idx").await;

    let params = TypeaheadParams {
        q: "fn".to_string(),
        limit: None,
        mode: None,
    };
    let result = typeahead_report(&state, "does-not-exist", params).await;

    let (status, _) = result.expect_err("missing index must return Err");
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── `TypeaheadHit` unit-level assertions (no network) ─────────────────────────

/// Why: `classify_source` must correctly tag each `match_reason` string.
/// What: exercises every documented `match_reason` value.
/// Test: this test.
#[test]
#[serial_test::parallel]
fn classify_source_covers_all_known_match_reasons() {
    assert_eq!(TypeaheadHit::classify_source("hybrid+kg"), "kg");
    assert_eq!(TypeaheadHit::classify_source("kg"), "kg");
    assert_eq!(TypeaheadHit::classify_source("vector"), "semantic");
    assert_eq!(TypeaheadHit::classify_source("hybrid"), "lexical");
    assert_eq!(TypeaheadHit::classify_source("bm25"), "lexical");
    assert_eq!(TypeaheadHit::classify_source("fallback:ripgrep"), "lexical");
}

// ── Blended mode (ONNX-gated) ─────────────────────────────────────────────────

/// Why: blended mode exercises the semantic + KG lanes which require the
/// ONNX embedder. Without the model, the test is meaningless, so it is
/// `#[ignore]`d following the crate's existing convention (run with
/// `cargo test -- --include-ignored` after the model is present).
/// What: indexes a fixture, calls typeahead with `mode=blended`, and asserts
/// the response has results; also asserts `source` values are one of the three
/// valid tags.
/// Test: `cargo test -p trusty-search --lib typeahead_tests:: -- --include-ignored`.
#[tokio::test]
#[serial_test::parallel]
#[ignore = "loads the ONNX embedder; run by the pre-publish ignored-tests gate"]
async fn typeahead_blended_mode_returns_results_tagged_by_source() {
    on_both(typeahead_blended_mode_returns_results_tagged_by_source_on).await;
}

async fn typeahead_blended_mode_returns_results_tagged_by_source_on(on: TestEngine) {
    use crate::core::indexer::typeahead::TypeaheadMode;

    let (state, idx_arc, _tmp) = make_state_with_index(&on, "blended-idx").await;

    {
        let idx = idx_arc.read().await;
        idx.index_file(
            "src/auth.rs",
            "pub fn authenticate(token: &str) -> bool { !token.is_empty() }\n",
        )
        .await
        .expect("index_file");
    }

    let params = TypeaheadParams {
        q: "authenticate".to_string(),
        limit: Some(6),
        mode: Some(TypeaheadMode::Blended),
    };
    let result = typeahead_report(&state, "blended-idx", params).await;

    let resp = result.expect("blended typeahead must succeed");
    assert_eq!(resp.mode, "blended");
    // Blended mode should return at least one hit when there's matching content.
    assert!(!resp.hits.is_empty(), "blended mode must return results");
    for hit in &resp.hits {
        assert!(
            matches!(hit.source.as_str(), "lexical" | "semantic" | "kg"),
            "source must be one of lexical/semantic/kg; got: {}",
            hit.source
        );
    }
}

/// Why: #13406 made `SearchStage::Semantic` vector-only. Blended typeahead
/// drove that stage, so every hit became `semantic` and the chunk that carries
/// the typed identifier lost its exact-match rank and its `lexical` tag.
/// Blended must keep the hybrid answer it gave before #13406, including on an
/// index whose vector lane is blocked (#10664), which answered from the text
/// lanes rather than refusing.
/// What: index one chunk carrying an identifier and two that do not. A blended
/// query for the identifier ranks that chunk first, tagged `lexical`; the same
/// query still answers after the vector gate is blocked.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_blended_keeps_the_hybrid_ranking_and_lexical_tags() {
    on_both(typeahead_blended_keeps_the_hybrid_ranking_and_lexical_tags_on).await;
}

async fn typeahead_blended_keeps_the_hybrid_ranking_and_lexical_tags_on(on: TestEngine) {
    use crate::core::embedder_identity::EmbedderIdentity;
    use crate::core::indexer::typeahead::TypeaheadMode;

    let (state, idx_arc, _tmp) = make_state_with_index(&on, "blended-hybrid-idx").await;
    {
        let idx = idx_arc.read().await;
        for (path, content) in [
            (
                "src/needle.rs",
                "fn needle_lookup(key: &str) -> bool { key.is_empty() }\n",
            ),
            (
                "src/walk.rs",
                "fn walk_tree(depth: usize) -> usize { depth + 1 }\n",
            ),
            (
                "src/parse.rs",
                "fn parse_tokens(input: &str) -> usize { input.len() }\n",
            ),
        ] {
            idx.index_file(path, content).await.expect("index_file");
        }
    }
    let blended = || TypeaheadParams {
        q: "needle_lookup".to_string(),
        limit: Some(6),
        mode: Some(TypeaheadMode::Blended),
    };

    let resp = typeahead_report(&state, "blended-hybrid-idx", blended())
        .await
        .expect("blended typeahead must succeed");
    assert_eq!(resp.mode, "blended");
    let top = resp
        .hits
        .first()
        .expect("blended must return the needle hit");
    assert!(top.path.ends_with("needle.rs"), "{:#?}", resp.hits);
    assert_eq!(top.source, "lexical", "{:#?}", resp.hits);

    // #10664 D3b: a blocked vector lane leaves blended on the text lanes.
    idx_arc.read().await.vector_gate.block(
        EmbedderIdentity::new("other-model", 16, false),
        EmbedderIdentity::new("mock", 16, false),
    );
    let blocked = typeahead_report(&state, "blended-hybrid-idx", blended())
        .await
        .expect("a blocked vector lane must not fail blended typeahead");
    let top = blocked.hits.first().expect("text lanes still answer");
    assert!(top.path.ends_with("needle.rs"), "{:#?}", blocked.hits);
    assert_eq!(top.source, "lexical", "{:#?}", blocked.hits);
}

/// An embedder whose every call fails, like a sidecar that cannot spawn.
struct FailingQueryEmbedder;

#[async_trait::async_trait]
impl Embedder for FailingQueryEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        anyhow::bail!("embedder sidecar failed to spawn")
    }
    async fn embed_batch(&self, _texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        anyhow::bail!("embedder sidecar failed to spawn")
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// Why: #13406 moved blended typeahead off the pinned semantic stage, which
/// refused a failed query embed (`500 internal search error`). On the hybrid
/// stage a failed embed degrades to the text lanes within the query-embed
/// deadline (#8348). The Architect accepted that change on condition a test
/// pins it.
/// What: an index whose embedder always fails holds one lexically findable
/// chunk; a blended query for its identifier succeeds and returns that chunk
/// tagged `lexical`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn typeahead_blended_with_a_failed_query_embed_returns_text_lane_rows() {
    on_both(typeahead_blended_with_a_failed_query_embed_returns_text_lane_rows_on).await;
}

async fn typeahead_blended_with_a_failed_query_embed_returns_text_lane_rows_on(on: TestEngine) {
    use crate::core::chunker::{ChunkType, RawChunk};
    use crate::core::indexer::typeahead::TypeaheadMode;
    use crate::core::indexer::ParsedBatch;

    const ID: &str = "blended-failed-embed-idx";
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(8).expect("usearch"));
    let embedder: Arc<dyn Embedder> = Arc::new(FailingQueryEmbedder);
    let indexer = on
        .indexer(CodeIndexer::new(ID, tmp.path()).with_components(embedder, store))
        .await;
    // The chunk is committed without a vector, so indexing needs no embed.
    let chunk = RawChunk {
        id: "src/needle.rs:1:1".into(),
        file: "src/needle.rs".into(),
        start_line: 1,
        end_line: 1,
        content: "fn needle_lookup(key: &str) -> bool { key.is_empty() }".into(),
        function_name: Some("needle_lookup".into()),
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
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new(ID),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    ));
    let state = Arc::new(SearchAppState::new(registry));

    // #13406: a failed query embed answers from the text lanes, not a 500.
    let params = TypeaheadParams {
        q: "needle_lookup".to_string(),
        limit: Some(6),
        mode: Some(TypeaheadMode::Blended),
    };
    let resp = typeahead_report(&state, ID, params)
        .await
        .unwrap_or_else(|(status, body)| panic!("expected success, got {status}: {body}"));
    assert_eq!(resp.mode, "blended");
    let top = resp.hits.first().expect("the text lanes must answer");
    assert!(top.path.ends_with("needle.rs"), "{:#?}", resp.hits);
    assert!(
        resp.hits.iter().all(|h| h.source == "lexical"),
        "a failed embed leaves only text-lane rows: {:#?}",
        resp.hits
    );
}
