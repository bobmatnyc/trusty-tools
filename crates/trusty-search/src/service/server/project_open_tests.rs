//! `search.project.open` loads an index and starts nothing else (#14528).
//!
//! Why: a session start must not cause a reindex, an embed or a tree scan, and
//! an index it opened must still catch up on its first real use.
//! What: every case drives the real daemon state over a real corpus on disk.
//! Index ids are per test: the reindex claim slot is process-global.
//! Test: this module.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use trusty_common::uds::server::{RpcResponse, RpcRouter};

use crate::core::registry::{IndexId, IndexRegistry, StageStatus};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::ReindexStatus;
use crate::service::rpc::error::CODE_NOT_FOUND;
use crate::service::rpc::project_ensure::{self, METHOD_PROJECT_ENSURE};
use crate::service::rpc::project_map::{self, METHOD_PROJECT_PARK, METHOD_PROJECT_UNPARK};
use crate::service::rpc::project_open::{self, METHOD_PROJECT_OPEN};
use crate::service::server::index_resolve::{
    TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use crate::service::server::reindex_handlers::{reindex_report, ReindexRequest};
use crate::service::server::SearchAppState;

/// How long a background catch-up may take before a test gives up.
const SETTLE: Duration = Duration::from_secs(30);

struct Fixture {
    tmp: tempfile::TempDir,
    _root_guard: tempfile::TempDir,
    root: PathBuf,
    id: IndexId,
    state: Arc<SearchAppState>,
    router: RpcRouter,
}

impl Fixture {
    async fn call(&self, method: &str, params: serde_json::Value) -> RpcResponse {
        let frame = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .expect("frame");
        self.router.dispatch(&frame).await
    }

    async fn ok(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let r = self.call(method, params).await;
        r.result
            .unwrap_or_else(|| panic!("{method} failed: {:?}", r.error))
    }

    async fn open(&self) -> serde_json::Value {
        let params = serde_json::json!({ "root": self.root });
        self.ok(METHOD_PROJECT_OPEN, params).await
    }

    fn live(&self) -> bool {
        self.state.registry.get(&self.id).is_some()
    }

    fn reindexed(&self) -> bool {
        self.state.reindex_progress.get(&self.id).is_some()
    }

    async fn watching(&self) -> bool {
        self.state.watcher_manager.is_watching(&self.id).await
    }

    async fn semantic(&self) -> StageStatus {
        let handle = self.state.registry.get(&self.id).expect("resident");
        let status = handle.stages.read().await.semantic.status;
        status
    }

    /// Unload the index as an operator park does: saved, unwatched, on disk.
    async fn park(&self) {
        let params = serde_json::json!({ "index_id": self.id.0, "decommission": true });
        let parked = self.ok(METHOD_PROJECT_PARK, params).await;
        assert_eq!(parked["unloaded"], true, "{parked}");
        assert!(!self.live(), "premise: unloaded");
    }

    /// Unload the index and leave it cold, not parked: the state of an index
    /// the resident cap or a restart left on disk.
    async fn unload(&self) {
        self.park().await;
        let map = crate::core::project_map_io::map_path_beside(&self.registry());
        crate::service::project_map_state::unpark_decision(&map, &self.id.0).expect("unpark");
        self.state
            .cold_store
            .register_cold_entries(vec![self.row()]);
    }

    fn registry(&self) -> PathBuf {
        self.tmp.path().join("indexes.toml")
    }

    fn row(&self) -> PersistedIndex {
        crate::service::persistence::find_index_registry_entry_at(&self.registry(), &self.id.0)
            .expect("read indexes.toml")
            .expect("the row is kept")
    }

    /// Search over the daemon's own search body; the number of hits in `file`.
    async fn hits_in(&self, text: &str, file: &str) -> usize {
        let query = serde_json::from_value(serde_json::json!({ "text": text })).expect("query");
        let body = crate::service::server::search_report(&self.state, &self.id.0, query)
            .await
            .unwrap_or_else(|(s, b)| panic!("search refused {s}: {b}"));
        let rows = body["results"].as_array().cloned().unwrap_or_default();
        rows.iter()
            .filter(|r| r["file"].as_str().is_some_and(|f| f.ends_with(file)))
            .count()
    }

    /// Search until `file` has a hit (`want`) or none, within [`SETTLE`].
    async fn search_until(&self, text: &str, file: &str, want: bool) {
        let deadline = tokio::time::Instant::now() + SETTLE;
        while (self.hits_in(text, file).await > 0) != want {
            assert!(
                tokio::time::Instant::now() < deadline,
                "`{text}` in {file}: wanted hits = {want}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// A resident index `id` over a main checkout with one indexed file.
async fn fixture(id: &str) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (root_guard, root) =
        crate::service::server::test_support::allowlisted_index_root("ts-14528-open-");
    std::fs::create_dir_all(root.join(".git")).expect(".git dir");
    let source = "pub fn first_symbol() -> u32 { 1 }\n";
    std::fs::write(root.join("a.rs"), source).expect("file");
    let row = PersistedIndex {
        colocated: true,
        ..PersistedIndex::new(id, &root)
    };
    let registry = tmp.path().join("indexes.toml");
    crate::service::persistence::save_index_registry_at(&registry, std::slice::from_ref(&row))
        .expect("seed indexes.toml");
    let state = SearchAppState::new(IndexRegistry::new()).with_registry_path(registry);
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    state.cold_store.register_cold_entries(vec![row]);
    let req = serde_json::from_value(serde_json::json!({ "path": "a.rs", "content": source }))
        .expect("IndexFileRequest");
    crate::service::server::index_file_report(&state, id, req)
        .await
        .expect("the write loads and fills the index");
    let router = project_open::register(RpcRouter::new(), &state);
    let router = project_ensure::register(router, &state);
    let router = project_map::register(router, &state);
    Fixture {
        tmp,
        _root_guard: root_guard,
        root,
        id: IndexId::new(id),
        state,
        router,
    }
}

/// Why: rules 1 to 3 — an unloaded index is loaded with its data, and nothing
/// else starts: no reindex, no watcher (its start is a full-tree check).
/// What: a second open finds it resident and still starts nothing.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn opening_an_unloaded_index_queues_nothing_and_starts_no_watcher() {
    let fx = fixture("open-cold-14528").await;
    fx.unload().await;

    let out = fx.open().await;
    assert_eq!(out["index_id"], fx.id.0.as_str(), "{out}");
    assert_eq!(out["loaded"], true, "{out}");
    assert_eq!(out["unparked"], false, "{out}");
    assert_eq!(out["reindex_queued"], false, "{out}");
    assert!(out["status"]["chunk_count"].as_u64() > Some(0), "{out}");
    assert!(fx.live(), "the index is resident");

    let again = fx.open().await;
    assert_eq!(again["loaded"], false, "{again}");
    assert!(!fx.reindexed(), "an open queues no reindex");
    assert!(!fx.watching().await, "an open starts no watcher");
}

/// Why: rule 3 — `search.project.unpark` and `search.project.ensure` queue a
/// reindex for a parked index; an open clears the park without one.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn opening_a_parked_index_clears_the_park_and_queues_nothing() {
    let fx = fixture("open-parked-14528").await;
    fx.park().await;

    let out = fx.open().await;
    assert_eq!(out["unparked"], true, "{out}");
    assert_eq!(out["loaded"], true, "{out}");
    assert!(!fx.reindexed(), "an open queues no reindex");
    assert!(!fx.watching().await, "an open starts no watcher");
    let params = serde_json::json!({ "index_id": fx.id.0 });
    let unpark = fx.call(METHOD_PROJECT_UNPARK, params).await;
    assert_eq!(
        unpark.error.map(|e| e.code),
        Some(CODE_NOT_FOUND),
        "the park row is gone"
    );
}

/// Why: rule 3, second half — the callers without the open keep their reindex.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn ensure_and_unpark_still_queue_a_reindex() {
    let ensured = fixture("ensure-queues-14528").await;
    ensured.park().await;
    let params = serde_json::json!({ "project_key": "o/r", "name": "r", "root": ensured.root });
    let out = ensured.ok(METHOD_PROJECT_ENSURE, params).await;
    assert_eq!(out["reindex_queued"], true, "{out}");
    assert!(ensured.reindexed());

    let unparked = fixture("unpark-queues-14528").await;
    unparked.park().await;
    let params = serde_json::json!({ "index_id": unparked.id.0 });
    let out = unparked.ok(METHOD_PROJECT_UNPARK, params).await;
    assert_eq!(out["reindex_queued"], true, "{out}");
    assert!(unparked.reindexed());
}

/// Why: rule 2 — a missing index is reported, never created.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn opening_a_root_with_no_index_creates_nothing() {
    let fx = fixture("open-other-14528").await;
    let (_guard, root) =
        crate::service::server::test_support::allowlisted_index_root("ts-14528-none-");
    let refused = fx
        .call(METHOD_PROJECT_OPEN, serde_json::json!({ "root": root }))
        .await;
    let err = refused.error.expect("a root with no index is refused");
    assert_eq!(err.code, CODE_NOT_FOUND);
    assert_eq!(err.data.expect("data")["error"], "project_not_indexed");
    let rows = crate::service::persistence::load_index_registry_at(&fx.registry()).expect("rows");
    assert_eq!(rows.len(), 1, "no row was added");
    assert_eq!(fx.state.registry.list().len(), 1, "no index was added");
}

/// Why: Fail-Open Check — an index that cannot load is an error, not an open.
/// What: the root's corpus is replaced by bytes redb refuses.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_open_that_cannot_load_is_an_error() {
    let fx = fixture("open-broken-14528").await;
    fx.unload().await;
    let corpus = fx.root.join(".trusty-search").join("index.redb");
    std::fs::write(&corpus, b"not a redb file").expect("damage the corpus");
    let refused = fx
        .call(METHOD_PROJECT_OPEN, serde_json::json!({ "root": fx.root }))
        .await;
    assert!(refused.result.is_none(), "{:?}", refused.result);
    let data = refused.error.expect("error").data.expect("data");
    assert!(
        data["error"].is_string(),
        "the refusal names its state: {data}"
    );
    assert!(!fx.live());
    assert!(!fx.reindexed(), "a failed open repairs nothing by itself");
}

/// Why: rule 6 — duplicate and concurrent starts cause at most one load.
/// What: the restore of this id is slowed and counted; four opens of the parked
/// index run at once.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn concurrent_opens_load_once_and_queue_nothing() {
    let fx = fixture("open-race-14528").await;
    fx.park().await;
    let armed = Some((fx.id.0.clone(), Duration::from_millis(200)));
    *TEST_DETACHED_RESTORE_DELAY.lock().expect("hook") = armed;
    TEST_DETACHED_RESTORE_STARTS.store(0, Ordering::SeqCst);

    let (a, b, c, d) = tokio::join!(fx.open(), fx.open(), fx.open(), fx.open());

    let starts = TEST_DETACHED_RESTORE_STARTS.swap(0, Ordering::SeqCst);
    *TEST_DETACHED_RESTORE_DELAY.lock().expect("hook") = None;
    for out in [&a, &b, &c, &d] {
        assert_eq!(out["index_id"], fx.id.0.as_str(), "{out}");
    }
    assert_eq!(starts, 1, "four opens, one load");
    assert!(!fx.reindexed());
}

/// Why: rule 2 — a load finds chunks with no vector and queues an embed
/// backfill. A session start must not; the first real use must.
/// What: the vector snapshot is removed on disk, so every vector is missing.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn opening_an_index_with_a_vector_gap_queues_no_embedding() {
    let fx = fixture("open-gap-14528").await;
    fx.unload().await;
    remove_vectors(&fx);

    fx.open().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        fx.semantic().await,
        StageStatus::Pending,
        "no backfill started, and the stage does not read ready"
    );
    let handle = fx.state.registry.get(&fx.id).expect("resident");
    assert_eq!(handle.indexer.read().await.vector_count().await, Some(0));
}

/// Why: rule 5 — automatic repair is only deferred, not lost.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn the_first_use_after_an_open_queues_the_owed_embedding() {
    let fx = fixture("open-owed-14528").await;
    fx.unload().await;
    remove_vectors(&fx);
    fx.open().await;
    assert_eq!(fx.semantic().await, StageStatus::Pending);

    fx.hits_in("first_symbol", "a.rs").await;
    let deadline = tokio::time::Instant::now() + SETTLE;
    while fx.semantic().await != StageStatus::Ready {
        assert!(tokio::time::Instant::now() < deadline, "never backfilled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Delete the vector snapshot files of an unloaded index.
fn remove_vectors(fx: &Fixture) {
    let mut removed = 0;
    for entry in std::fs::read_dir(fx.root.join(".trusty-search")).expect("storage dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().expect("name").to_string_lossy();
        if name.starts_with("hnsw") {
            std::fs::remove_file(&path).expect("remove snapshot");
            removed += 1;
        }
    }
    assert!(removed > 0, "premise: the park saved a vector snapshot");
}

/// Why: rule 5 — the first real search wakes the watcher and finds edits made
/// while the index was only open; live updates and deletes work from then on.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn the_first_search_after_an_open_wakes_the_watcher_and_finds_missed_edits() {
    let fx = fixture("open-wake-14528").await;
    fx.unload().await;
    fx.open().await;
    let missed = "pub fn missed_edit_symbol() -> u32 { 2 }\n";
    std::fs::write(fx.root.join("missed.rs"), missed).expect("edit");
    assert!(!fx.watching().await, "premise: opened, not watched");

    fx.search_until("missed_edit_symbol", "missed.rs", true)
        .await;
    assert!(fx.watching().await, "the first search started the watcher");

    let live = "pub fn live_edit_symbol() -> u32 { 3 }\n";
    std::fs::write(fx.root.join("live.rs"), live).expect("edit");
    fx.search_until("live_edit_symbol", "live.rs", true).await;
    std::fs::remove_file(fx.root.join("live.rs")).expect("delete");
    fx.search_until("live_edit_symbol", "live.rs", false).await;
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Why: tm publishes the active set when a session starts, and the pull loaded
/// each member and started its watcher.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_prewake_loads_the_index_and_starts_no_watcher() {
    use trusty_common::residency::{ActiveProject, ActiveProjectSet};
    let fx = fixture("open-prewake-14528").await;
    fx.unload().await;
    // Mutation, not literals: both types are `#[non_exhaustive]`.
    let mut project = ActiveProject::default();
    project.index_ids = vec![fx.id.0.clone()];
    let mut set = ActiveProjectSet::default();
    set.projects = vec![project];

    let now = std::time::Instant::now();
    crate::service::server::residency_pull::apply_pull(&fx.state, Ok(set), now).await;

    assert!(fx.live(), "the member is resident");
    assert!(!fx.watching().await, "a pre-wake starts no watcher");
    assert!(!fx.reindexed());
}

/// Collects the log lines written on this thread.
#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Run one reindex to its end and return the log it wrote.
async fn log_of_reindex(fx: &Fixture, request: ReindexRequest) -> String {
    let cap = Capture::default();
    let writer = cap.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    fx.state.reindex_progress.remove(&fx.id);
    reindex_report(&fx.state, &fx.id.0, Some(request))
        .await
        .expect("accepted");
    let progress = fx
        .state
        .reindex_progress
        .get(&fx.id)
        .map(|p| Arc::clone(p.value()))
        .expect("progress");
    let deadline = tokio::time::Instant::now() + SETTLE;
    while progress.status.load() == ReindexStatus::Running {
        assert!(tokio::time::Instant::now() < deadline, "reindex never ends");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let bytes = cap.0.lock().expect("capture").clone();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn line<'a>(log: &'a str, needle: &str) -> &'a str {
    log.lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no `{needle}` line in:\n{log}"))
}

/// Why: rule 7 — the swap line said "force reindex" for every run, and no line
/// said who asked. The caller is client input, so a path must not reach the log.
/// What: single-thread runtime, so the spawned run logs to this thread.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_accepted_reindex_logs_its_caller_and_force_flag() {
    let fx = fixture("open-log-14528").await;
    std::fs::write(fx.root.join("b.rs"), "pub fn b() {}\n").expect("file");

    let named = ReindexRequest {
        caller: Some("trusty-search-cli".into()),
        ..Default::default()
    };
    let log = log_of_reindex(&fx, named).await;
    let accepted = line(&log, "reindex accepted");
    assert!(accepted.contains("trusty-search-cli"), "{accepted}");
    assert!(accepted.contains("force=false"), "{accepted}");
    let root = fx.root.to_string_lossy();
    assert!(!accepted.contains(root.as_ref()), "{accepted}");
    let swapped = line(&log, "atomically swapped");
    assert!(!swapped.contains("force"), "{swapped}");

    let forced = ReindexRequest {
        force: Some(true),
        caller: Some("/Users/someone/secret".into()),
        ..Default::default()
    };
    let log = log_of_reindex(&fx, forced).await;
    let accepted = line(&log, "reindex accepted");
    assert!(accepted.contains("force=true"), "{accepted}");
    assert!(accepted.contains("unknown"), "{accepted}");
    assert!(!log.contains("/Users/someone/secret"), "{log}");
}
