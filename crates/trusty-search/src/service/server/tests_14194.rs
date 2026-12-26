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
use crate::core::lexical::{hold_rebuilds, LexicalLane, TANTIVY_IDS};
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
    assert!(files.exists(), "{}", files.display());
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

async fn lane_of(state: &SearchAppState, name: &str) -> Arc<LexicalLane> {
    let handle = state.registry.get(&IndexId::new(name)).expect("loaded");
    let lane = handle.indexer.read().await.lexical_lane().cloned();
    lane.expect("a word index")
}

/// Every file below `dir` with its bytes.
fn contents(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(contents(&path));
        } else {
            out.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    out
}

/// H1: the daemon's own stop order. With no edit it writes no word file, and
/// the next start opens the files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_stop_without_edits_writes_nothing_and_the_files_open() {
    let data = IsolatedDataDir::new();
    let name = "word-index-stop-14194";
    TANTIVY_IDS.lock().unwrap().push(name.to_string());
    let state = mock_state().await;
    let (_root, entry, handle) = staged_swap_index(&state, name).await;
    ready(&state, name).await;
    drop(handle);
    let lane = lane_of(&state, name).await;
    tokio::task::spawn_blocking(move || lane.flush_blocking())
        .await
        .unwrap();
    let files = data.path().join("indexes").join(name).join("lexical");
    let before = contents(&files);

    let window = crate::service::shutdown_budget::ShutdownBudget::from_window(BUDGET);
    crate::service::shutdown_flush::flush_all_indexes_on_shutdown(&state, window).await;
    let report = crate::service::shutdown_close::close_corpora_on_shutdown(&state, BUDGET).await;
    drop(report);
    assert!(contents(&files) == before, "the stop wrote word files");

    let old = state;
    let state = mock_state().await;
    state.cold_store.register_cold_entries(vec![entry]);
    assert!(hits(&state, name).await > 0, "the next start serves");
    let status = ready(&state, name).await;
    assert_eq!(status["lexical_rebuild_reason"], serde_json::Value::Null);
    drop(old);
}

const BUDGET: Duration = Duration::from_secs(60);

/// H2: a reindex that ends while a word-index rebuild has a corpus open, the
/// old one or the staged one, still installs its corpus.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_reindex_installs_its_corpus_during_a_rebuild() {
    use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};
    let _data = IsolatedDataDir::new();
    let name = "word-index-swap-14194";
    TANTIVY_IDS.lock().unwrap().push(name.to_string());
    let state = mock_state().await;
    let (root, _entry, handle) = staged_swap_index(&state, name).await;
    ready(&state, name).await;
    let lane = lane_of(&state, name).await;
    lane.on_page_read(|| std::thread::sleep(Duration::from_millis(1_500)));
    for (round, force) in [true, false, true].into_iter().enumerate() {
        std::fs::write(
            root.path().join(format!("extra{round}.rs")),
            format!("pub fn extra{round}() {{}}\n"),
        )
        .unwrap();
        lane.rebuild_now();
        let progress = Arc::new(ReindexProgress::new());
        spawn_reindex_awaitable(Arc::clone(&handle), Arc::clone(&progress), force)
            .await
            .expect("reindex task");
        assert_eq!(progress.status.load(), ReindexStatus::Complete, "{round}");
        let store = handle.indexer.read().await.corpus_store();
        let store = store.unwrap_or_else(|| panic!("round {round}: no corpus installed"));
        assert!(
            store.path().ends_with("index.redb"),
            "{}",
            store.path().display()
        );
        assert!(handle.indexer.read().await.promotion_deferred().is_none());
    }
}

/// M2: the reply itself. M6: a park during a queued rebuild ends soon and
/// leaves redb closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_queued_rebuild_marks_replies_and_does_not_hold_up_a_park() {
    let _data = IsolatedDataDir::new();
    let name = "word-index-queue-14194";
    TANTIVY_IDS.lock().unwrap().push(name.to_string());
    let state = mock_state().await;
    let (_root, entry, handle) = staged_swap_index(&state, name).await;
    ready(&state, name).await;
    drop(handle);
    assert!(!degraded(&state, name).await);
    let queue = tokio::task::spawn_blocking(|| {
        let (free, wait) = std::sync::mpsc::channel::<()>();
        let (held, is_held) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _queue = hold_rebuilds();
            held.send(()).unwrap();
            drop(wait.recv());
        });
        is_held.recv().unwrap();
        free
    })
    .await
    .unwrap();
    lane_of(&state, name).await.rebuild_now();
    assert!(degraded(&state, name).await, "no word hits in this reply");
    let parked = tokio::time::timeout(Duration::from_secs(20), park(&state, entry)).await;
    assert!(parked.expect("the park must not wait for the queue"));
    drop(queue);
    assert!(hits(&state, name).await > 0, "the reload serves");
    ready(&state, name).await;
    assert!(!degraded(&state, name).await);
}

async fn degraded(state: &Arc<SearchAppState>, name: &str) -> bool {
    let query = serde_json::from_value(serde_json::json!({ "text": "park_probe_13216" }));
    let reply = super::search::search_report(state, name, query.unwrap()).await;
    let reply = reply.unwrap_or_else(|(s, b)| panic!("search refused with {s}: {b}"));
    let flag = reply["meta"]["bm25_lane_degraded"].as_bool();
    flag.unwrap_or_else(|| panic!("no flag in {reply}"))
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
