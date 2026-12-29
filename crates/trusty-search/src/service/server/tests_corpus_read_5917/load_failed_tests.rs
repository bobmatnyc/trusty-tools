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
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::server::tests_components::IsolatedDataDir;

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
    seed.index_files_batch(&[("src/a.rs".into(), "fn authenticate_user() {}\n".into())])
        .await
        .expect("index batch");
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
    // SAFETY: serialized by `#[serial_test::serial]`.
    unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "10000") };
    let answer = search_report(&state, id, word_query()).await;
    // SAFETY: as above.
    unsafe { std::env::remove_var("TRUSTY_REHYDRATE_WAIT_MS") };
    let body = answer.expect("a readable corpus is not refused");
    assert!(
        body["results"].as_array().is_some_and(|r| !r.is_empty()),
        "{body}"
    );
}
