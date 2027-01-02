//! `search.project.open` loads an index and starts nothing else (#14528).
//!
//! Why: a session start must not cause a reindex, an embed or a tree scan, and
//! an index it opened must still catch up on its first real use.
//! What: every case drives the real daemon state over a real corpus on disk.
//! Index ids are per test: the reindex claim slot is process-global.
//! Test: this module.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use trusty_common::uds::server::{RpcResponse, RpcRouter};

use crate::core::project_map::{ParkReason, ParkedIndex, ProjectMap};
use crate::core::registry::{IndexId, IndexRegistry, StageStatus};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::ReindexStatus;
use crate::service::rpc::error::{CODE_CONFLICT, CODE_NOT_FOUND};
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

    fn map_path(&self) -> PathBuf {
        crate::core::project_map_io::map_path_beside(&self.registry())
    }

    /// The project map as it is on disk.
    fn map(&self) -> ProjectMap {
        crate::core::project_map_io::load(&self.map_path())
            .expect("read the map")
            .unwrap_or_default()
    }

    /// Record that `index_id` at this root is parked for `reason`.
    fn write_park(&self, index_id: &str, reason: ParkReason) {
        let row = ParkedIndex {
            index_id: index_id.to_string(),
            key: format!("root:{}", self.root.display()),
            root_path: self.root.clone(),
            reason,
            parked_unix: 1,
        };
        crate::core::project_map_io::update(&self.map_path(), |map| {
            let mut map = map.unwrap_or_default();
            map.park(row);
            Ok((Some(map), ()))
        })
        .expect("write the map");
    }

    /// Grep this index; the number of matches. No search runs, so only the
    /// first-use step can start the watcher.
    async fn grep(&self, pattern: &str) -> usize {
        let req = serde_json::from_value(serde_json::json!({ "pattern": pattern }));
        crate::service::server::grep_report(&self.state, &self.id.0, req.expect("request"))
            .await
            .map_or(0, |found| found.total)
    }

    /// Grep until the watcher runs, within [`SETTLE`]. An OS watch start can
    /// fail once under load, so each round is one more use.
    async fn grep_until_watching(&self, why: &str) {
        let deadline = tokio::time::Instant::now() + SETTLE;
        while !self.watching().await {
            assert!(tokio::time::Instant::now() < deadline, "{why}");
            self.grep("first_symbol").await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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
    fixture_stored(id, true).await
}

/// [`fixture`], with the index data under the root (`colocated`) or in the
/// test process's own data dir.
async fn fixture_stored(id: &str, colocated: bool) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (root_guard, root) =
        crate::service::server::test_support::allowlisted_index_root("ts-14528-open-");
    std::fs::create_dir_all(root.join(".git")).expect(".git dir");
    let source = "pub fn first_symbol() -> u32 { 1 }\n";
    std::fs::write(root.join("a.rs"), source).expect("file");
    let row = PersistedIndex {
        colocated,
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
/// reindex for a parked index; an open ends a decommission park without one.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn opening_a_decommissioned_index_clears_the_park_and_queues_nothing() {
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

/// Why: #14528 — a park an operator asked for must survive a session start, and
/// the session must hear about it with the command that ends it. A map that
/// cannot be read may hold such a park.
/// What: every reason `project park` writes is refused and nothing loads; then
/// a corrupt map is refused too.
/// Test: this test. Before the fix the open cleared every park.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_open_leaves_an_operator_park_and_reports_it() {
    let fx = fixture("open-operator-14528").await;
    fx.park().await;
    let params = serde_json::json!({ "root": fx.root });
    for reason in [
        ParkReason::Operator,
        ParkReason::Worktree,
        ParkReason::Orphaned,
    ] {
        fx.write_park(&fx.id.0, reason);
        let refused = fx.call(METHOD_PROJECT_OPEN, params.clone()).await;
        let err = refused.error.expect("a parked index is not opened");
        assert_eq!(err.code, CODE_CONFLICT, "{reason:?}");
        let data = err.data.expect("data");
        assert_eq!(data["error"], "index_parked", "{data}");
        assert_eq!(data["index_id"], fx.id.0.as_str(), "{data}");
        assert_eq!(data["reason"], serde_json::json!(reason), "{data}");
        let fix = format!("trusty-search project unpark {}", fx.id.0);
        let text = data["message"].as_str().expect("message");
        assert!(text.contains(&fix), "{text}");
        assert!(!fx.live(), "{reason:?}: nothing is loaded");
        assert!(!fx.state.cold_store.contains(&fx.id), "{reason:?}");
        assert!(!fx.reindexed(), "{reason:?}: nothing is queued");
        let row = fx.map().parked_row(&fx.id.0).cloned();
        assert_eq!(row.expect("still parked").reason, reason);
    }

    std::fs::write(fx.map_path(), "{ not a map").expect("damage the map");
    let refused = fx.call(METHOD_PROJECT_OPEN, params).await;
    assert!(refused.result.is_none(), "{:?}", refused.result);
    assert!(!fx.live(), "an unread map opens nothing");
}

/// Why: `operator` is the reason of a parked same-root sibling, so the index
/// in use at that root must still open.
/// Test: this test. Before the fix the open picked the parked sibling.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_open_ignores_a_parked_sibling_of_the_same_root() {
    let fx = fixture("open-sibling-14528").await;
    fx.unload().await;
    fx.write_park("open-sibling-parked-14528", ParkReason::Operator);

    let out = fx.open().await;
    assert_eq!(out["index_id"], fx.id.0.as_str(), "{out}");
    assert_eq!(out["unparked"], false, "{out}");
    assert!(fx.map().is_parked("open-sibling-parked-14528"));
}

/// Why: a chunk page held the indexer's read guard while the first-use step
/// read the indexer again. A writer that queued between the two reads blocked
/// both for ever.
/// What: four writers take turns, so one is always queued when the page gets a
/// read guard.
/// Test: this test. On the old code the page never answers and the bounded
/// wait fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel]
async fn a_chunk_page_after_an_open_does_not_deadlock_behind_a_writer() {
    let fx = fixture("open-chunks-14528").await;
    fx.unload().await;
    fx.open().await;
    let handle = fx.state.registry.get(&fx.id).expect("resident");
    let done = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..4)
        .map(|_| {
            let (indexer, done) = (Arc::clone(&handle.indexer), Arc::clone(&done));
            tokio::spawn(async move {
                while !done.load(Ordering::SeqCst) {
                    let _held = indexer.write().await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let params = serde_json::from_value(serde_json::json!({})).expect("params");
    let page = crate::service::server::files::index_chunks_report(&fx.state, &fx.id.0, &params);
    let page = tokio::time::timeout(SETTLE, page).await;
    done.store(true, Ordering::SeqCst);
    let page = page.expect("the page is deadlocked behind a queued writer");
    let body = page.expect("a page");
    assert!(body["total"].as_u64() > Some(0), "{body}");
    for writer in writers {
        let ended = tokio::time::timeout(SETTLE, writer).await;
        ended.expect("every writer got its turn").expect("no panic");
    }
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Why: `search.chat` read the index without the first-use step, so it answered
/// from the state at the session start for ever.
/// What: only chat's own context search runs.
/// Test: this test. On the old code neither the edit nor the delete arrives.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_chat_after_an_open_picks_up_edits_and_deletes() {
    let fx = fixture("open-chat-14528").await;
    fx.unload().await;
    fx.open().await;
    let edited = fx.root.join("chat.rs");
    std::fs::write(&edited, "pub fn chat_edit_symbol() -> u32 { 4 }\n").expect("edit");

    for want in [true, false] {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let asked =
                crate::service::ui::search_for_context(&fx.state, &fx.id.0, "chat_edit_symbol", 10);
            let Ok(found) = asked.await else {
                panic!("chat got no context");
            };
            let sources = found.sources;
            let cited = |s: &serde_json::Value| {
                let file = s["file"].as_str();
                file.is_some_and(|f| f.ends_with("chat.rs"))
            };
            if sources.iter().any(cited) == want {
                break;
            }
            let late = tokio::time::Instant::now() >= deadline;
            assert!(!late, "chat still cites the old state (wanted {want})");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if want {
            std::fs::remove_file(&edited).expect("delete");
        }
    }
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Why: an open that finds its index loaded recorded nothing, so a watcher
/// stopped for idleness stayed stopped for every route but plain search.
/// What: the first use is a sweep over all indexes; a second loaded index that
/// no session opened stays unwatched.
/// Test: this test. On the old code the opened index is never watched.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn any_first_use_after_an_open_restarts_a_stopped_watcher() {
    let fx = fixture("open-resident-14528").await;
    let (_guard, other_root) =
        crate::service::server::test_support::allowlisted_index_root("ts-14528-other-");
    let other = IndexId::new("open-resident-other-14528");
    let row = PersistedIndex {
        colocated: true,
        ..PersistedIndex::new(&other.0, &other_root)
    };
    fx.state.cold_store.register_cold_entries(vec![row]);
    let source = "pub fn other_symbol() -> u32 { 5 }\n";
    std::fs::write(other_root.join("o.rs"), source).expect("file");
    let req = serde_json::from_value(serde_json::json!({ "path": "o.rs", "content": source }));
    crate::service::server::index_file_report(&fx.state, &other.0, req.expect("request"))
        .await
        .expect("the write loads the second index");
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
    fx.state.watcher_manager.stop_for_index(&other).await;

    let out = fx.open().await;
    assert_eq!(out["loaded"], false, "premise: already resident: {out}");
    assert!(!fx.watching().await, "an open starts no watcher");

    let deadline = tokio::time::Instant::now() + SETTLE;
    while !fx.watching().await {
        assert!(tokio::time::Instant::now() < deadline, "never restarted");
        let req = serde_json::from_value(serde_json::json!({ "pattern": "_symbol" }));
        crate::service::server::global_grep_report(&fx.state, req.expect("request"))
            .await
            .expect("the sweep answers");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !fx.state.watcher_manager.is_watching(&other).await,
        "a sweep must not wake an index no session opened"
    );
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Why: the first use dropped its record before the work ran, so a client that
/// went away during it lost the watcher for good.
/// What: the watcher start is held; the first use is dropped while it waits.
/// Test: this test. On the old code no later use starts the watcher.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_cancelled_first_use_still_starts_the_watcher() {
    use crate::service::watcher_start::{hold_next_start_for, starts_in_flight_for};
    let fx = Arc::new(fixture("open-cancel-14528").await);
    fx.unload().await;
    fx.open().await;

    let release = hold_next_start_for(&fx.root);
    let user = Arc::clone(&fx);
    let used = tokio::spawn(async move { user.grep("first_symbol").await });
    let deadline = tokio::time::Instant::now() + SETTLE;
    while starts_in_flight_for(&fx.root) == 0 {
        assert!(tokio::time::Instant::now() < deadline, "no start began");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    used.abort();
    let cut = used.await.expect_err("premise: the request was cut off");
    assert!(cut.is_cancelled(), "{cut}");
    drop(release);

    fx.grep_until_watching("the owed watcher was lost with the request")
        .await;
    let deadline = tokio::time::Instant::now() + SETTLE;
    while fx.state.opened_idle.contains_key(&fx.id) {
        assert!(tokio::time::Instant::now() < deadline, "still owed");
        fx.grep("first_symbol").await;
    }
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
}

/// Why: a watcher start that failed (a root on a disk that is not mounted) was
/// not tried again by any route but plain search.
/// What: the root is moved away for the first use, then moved back. The data
/// is not colocated: a repair's write under a missing root would make the root
/// again, so the watcher could start and the root could not move back (#14906).
/// Test: this test. On the old code the record is gone after the failed start.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_first_use_that_fails_leaves_the_work_for_the_next_one() {
    let fx = fixture_stored("open-retry-14528", false).await;
    fx.unload().await;
    fx.open().await;
    let away = fx.root.with_extension("away");
    std::fs::rename(&fx.root, &away).expect("move the root away");
    fx.grep("first_symbol").await;
    assert!(!fx.watching().await, "premise: no root, no watcher");
    let owed = fx.state.opened_idle.get(&fx.id).map(|r| r.owes_repairs());
    assert_eq!(owed, Some(false), "only the watcher is still owed");
    std::fs::rename(&away, &fx.root).expect("move the root back");

    fx.grep_until_watching("the failed start was never tried again")
        .await;
    fx.state.watcher_manager.stop_for_index(&fx.id).await;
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
