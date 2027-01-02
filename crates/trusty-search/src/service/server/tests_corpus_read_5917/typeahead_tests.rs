//! #5917: typeahead over an index whose corpus failed to open.

use super::*;

/// Register an index with no rows and no watcher, its corpus marked failed to
/// open when `open_failed`.
fn register_empty_index(state: &SearchAppState, id: &str, open_failed: bool) {
    use crate::core::registry::{IndexHandle, IndexId};

    let mut indexer = crate::core::indexer::CodeIndexer::new(id, "/nowhere");
    indexer.corpus_open_failed = open_failed;
    let mut handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        "/nowhere".into(),
    );
    handle.serve_only = true;
    state.registry.register(handle);
}

/// #5917: typeahead over an index whose corpus failed to open gives the same
/// `503` as search, not an empty success.
///
/// Why: such an index holds no rows, so typeahead answered `hits: []` with
/// `bm25_lane_degraded: false`.
/// What: asks both modes and compares status and body with search's refusal.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn typeahead_over_an_index_whose_corpus_failed_to_open_returns_503() {
    let state = Arc::new(SearchAppState::new(
        crate::core::registry::IndexRegistry::new(),
    ));
    register_empty_index(&state, "typeahead-unopened-5917", true);
    let search = search_report(&state, "typeahead-unopened-5917", search_query("auth"))
        .await
        .expect_err("search refuses the index");
    assert_eq!(search.0, StatusCode::SERVICE_UNAVAILABLE, "{}", search.1);
    assert_eq!(search.1["error"], "index_corpus_unavailable");

    for mode in ["lexical", "blended"] {
        let params = serde_json::from_value(serde_json::json!({ "q": "auth", "mode": mode }))
            .expect("params");
        let refused =
            crate::service::server::typeahead_report(&state, "typeahead-unopened-5917", params)
                .await
                .expect_err("typeahead must refuse an index whose corpus failed to open");
        assert_eq!(refused, search, "{mode}");
    }
}

/// #5917 guard: an empty index whose corpus is fine still answers empty with
/// success.
#[tokio::test]
#[serial_test::serial]
async fn typeahead_over_a_healthy_empty_index_answers_empty() {
    let state = Arc::new(SearchAppState::new(
        crate::core::registry::IndexRegistry::new(),
    ));
    register_empty_index(&state, "typeahead-empty-5917", false);
    let params = serde_json::from_value(serde_json::json!({ "q": "auth" })).expect("params");
    let reply = crate::service::server::typeahead_report(&state, "typeahead-empty-5917", params)
        .await
        .expect("a healthy empty index answers");
    assert!(reply.hits.is_empty());
    assert!(!reply.bm25_lane_degraded);
}
