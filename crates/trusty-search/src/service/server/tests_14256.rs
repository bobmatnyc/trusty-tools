//! A cold load logs the time of each stage, and the first query on a parked
//! index logs its time to the first complete reply (#14256).
//!
//! Why: a cold-cache run could not say which load stage took the time, and the
//! wait across the `index_loading` replies had to be timed by the client.
//! What: a real colocated index on disk, reopened as after a restart.
//! A search refused while a parked index loads names the park reason, in the
//! daemon's body and in the text MCP shows.
//! Test: this file.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::state::SearchAppState;
use super::tests_10195::capture;
use super::tests_13387::{search_under_deadline, HoldGuard, QUERY_DEADLINE};
use super::tests_components::IsolatedDataDir;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::mcp::tools::test_daemon::{mock_daemon, refusal};
use crate::mcp::tools::Request;
use crate::service::lazy_loader::RestoreInFlight;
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

/// Parked indexes whose load never finishes, so every search on them is
/// refused with `index_loading`.
struct Loading {
    state: Arc<SearchAppState>,
    _data: IsolatedDataDir,
    _roots: Vec<tempfile::TempDir>,
    _restores: Vec<RestoreInFlight>,
}

/// Each parked index, with the setting its refusal must name.
const PARKED: [(&str, &str); 3] = [
    ("boot-stale-14256", "TRUSTY_WARMBOOT_MAX_AGE_HOURS"),
    ("boot-cap-14256", "TRUSTY_WARMBOOT_MAX_INDEXES"),
    ("cap-parked-14256", "TRUSTY_MAX_RESIDENT_INDEXES"),
];

impl Loading {
    /// Parks two indexes as boot does and one through a real sweep, then
    /// claims each restore, as a load that outlasts the request does.
    async fn new() -> Self {
        let data = IsolatedDataDir::new();
        let state = SearchAppState::new(IndexRegistry::new());
        state.install_embedder(embedder()).await;
        let state = Arc::new(state);
        let mut roots = Vec::new();
        let mut row = |id: &str| {
            let (dir, root) = super::test_support::allowlisted_index_root("ts-14256-parked-");
            roots.push(dir);
            let mut entry = PersistedIndex::new(id.to_string(), root);
            entry.colocated = true;
            entry
        };
        let now = crate::core::project_map::now_unix();

        let stale = row(PARKED[0].0);
        let mut recent = row(PARKED[1].0);
        recent.last_queried_unix = Some(now);
        let day = Some(Duration::from_secs(24 * 60 * 60));
        state
            .cold_store
            .register_boot_cold_entries(vec![stale, recent], day, now);

        let swept = row(PARKED[2].0);
        let id = IndexId::new(swept.id.clone());
        let indexer = CodeIndexer::new(swept.id.as_str(), &swept.root_path);
        state.registry.register(IndexHandle::bare(
            id,
            Arc::new(tokio::sync::RwLock::new(indexer)),
            swept.root_path.clone(),
        ));
        crate::service::persistence::save_index_registry(&[swept]).expect("seed indexes.toml");
        // SAFETY: every caller is `#[serial]` with the other env mutators.
        unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "0") };
        super::residency_sweep::run_residency_sweep_tick(&state).await;
        // SAFETY: as above.
        unsafe { std::env::remove_var("TRUSTY_MAX_RESIDENT_INDEXES") };

        let restores = PARKED
            .iter()
            .map(|(id, _)| {
                let id = IndexId::new(id.to_string());
                assert!(state.cold_store.contains(&id), "fixture: '{id}' is parked");
                state.cold_store.begin_restore(&id).expect("claim")
            })
            .collect();
        Self {
            state,
            _data: data,
            _roots: roots,
            _restores: restores,
        }
    }

    /// The `503 index_loading` body of one refused search.
    async fn refused_search(&self, id: &str) -> serde_json::Value {
        let cfg = QueryTimeoutConfig::from_duration(Duration::from_secs(20));
        let (status, body) = search_under_deadline(&self.state, id, &cfg).await;
        assert_eq!(status.as_u16(), 503, "{body}");
        assert_eq!(body["error"], "index_loading", "{body}");
        assert_eq!(body["index_id"], id, "{body}");
        assert_eq!(body["retryable"], true, "{body}");
        body
    }
}

/// `text` names `rule` and the body's own retry time.
fn assert_names_reason_and_retry(text: &str, rule: &str, body: &serde_json::Value) {
    assert!(text.contains(rule), "must name {rule}: {text}");
    let secs = body["retry_after_secs"].as_u64().expect("a retry time");
    let retry = format!("Retry after {secs} s");
    assert!(text.contains(&retry), "must say `{retry}`: {text}");
}

/// Pre-fix the `index_loading` body had no `message` at all.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_refused_search_names_the_park_reason_and_the_retry_time() {
    let loading = Loading::new().await;
    for (id, rule) in PARKED {
        let body = loading.refused_search(id).await;
        let message = body["message"].as_str().unwrap_or_default();
        assert_names_reason_and_retry(message, rule, &body);
    }
}

/// Pre-fix the MCP text was the generic "cannot serve this request".
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_mcp_text_of_a_refused_search_names_the_park_reason_and_the_retry_time() {
    let loading = Loading::new().await;
    for (id, rule) in PARKED {
        let body = loading.refused_search(id).await;
        let sent = body.clone();
        let daemon = mock_daemon(move |_, _| Err(refusal(503, &sent))).await;
        let response = daemon
            .server()
            .dispatch(Request {
                jsonrpc: Some("2.0".into()),
                id: Some(serde_json::Value::from(1u64)),
                method: "tools/call".into(),
                params: Some(serde_json::json!({
                    "name": "search",
                    "arguments": { "index_id": id, "query": "held restore" },
                })),
            })
            .await;
        let result = response.result.expect("tools/call returns a result");
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert_names_reason_and_retry(text, rule, &body);
    }
}

/// Why (#14411): a reply that can miss a file being replaced is not the first
/// complete one.
/// Test: this test.
#[test]
#[serial_test::parallel]
fn a_reply_marked_index_changing_is_not_complete() {
    let mut meta = super::search_meta::SearchMeta {
        last_indexed: None,
        results_may_be_stale: false,
        caps: Vec::new(),
        stale_index_root: false,
        dropped: Default::default(),
        bm25_lane_degraded: false,
        bm25: None,
        vector_unavailable: false,
        embedder_error: None,
        vector_disabled_by_config: false,
        exact_match: Default::default(),
    };
    assert!(meta.is_complete());
    meta.dropped.index_changing = true;
    assert!(!meta.is_complete());
}
