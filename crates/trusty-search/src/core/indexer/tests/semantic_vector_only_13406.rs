//! The semantic stage ranks on vector similarity alone (#13406).
//!
//! Why: `SearchStage::Semantic` only skipped KG expansion; BM25, the grep lane,
//! RRF fusion, entity injection and the #7675 exact-literal floor still ran,
//! so `search_semantic` returned the same page as hybrid `search`.
//! What: a fixture whose lexical and vector rankings disagree. The query is an
//! identifier, so hybrid floors the one chunk that carries it; that chunk's
//! vector is orthogonal to the query vector, so the semantic stage must rank
//! it last, label every row `vector` and score it with the raw similarity.
//! Test: this module.

use super::*;
use async_trait::async_trait;

const DIM: usize = 4;
/// Identifier-shaped, so hybrid search earns the #7675 exact-literal floor.
const QUERY: &str = "needle_fn";

/// Maps each fixture text to a fixed unit vector, so the vector ranking is
/// known in advance and differs from the lexical one.
struct AxisEmbedder;

impl AxisEmbedder {
    fn vector_for(text: &str) -> Vec<f32> {
        if text == QUERY {
            vec![1.0, 0.0, 0.0, 0.0]
        } else if text.contains("close_marker") {
            vec![0.96, 0.28, 0.0, 0.0]
        } else if text.contains("near_marker") {
            vec![0.6, 0.8, 0.0, 0.0]
        } else {
            // The chunk carrying the literal: orthogonal to the query.
            vec![0.0, 0.0, 1.0, 0.0]
        }
    }
}

#[async_trait]
impl crate::core::embed::Embedder for AxisEmbedder {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(Self::vector_for(text))
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::vector_for(t)).collect())
    }
    fn dimension(&self) -> usize {
        DIM
    }
}

/// Three chunks: two the vector lane prefers, one only the lexical lanes find.
async fn fixture(on: &TestEngine) -> CodeIndexer {
    let embedder: Arc<dyn Embedder> = Arc::new(AxisEmbedder);
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch new"));
    let idx = on
        .indexer(CodeIndexer::new("semantic-13406", TEST_ROOT).with_components(embedder, store))
        .await;
    for (id, file, content) in [
        (
            "close:1",
            "src/close.rs",
            "fn close_marker() { parse_tokens(); }",
        ),
        ("near:1", "src/near.rs", "fn near_marker() { walk_tree(); }"),
        (
            "lexical:1",
            "src/lexical.rs",
            "fn needle_fn() { needle_fn(); }",
        ),
    ] {
        on.add(&idx, raw(id, file, content))
            .await
            .expect("add chunk");
    }
    idx
}

fn query(stage: Option<SearchStage>) -> SearchQuery {
    SearchQuery {
        text: QUERY.to_string(),
        top_k: 10,
        compact: false,
        stage,
        ..Default::default()
    }
}

/// #13406: the semantic stage returns the vector ranking, labelled `vector`,
/// scored with the vector similarity, and no exact-literal floor applies.
#[tokio::test]
#[serial_test::parallel]
async fn semantic_stage_ranks_by_vector_similarity_only() {
    on_both(semantic_stage_ranks_by_vector_similarity_only_on).await;
}

async fn semantic_stage_ranks_by_vector_similarity_only_on(on: TestEngine) {
    let idx = fixture(&on).await;
    let q = query(Some(SearchStage::Semantic));
    let outcome = idx.search_with_outcome(&q).await.expect("semantic search");
    let ids: Vec<&str> = outcome.results.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        ["close:1", "near:1", "lexical:1"],
        "semantic must rank on vector similarity alone, got {:#?}",
        outcome.results
    );
    for chunk in &outcome.results {
        assert_eq!(chunk.match_reason, "vector", "row {}", chunk.id);
    }
    assert!(
        !outcome.exact_match.applied,
        "the exact-literal floor must not apply to the semantic stage"
    );
    // Each score is the vector lane's own similarity for that chunk.
    let hits = idx
        .vector_search_scoped(&AxisEmbedder::vector_for(QUERY), 10, &q)
        .await
        .expect("vector lane");
    for chunk in &outcome.results {
        let similarity = hits
            .iter()
            .find(|(id, _)| id == &chunk.id)
            .map(|(_, s)| *s)
            .expect("every row comes from the vector lane");
        assert_eq!(chunk.score, similarity, "row {} score", chunk.id);
    }
}

/// #13406: hybrid `search` on the same fixture is unchanged — the floor still
/// puts the literal-carrying chunk first, so the two stages now differ.
#[tokio::test]
#[serial_test::parallel]
async fn semantic_stage_differs_from_hybrid_search() {
    on_both(semantic_stage_differs_from_hybrid_search_on).await;
}

async fn semantic_stage_differs_from_hybrid_search_on(on: TestEngine) {
    let idx = fixture(&on).await;
    let hybrid = idx.search_with_outcome(&query(None)).await.expect("hybrid");
    let semantic = idx
        .search_with_outcome(&query(Some(SearchStage::Semantic)))
        .await
        .expect("semantic");
    assert!(hybrid.exact_match.applied, "hybrid keeps the #7675 floor");
    assert_eq!(
        hybrid.results.first().map(|c| c.id.as_str()),
        Some("lexical:1")
    );
    assert_eq!(
        semantic.results.first().map(|c| c.id.as_str()),
        Some("close:1")
    );
    assert!(
        hybrid.results.iter().any(|c| c.match_reason != "vector"),
        "hybrid rows carry lexical lanes, got {:#?}",
        hybrid.results
    );
}
