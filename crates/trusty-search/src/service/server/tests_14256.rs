//! A cold load logs the time of each stage, and the first query on a parked
//! index logs its time to the first complete reply (#14256).
//!
//! Why: a cold-cache run could not say which load stage took the time, and the
//! wait across the `index_loading` replies had to be timed by the client.
//! What: a real colocated index on disk, reopened as after a restart.
//! Test: this file.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::state::SearchAppState;
use super::tests_10195::capture;
use super::tests_13387::{search_under_deadline, HoldGuard, QUERY_DEADLINE};
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::{hnsw_path_for_entry, PersistedIndex};
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::query_timeout::QueryTimeoutConfig;

fn embedder() -> Arc<dyn Embedder> {
    Arc::new(crate::core::embed::MockEmbedder::new(8))
}

/// Write `id`'s corpus and HNSW snapshot to disk, then close the index.
async fn seed_on_disk(id: &str) -> (tempfile::TempDir, PersistedIndex) {
    let (dir, root) = super::test_support::allowlisted_index_root("ts-14256-");
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    let seed = build_indexer_from_entry(&entry, &embedder())
        .await
        .expect("seed build");
    seed.index_files_batch(&[("src/a.rs".into(), "fn held_restore() {}\n".into())])
        .await
        .expect("index batch");
    let snapshot = hnsw_path_for_entry(&entry).expect("hnsw path");
    assert!(seed.save_vector_store(&snapshot).await.expect("save"));
    (dir, entry)
}

/// The value of ` key=<n>` in a log line.
fn field(line: &str, key: &str) -> u64 {
    let (_, rest) = line
        .split_once(&format!(" {key}="))
        .unwrap_or_else(|| panic!("missing `{key}` in: {line}"));
    rest.split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("`{key}` is not a number in: {line}"))
}

/// Pre-fix a cold load logged only the redb open time.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_cold_load_logs_the_time_of_each_stage() {
    let (_dir, entry) = seed_on_disk("stages-14256").await;

    let (cap, _guard) = capture(tracing::Level::INFO);
    build_indexer_from_entry(&entry, &embedder())
        .await
        .expect("cold load");

    let corpus = cap.line("corpus load stages");
    assert!(corpus.contains("index_id=stages-14256"), "{corpus}");
    let stages: u64 = [
        "scan_ms",
        "sort_ms",
        "entities_ms",
        "bm25_build_ms",
        "publish_ms",
        "graph_ms",
    ]
    .iter()
    .map(|k| field(&corpus, k))
    .sum();
    assert_eq!(field(&corpus, "chunks"), 1, "{corpus}");

    let load = cap.line("index load stages");
    assert!(load.contains("index_id=stages-14256"), "{load}");
    field(&load, "hnsw_open_ms");
    field(&load, "corpus_open_ms");
    assert!(field(&load, "corpus_load_ms") >= stages, "{load}\n{corpus}");
}

/// Why (#14256): the first query answers `index_loading`, so no single search
/// line holds the wait the caller saw.
/// What: holds the restore past a query deadline, releases it, queries again;
/// the logged time spans both queries, and a warm query logs no second line.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_first_complete_reply_logs_its_time_from_the_first_query() {
    let name = "first-complete-14256";
    let (_dir, entry) = seed_on_disk(name).await;
    let state = SearchAppState::new(IndexRegistry::new());
    state.install_embedder(embedder()).await;
    let state = Arc::new(state);
    state.cold_store.register_cold_entries(vec![entry]);
    let id = IndexId::new(name.to_string());
    let cfg = QueryTimeoutConfig::from_duration(QUERY_DEADLINE);
    const LINE: &str = "first complete reply";

    let (cap, _guard) = capture(tracing::Level::INFO);
    let mut hold = HoldGuard::arm(name);
    let started = Instant::now();
    let (_, body) = search_under_deadline(&state, name, &cfg).await;
    assert_eq!(body["error"], "index_loading", "{body}");
    let refused_after = started.elapsed().as_millis() as u64;
    assert!(!cap.text().contains(LINE), "a refusal is not complete");

    hold.release();
    while state.registry.get(&id).is_none() {
        assert!(started.elapsed() < Duration::from_secs(30), "never loaded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(hold);

    let (_, body) = search_under_deadline(&state, name, &cfg).await;
    assert!(body["results"].is_array(), "{body}");
    let line = cap.line(LINE);
    assert!(line.contains(&format!("index_id={name}")), "{line}");
    let logged = field(&line, "first_query_to_complete_ms");
    let upper = started.elapsed().as_millis() as u64;
    assert!(
        (refused_after..=upper).contains(&logged),
        "{logged} ms must span the refused query ({refused_after} ms): {line}"
    );

    search_under_deadline(&state, name, &cfg).await;
    assert_eq!(cap.text().matches(LINE).count(), 1, "logged once per park");
}
