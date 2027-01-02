//! #5917: a corpus that opens and then fails its load, after a park or a
//! restart.
//!
//! Why: the load left the in-memory maps empty and recorded nothing, so a
//! word-only search answered `200` with an empty page.
//! What: a real colocated index on disk, loaded with
//! `TEST_FAIL_NEXT_LOAD` armed, on the lazy reload and on the start-up build.
//! Test: this module.

use super::chat_tests::{assert_chat_reports_the_fault, PromptKeeper};
use super::*;
use crate::core::chunker::RawChunk;
use crate::core::embed::MockEmbedder;
use crate::core::indexer::corpus_fault::TEST_FAIL_NEXT_LOAD;
use crate::core::indexer::{SearchQuery, SearchStage};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
use crate::core::symbol_graph::SymbolGraph;
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::server::graph_refresh_ticker::run_graph_refresh_tick;
use crate::service::server::tests_components::IsolatedDataDir;
use crate::service::server::{call_chain_report, CallChainParams};
use std::time::Duration;

const WORD: &str = "authenticate_user";

fn embedder() -> Arc<dyn Embedder> {
    Arc::new(MockEmbedder::new(8))
}

/// Write one file into `id`'s corpus on disk, then close the index.
async fn seed_on_disk(id: &str) -> (tempfile::TempDir, PersistedIndex) {
    let (dir, root) = crate::service::server::test_support::allowlisted_index_root("ts-5917-");
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    entry.serve_only = true;
    let seed = build_indexer_from_entry(&entry, &embedder())
        .await
        .expect("seed build");
    seed.index_files_batch(&[
        ("src/a.rs".into(), "fn authenticate_user() {}\n".into()),
        (
            "src/b.rs".into(),
            "fn login() { authenticate_user(); }\n".into(),
        ),
    ])
    .await
    .expect("index batch");
    // Persists the symbol graph, as a reindex does.
    seed.rebuild_symbol_graph_now().await;
    (dir, entry)
}

fn fail_next_load(id: &str) {
    TEST_FAIL_NEXT_LOAD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(id.to_string());
}

async fn empty_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    state.install_embedder(embedder()).await;
    Arc::new(state)
}

/// The lazy reload of a parked index, with its corpus load failing.
async fn reload_after_park(entry: PersistedIndex) -> Arc<SearchAppState> {
    let state = empty_state().await;
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    fail_next_load(&entry.id);
    crate::service::lazy_restore::restore_index_on_demand(&state, &embedder(), entry).await;
    state
}

/// The start-up build and registration, with the corpus load failing.
async fn load_at_start(entry: PersistedIndex) -> Arc<SearchAppState> {
    let state = empty_state().await;
    fail_next_load(&entry.id);
    let indexer = build_indexer_from_entry(&entry, &embedder())
        .await
        .expect("a failed load still builds the indexer");
    let mut handle = IndexHandle::bare(
        IndexId::new(entry.id.clone()),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        entry.root_path.clone(),
    );
    handle.serve_only = true;
    let stages = Arc::clone(&handle.stages);
    state.registry.register(handle);
    stages.write().await.lexical.status = StageStatus::Ready;
    state
}

/// Drop the chunks table, so every later read fails; returns the corpus and
/// the rows it held.
async fn break_reads(
    state: &SearchAppState,
    id: &str,
) -> (Arc<crate::core::corpus::CorpusStore>, Vec<RawChunk>) {
    let handle = state
        .registry
        .get(&IndexId::new(id))
        .expect("the index is registered");
    let corpus = handle
        .indexer
        .read()
        .await
        .corpus_store()
        .expect("the corpus opened");
    let rows = corpus.load_all_chunks().expect("rows");
    let txn = corpus.db().begin_write().expect("begin write txn");
    assert!(txn.delete_table(CHUNKS_TABLE).expect("delete chunks table"));
    txn.commit().expect("commit table drop");
    (corpus, rows)
}

fn word_query() -> SearchQuery {
    SearchQuery {
        stage: Some(SearchStage::Lexical),
        ..search_query(WORD)
    }
}

async fn assert_every_surface_reports_the_fault(state: &Arc<SearchAppState>, id: &str) {
    let (status, body) = search_report(state, id, word_query())
        .await
        .expect_err("a word search over an unloaded corpus must be refused");
    assert_corpus_unavailable(status, &body, id, "search");

    let request = serde_json::from_value(serde_json::json!({ "query": WORD })).expect("request");
    let all = crate::service::server::global_search_report(state, request)
        .await
        .expect("the fan-out answers");
    assert_eq!(all["corpus_read_failed_indexes_skipped"], 1, "{all}");

    let model = PromptKeeper::install(state);
    let (chat, prompt) = model.ask(state, id, WORD).await;
    assert_chat_reports_the_fault(&chat, &prompt);

    let params = serde_json::from_value(serde_json::json!({ "q": WORD })).expect("params");
    let (_, body) = crate::service::server::typeahead_report(state, id, params)
        .await
        .expect_err("typeahead must not answer an empty list");
    assert!(
        body["message"].as_str().is_some_and(|m| m.contains(id)),
        "typeahead names the index: {body}"
    );
}

/// #5917: the lazy reload after a park.
#[tokio::test]
#[serial_test::serial]
async fn a_failed_load_after_a_park_is_never_an_empty_page() {
    let _data = IsolatedDataDir::new();
    let id = "load-failed-park-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = reload_after_park(entry).await;
    break_reads(&state, id).await;

    assert_every_surface_reports_the_fault(&state, id).await;
}

/// #5917: the load at daemon start.
#[tokio::test]
#[serial_test::serial]
async fn a_failed_load_at_start_is_never_an_empty_page() {
    let _data = IsolatedDataDir::new();
    let id = "load-failed-start-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = load_at_start(entry).await;
    break_reads(&state, id).await;

    assert_every_surface_reports_the_fault(&state, id).await;
}

/// #5917: the refusal ends once the corpus reads again; the next search
/// reloads it, with no restart and no reindex.
#[tokio::test]
#[serial_test::serial]
async fn a_failed_load_ends_when_the_corpus_reads_again() {
    let _data = IsolatedDataDir::new();
    let id = "load-failed-recovery-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = load_at_start(entry).await;
    let (corpus, rows) = break_reads(&state, id).await;
    let refused = search_report(&state, id, word_query())
        .await
        .expect_err("refused while the corpus does not read");
    assert_corpus_unavailable(refused.0, &refused.1, id, "search");

    corpus.upsert_chunks(&rows).expect("repair the corpus");
    let body = search_until_answered(&state, id, word_query()).await;
    assert!(
        body["results"].as_array().is_some_and(|r| !r.is_empty()),
        "{body}"
    );
}

/// Search again until the reload a refused search started has ended.
async fn search_until_answered(
    state: &Arc<SearchAppState>,
    id: &str,
    query: SearchQuery,
) -> serde_json::Value {
    for _ in 0..500 {
        if let Ok(body) = search_report(state, id, query.clone()).await {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the search stayed refused");
}

/// The callers of `authenticate_user`, asked until the report is not refused.
async fn call_chain_until_answered(state: &Arc<SearchAppState>, id: &str) -> String {
    for _ in 0..500 {
        let params = CallChainParams {
            entry_point: WORD.to_string(),
            direction: Some("callers".to_string()),
            max_depth: None,
            include_source: None,
        };
        if let Ok(report) = call_chain_report(state, id, params).await {
            return report;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the call chain stayed refused");
}

async fn graph_of(state: &SearchAppState, id: &str) -> Arc<SymbolGraph> {
    let handle = state.registry.get(&IndexId::new(id)).expect("registered");
    let indexer = handle.indexer.read().await;
    indexer.snapshot_symbol_graph().await
}

/// #5917: the graph the failed load never reached is loaded on recovery.
#[tokio::test]
#[serial_test::serial]
async fn call_chain_shows_callers_after_a_failed_load_and_recovery() {
    let _data = IsolatedDataDir::new();
    let id = "load-failed-chain-park-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = reload_after_park(entry).await;
    let report = call_chain_until_answered(&state, id).await;
    assert!(report.contains("login"), "{report}");

    let id = "load-failed-chain-start-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = load_at_start(entry).await;
    let report = call_chain_until_answered(&state, id).await;
    assert!(report.contains("login"), "{report}");
}

/// #5917: `search_kg` is refused while the graph is not loaded; the ticker
/// loads it and marks the graph stage ready.
#[tokio::test]
#[serial_test::serial]
async fn a_graph_search_is_refused_until_the_lost_graph_is_loaded() {
    let _data = IsolatedDataDir::new();
    let id = "load-failed-kg-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = load_at_start(entry).await;
    let graph_query = SearchQuery {
        stage: Some(SearchStage::Graph),
        ..search_query(WORD)
    };
    let refused = search_report(&state, id, graph_query.clone())
        .await
        .expect_err("an unloaded graph is not an answer");
    assert_corpus_unavailable(refused.0, &refused.1, id, "search_kg");

    // The refused search started the reload; a word search waits it out.
    search_until_answered(&state, id, word_query()).await;
    run_graph_refresh_tick(&state, Duration::ZERO, Duration::ZERO).await;

    assert!(graph_of(&state, id).await.node_count() >= 2);
    let handle = state.registry.get(&IndexId::new(id)).expect("registered");
    assert_eq!(handle.stages.read().await.graph.status, StageStatus::Ready);
    search_report(&state, id, graph_query)
        .await
        .expect("a loaded graph answers");
}

/// #5917: a park that never lost the graph does not load it again.
#[tokio::test]
#[serial_test::serial]
async fn a_normal_park_and_reload_keeps_the_loaded_graph() {
    let _data = IsolatedDataDir::new();
    let id = "load-kept-graph-5917";
    let (_dir, entry) = seed_on_disk(id).await;
    let state = empty_state().await;
    let indexer = build_indexer_from_entry(&entry, &embedder())
        .await
        .expect("a normal load");
    state.registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        entry.root_path.clone(),
    ));
    let before = graph_of(&state, id).await;
    assert!(before.node_count() >= 2, "the normal load has the graph");

    {
        let handle = state.registry.get(&IndexId::new(id)).expect("registered");
        let indexer = handle.indexer.read().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let idle = Duration::from_nanos(1);
        assert!(indexer.evict_chunks_if_idle(idle).await > 0, "parked");
        indexer.evict_bm25_entities_if_idle(idle).await;
    }
    let report = call_chain_until_answered(&state, id).await;
    run_graph_refresh_tick(&state, Duration::ZERO, Duration::ZERO).await;

    assert!(report.contains("login"), "{report}");
    assert!(Arc::ptr_eq(&before, &graph_of(&state, id).await));
}
