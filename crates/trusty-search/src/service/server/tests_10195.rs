//! #10195: per-stage search timings, the logged deadline cancellation, the
//! `search_all` info line, and a `latency_ms` that spans the cold load.
//!
//! Why: search latency could not be attributed from the daemon log. A search
//! cancelled at the deadline logged no index id, `search_all` logged below
//! the daemon's `info` filter, and `latency_ms` started after a cold load.
//! What: drives `search_report` / `global_search_report` and asserts on the
//! reply and on the log lines a thread-local subscriber captures. The deadline
//! test holds the index write lock and injects a 50 ms deadline, so nothing
//! waits on a sleep. #12108 AC3: the cold first query's structure (disk load,
//! mmap-view read, no promotion, nested timings) has its own check here.
//! Test: this module.

use std::time::Duration;

use super::*;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::query_timeout::{with_query_deadline, QueryTimeoutConfig};

/// Collects every log line at `level` and above written on this thread.
#[derive(Clone, Default)]
pub(super) struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("capture lock")).into_owned()
    }

    /// The first captured line containing `needle`, or a panic naming the log.
    pub(super) fn line(&self, needle: &str) -> String {
        let log = self.text();
        log.lines()
            .find(|l| l.contains(needle))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("no line containing `{needle}` in:\n{log}"))
    }
}

/// The daemon's default filter is `info`, so the tests capture at `info`.
// #14256: shared with `tests_14256`.
pub(super) fn capture(level: tracing::Level) -> (Capture, tracing::subscriber::DefaultGuard) {
    let cap = Capture::default();
    let writer = cap.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(level)
        .with_ansi(false)
        .without_time()
        .finish();
    (cap, tracing::subscriber::set_default(subscriber))
}

/// Register `id` holding one BM25-searchable file.
async fn add_index(registry: &IndexRegistry, id: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let indexer = CodeIndexer::new(id, tmp.path());
    indexer
        .index_files_batch(&[("src/a.rs".into(), "fn shared_symbol() {}\n".into())])
        .await
        .expect("index batch");
    registry.register(IndexHandle::bare(
        IndexId::new(id.to_string()),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    ));
    tmp
}

fn query(text: &str) -> crate::core::indexer::SearchQuery {
    serde_json::from_value(serde_json::json!({ "text": text })).expect("SearchQuery")
}

/// The search log line and `meta.timings` carry every stage, and
/// `total_ms` is the reply's `latency_ms`.
///
/// Pre-fix the reply had no `meta.timings` and the log line one number.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn search_reports_per_stage_timings_in_log_and_meta() {
    let registry = IndexRegistry::new();
    let _tmp = add_index(&registry, "timings-10195").await;
    let state = Arc::new(SearchAppState::new(registry));

    let (cap, _guard) = capture(tracing::Level::INFO);
    let body = super::search::search_report(&state, "timings-10195", query("shared_symbol"))
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));

    let timings = &body["meta"]["timings"];
    for key in [
        "resolve_ms",
        "lock_ms",
        "embed_ms",
        "vector_ms",
        "lexical_ms",
        "ripgrep_ms",
        "fusion_ms",
        "rehydrate_wait_ms",
        "total_ms",
    ] {
        assert!(timings[key].is_u64(), "meta.timings.{key} missing: {body}");
    }
    assert!(timings["rehydrate_ran"].is_boolean(), "{body}");
    assert!(timings["hnsw_promoted"].is_boolean(), "{body}");
    assert_eq!(timings["total_ms"], body["latency_ms"], "{body}");

    let line = cap.line(": search index_id=timings-10195 ");
    for field in [
        "latency_ms=",
        "resolve_ms=",
        "lock_ms=",
        "embed_ms=",
        "vector_ms=",
        "lexical_ms=",
        "ripgrep_ms=",
        "fusion_ms=",
        "rehydrate_wait_ms=",
        "rehydrate_ran=",
        "hnsw_promoted=",
    ] {
        assert!(line.contains(field), "missing `{field}` in: {line}");
    }
}

/// A search the deadline cancels logs `query_timeout` at WARN with its index
/// id, its query, the stage it was in and the elapsed time.
///
/// Pre-fix the only line was `query_timeout ... timeout_secs=0`, with no index
/// id, query or stage; then both lines were written for one cancellation.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_search_cancelled_at_the_deadline_logs_index_query_and_stage() {
    let registry = IndexRegistry::new();
    let _tmp = add_index(&registry, "stalled-10195").await;
    let state = Arc::new(SearchAppState::new(registry));
    let handle = state
        .registry
        .get(&IndexId::new("stalled-10195".to_string()))
        .expect("index");
    let held = handle.indexer.write().await;

    let (cap, _guard) = capture(tracing::Level::WARN);
    let cfg = QueryTimeoutConfig::from_duration(Duration::from_millis(50));
    let search = super::search::search_report(&state, "stalled-10195", query("stalled query"));
    let (status, _) = with_query_deadline(&cfg, search)
        .await
        .expect_err("the held lock outlasts the deadline");
    assert_eq!(status, axum::http::StatusCode::REQUEST_TIMEOUT);
    drop(held);

    let line = cap.line("index_id=stalled-10195");
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("query_timeout"), "{line}");
    assert!(line.contains("query=stalled query"), "{line}");
    assert!(line.contains("stage=lock"), "{line}");
    let elapsed: u64 = line
        .split("elapsed_ms=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no elapsed_ms in: {line}"));
    assert!(elapsed >= 50, "elapsed_ms is at least the deadline: {line}");
    // #10195: the deadline wrapper adds no second `query_timeout` line.
    let log = cap.text();
    let timeouts = log.lines().filter(|l| l.contains("query_timeout")).count();
    assert_eq!(
        timeouts, 1,
        "one query_timeout line per cancellation:\n{log}"
    );
}

/// `search_all` writes one `info` line naming its target index ids.
///
/// Pre-fix the fan-out logged only at debug, so nothing reached an `info`
/// filter.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn search_all_logs_one_info_line_with_its_target_indexes() {
    let registry = IndexRegistry::new();
    let _a = add_index(&registry, "fan-a-10195").await;
    let _b = add_index(&registry, "fan-b-10195").await;
    let state = Arc::new(SearchAppState::new(registry));
    let req: GlobalSearchRequest =
        serde_json::from_value(serde_json::json!({ "query": "shared_symbol", "top_k": 5 }))
            .expect("request");

    let (cap, _guard) = capture(tracing::Level::INFO);
    super::search_global::global_search_report(&state, req)
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));

    let log = cap.text();
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("search_all")).collect();
    assert_eq!(lines.len(), 1, "one line per call:\n{log}");
    let line = lines[0];
    assert!(line.contains(" INFO "), "{line}");
    assert!(
        line.contains("fan-a-10195") && line.contains("fan-b-10195"),
        "{line}"
    );
    assert!(line.contains("latency_ms="), "{line}");
}

/// A search that lazy-loads a cold index counts the load in `latency_ms`.
///
/// Pre-fix the clock started after `resolve_or_load_index`, so `latency_ms`
/// left out the injected load time.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_cold_lazy_load_counts_in_latency_ms() {
    const LOAD: Duration = Duration::from_millis(300);
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-10195-cold-");
    let id = "cold-latency-10195";
    let mut entry = crate::service::persistence::PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry]);
    *super::index_resolve::TEST_COLD_LOAD_DELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), LOAD));

    let (cap, _guard) = capture(tracing::Level::INFO);
    let reply = super::search::search_report(&state, id, query("authenticate")).await;
    *super::index_resolve::TEST_COLD_LOAD_DELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    let body = reply.unwrap_or_else(|(s, b)| panic!("{s}: {b}"));

    let load_ms = LOAD.as_millis() as u64;
    let latency = body["latency_ms"].as_u64().expect("latency_ms");
    assert!(latency >= load_ms, "latency_ms spans the load: {body}");
    let line = cap.line(&format!(": search index_id={id} "));
    let logged: u64 = line
        .split("latency_ms=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no latency_ms in: {line}"));
    assert!(
        logged >= load_ms,
        "logged latency_ms spans the load: {line}"
    );
}

/// #12108: a search served from an mmap view splits `vector_ms` into lock
/// wait, traversal and mapping, in both `meta.timings` and the log line.
///
/// Pre-fix the vector lane reported one number, so a 27 s cold `vector_ms`
/// could not be attributed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn search_log_splits_the_vector_lane() {
    use crate::core::store::{UsearchStore, VectorStore};
    let tmp = tempfile::tempdir().expect("tempdir");
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    let heap = Arc::new(UsearchStore::new(8).expect("store"));
    let indexer = CodeIndexer::new("split-12108", tmp.path())
        .with_components(Arc::clone(&embedder), heap.clone() as Arc<dyn VectorStore>);
    indexer
        .index_files_batch(&[("src/a.rs".into(), "fn shared_symbol() {}\n".into())])
        .await
        .expect("index batch");
    // #14488: outside the indexed root, so nothing can index the snapshot.
    let snapshot_dir = tempfile::tempdir().expect("snapshot dir");
    let snapshot = snapshot_dir.path().join("hnsw.usearch");
    heap.save(&snapshot).await.expect("save");
    let view = UsearchStore::load_from(&snapshot)
        .await
        .expect("load")
        .expect("snapshot present");
    let mut indexer = indexer;
    indexer.set_store(Arc::new(view));

    let mut handle = IndexHandle::bare(
        IndexId::new("split-12108".to_string()),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    );
    // #14488: no watcher; a write by its start rescan promotes the view.
    handle.serve_only = true;
    // The vector lane runs only once the semantic stage reads ready.
    handle.stages.write().await.semantic.status = crate::core::registry::StageStatus::Ready;
    let registry = IndexRegistry::new();
    registry.register(handle);
    let state = SearchAppState::new(registry);
    state.install_embedder(embedder).await;
    let state = Arc::new(state);

    let (cap, _guard) = capture(tracing::Level::INFO);
    let body = super::search::search_report(&state, "split-12108", query("shared symbol lookup"))
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));

    let timings = &body["meta"]["timings"];
    for key in ["vector_lock_ms", "vector_traverse_ms", "vector_map_ms"] {
        assert!(timings[key].is_u64(), "meta.timings.{key} missing: {body}");
    }
    assert_eq!(
        timings["hnsw_view"], true,
        "the search ran on the view: {body}"
    );

    let line = cap.line(": search index_id=split-12108 ");
    for field in [
        "vector_lock_ms=",
        "vector_traverse_ms=",
        "vector_map_ms=",
        "hnsw_view=true",
    ] {
        assert!(line.contains(field), "missing `{field}` in: {line}");
    }
}

/// #11964: `meta.timings` and the search log line split `fusion_ms` into the
/// chunk fetch (queue wait included), KG expansion and the MMR pass.
///
/// Pre-fix `fusion_ms` was one number, so a 1 s fusion spike could not be
/// attributed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn search_log_splits_the_fusion_stage() {
    let registry = IndexRegistry::new();
    let _tmp = add_index(&registry, "fusion-11964").await;
    let state = Arc::new(SearchAppState::new(registry));

    let (cap, _guard) = capture(tracing::Level::INFO);
    let body = super::search::search_report(&state, "fusion-11964", query("shared_symbol"))
        .await
        .unwrap_or_else(|(s, b)| panic!("expected 200, got {s}: {b}"));

    let timings = &body["meta"]["timings"];
    let fields = [
        "chunk_fetch_ms",
        "chunk_fetch_queue_ms",
        "kg_ms",
        "rerank_ms",
    ];
    for key in fields {
        assert!(timings[key].is_u64(), "meta.timings.{key} missing: {body}");
    }
    assert!(timings["fusion_ms"].is_u64(), "fusion_ms stays: {body}");

    let line = cap.line(": search index_id=fusion-11964 ");
    for key in fields {
        assert!(
            line.contains(&format!(" {key}=")),
            "missing `{key}` in: {line}"
        );
    }
}

/// One field of `meta.timings` as a number, or a panic naming the body.
fn timing(body: &serde_json::Value, key: &str) -> u64 {
    body["meta"]["timings"][key]
        .as_u64()
        .unwrap_or_else(|| panic!("meta.timings.{key} missing: {body}"))
}

/// #12108: one reply's stage and vector-split timings nest inside its total.
///
/// Each stage is a disjoint, sequential lap inside the request span, and each
/// vector sub-step runs inside the vector lap, so the floored milliseconds can
/// only sum to at most their parent. No wall-clock threshold is asserted.
fn assert_timings_nest(body: &serde_json::Value) {
    let total = timing(body, "total_ms");
    assert_eq!(Some(total), body["latency_ms"].as_u64(), "{body}");
    let stages: u64 = [
        "resolve_ms",
        "lock_ms",
        "embed_ms",
        "vector_ms",
        "lexical_ms",
        "ripgrep_ms",
        "fusion_ms",
    ]
    .iter()
    .map(|k| timing(body, k))
    .sum();
    assert!(
        stages <= total,
        "stages sum {stages} > total {total}: {body}"
    );
    let split: u64 = ["vector_lock_ms", "vector_traverse_ms", "vector_map_ms"]
        .iter()
        .map(|k| timing(body, k))
        .sum();
    let vector = timing(body, "vector_ms");
    assert!(
        split <= vector,
        "split {split} > vector_ms {vector}: {body}"
    );
}

/// #12108 AC3: the first query on a cold-parked index loads it from disk,
/// runs the vector lane on the mmap view without promoting it, and reports a
/// nested timing breakdown; the repeat query takes the warm path.
///
/// Why: the reported 27 s cold first query (`vector_ms=27150`,
/// `hnsw_promoted=false`) had no regression check. Its latency depends on
/// host RAM and page cache, so this guards the cold path's structure instead.
/// What: seeds a colocated index and its HNSW snapshot on disk, parks it in
/// the cold store, then queries twice through `search_report`. Asserts the
/// cold-to-hot transition, the hit, `hnsw_view=true`, `hnsw_promoted=false`,
/// `rehydrate_ran=false` and nested timings on both replies, and one log line
/// per query. No latency figure is asserted; the host-dependent bench is the
/// sandbox sequence recorded on #12108.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn cold_first_query_loads_from_disk_and_reads_the_mmap_view() {
    use crate::service::persistence::{hnsw_path_for_entry, PersistedIndex};
    use crate::service::persistence_loader::build_indexer_from_entry;

    let id = "cold-first-12108";
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12108-cold-");
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;

    // Seed: index one file and write the HNSW snapshot, then close the index
    // so the query reopens it from disk, as after a daemon restart.
    {
        let seed = build_indexer_from_entry(&entry, &embedder)
            .await
            .expect("seed build");
        seed.index_files_batch(&[("src/a.rs".into(), "fn cold_symbol_12108() {}\n".into())])
            .await
            .expect("index batch");
        let snapshot = hnsw_path_for_entry(&entry).expect("hnsw path");
        assert!(
            seed.save_vector_store(&snapshot).await.expect("save"),
            "the seed wrote an HNSW snapshot"
        );
    }

    let state = SearchAppState::new(IndexRegistry::new());
    state.install_embedder(Arc::clone(&embedder)).await;
    let state = Arc::new(state);
    state.cold_store.register_cold_entries(vec![entry]);
    let index_id = IndexId::new(id.to_string());
    assert!(state.registry.get(&index_id).is_none(), "starts cold");

    let (cap, _guard) = capture(tracing::Level::INFO);
    let cold = super::search::search_report(&state, id, query("cold symbol lookup"))
        .await
        .unwrap_or_else(|(s, b)| panic!("cold query: expected 200, got {s}: {b}"));

    // Cold path: the query restored the index from disk into the registry.
    assert!(state.registry.get(&index_id).is_some(), "loaded: {cold}");
    assert!(!state.cold_store.contains(&index_id), "cold entry consumed");
    let hits = cold["results"].as_array().expect("results");
    assert!(
        hits.iter()
            .any(|h| h["file"].as_str().is_some_and(|f| f.ends_with("src/a.rs"))),
        "the seeded chunk answers the cold query: {cold}"
    );
    let t = &cold["meta"]["timings"];
    assert_eq!(
        t["hnsw_view"], true,
        "vector lane ran on the mmap view: {cold}"
    );
    assert_eq!(t["hnsw_promoted"], false, "a read does not promote: {cold}");
    assert_eq!(t["rehydrate_ran"], false, "no evict rehydrate: {cold}");
    assert_timings_nest(&cold);
    let line = cap.line(&format!(": search index_id={id} "));
    for field in [
        "hnsw_view=true",
        "hnsw_promoted=false",
        "vector_traverse_ms=",
    ] {
        assert!(line.contains(field), "missing `{field}` in: {line}");
    }

    // Warm path: the repeat query finds the index hot and still on the view.
    let warm = super::search::search_report(&state, id, query("cold symbol lookup"))
        .await
        .unwrap_or_else(|(s, b)| panic!("warm query: expected 200, got {s}: {b}"));
    let t = &warm["meta"]["timings"];
    assert_eq!(t["hnsw_view"], true, "{warm}");
    assert_eq!(t["hnsw_promoted"], false, "{warm}");
    assert_eq!(t["rehydrate_ran"], false, "{warm}");
    assert_timings_nest(&warm);
    let needle = format!(": search index_id={id} ");
    let log = cap.text();
    let lines = log.lines().filter(|l| l.contains(&needle)).count();
    assert_eq!(lines, 2, "one search line per query:\n{log}");
}
