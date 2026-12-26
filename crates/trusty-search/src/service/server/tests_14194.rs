//! #14194: the Tantivy word index through the daemon's own paths: a staged
//! reindex, a residency park and reload, status and health, delete, shutdown.
//!
//! Why: each of these swaps, closes or removes the corpus the word index
//! follows. A path that forgets it leaves stale files or a thread behind.
//! What: the real reindex, park, delete and shutdown on an isolated data dir.
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use super::search::DeleteIndexParams;
use super::state::SearchAppState;
use super::test_support::delete_answer;
use super::tests_13216::{hits, mock_state, park, staged_swap_index};
use super::tests_components::IsolatedDataDir;
use crate::core::lexical::TANTIVY_IDS;
use crate::core::registry::IndexId;

/// Wait until the word index of `name` is ready; return its status fields.
async fn ready(state: &Arc<SearchAppState>, name: &str) -> serde_json::Value {
    let mut body = serde_json::Value::Null;
    for _ in 0..2_000 {
        let status = super::status::index_status_report(state, name).await;
        body = status.unwrap_or_else(|(s, b)| panic!("status refused with {s}: {b}"));
        if body["lexical_state"] == "ready" {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the word index never became ready: {body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_word_index_follows_reindex_park_reload_and_delete() {
    let data = IsolatedDataDir::new();
    let name = "word-index-14194";
    TANTIVY_IDS.lock().unwrap().push(name.to_string());
    let state = mock_state().await;
    let (_root, entry, handle) = staged_swap_index(&state, name).await;
    let files = data.path().join("indexes").join(name).join("lexical");

    let status = ready(&state, name).await;
    assert_eq!(status["lexical_engine"], "tantivy");
    assert_eq!(status["lexical_chunks"], status["chunk_count"], "{status}");
    assert!(hits(&state, name).await > 0, "the reindexed index serves");
    assert!(files.join("meta.json").exists(), "{}", files.display());
    let health = serde_json::to_value(super::health::health_report(Arc::clone(&state)).await);
    assert_eq!(health.unwrap()["lexical_state"], "ready");

    // The park writes the changes out, so the reload opens and does not rebuild.
    let lane = handle.indexer.read().await.lexical_lane().cloned().unwrap();
    drop(handle);
    assert!(park(&state, entry).await, "the park must succeed");
    assert!(!lane.has_writer(), "a parked index holds no writer");
    drop(lane);
    assert!(hits(&state, name).await > 0, "the reload serves");
    let status = ready(&state, name).await;
    assert_eq!(status["lexical_rebuild_reason"], serde_json::Value::Null);

    let params = DeleteIndexParams {
        delete_data: true,
        ..Default::default()
    };
    let (code, body) = delete_answer(&state, name, params).await;
    assert!(code.is_success(), "{code}: {body}");
    assert!(!files.exists(), "a removed index loses its word files");
}

/// A clean stop writes the changes; the next start opens the files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_shutdown_leaves_files_that_open() {
    let data = IsolatedDataDir::new();
    let name = "word-index-stop-14194";
    TANTIVY_IDS.lock().unwrap().push(name.to_string());
    let state = mock_state().await;
    let (_root, entry, handle) = staged_swap_index(&state, name).await;
    ready(&state, name).await;
    drop(handle);
    let budget = Duration::from_secs(60);
    let report = crate::service::shutdown_close::close_corpora_on_shutdown(&state, budget).await;
    drop(report);
    drop(state.registry.get(&IndexId::new(name)));
    let old = state;

    let state = mock_state().await;
    state.cold_store.register_cold_entries(vec![entry]);
    assert!(hits(&state, name).await > 0, "the next start serves");
    let status = ready(&state, name).await;
    assert_eq!(status["lexical_rebuild_reason"], serde_json::Value::Null);
    drop((old, data));
}

/// With `memory` status says so and no word file exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn memory_mode_reports_itself_and_makes_no_files() {
    let data = IsolatedDataDir::new();
    let name = "word-index-memory-14194";
    let state = mock_state().await;
    let (_root, _entry, _handle) = staged_swap_index(&state, name).await;
    assert!(hits(&state, name).await > 0);
    let status = super::status::index_status_report(&state, name).await;
    let status = status.unwrap_or_else(|(s, b)| panic!("status refused with {s}: {b}"));
    assert_eq!(status["lexical_engine"], "memory");
    assert!(status.get("lexical_state").is_none());
    assert!(!data
        .path()
        .join("indexes")
        .join(name)
        .join("lexical")
        .exists());
}
