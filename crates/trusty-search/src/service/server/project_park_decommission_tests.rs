//! A decommission park over the socket: a main checkout unloads, its watcher
//! stops and its corpus stays (#10989).
//!
//! Why: tm decommissions a project's own index, which a plain park refuses
//! (a main checkout). These cases prove the decommission park against a real
//! loaded, watched index: the watcher stops, the corpus and registration stay,
//! and a park whose unload is refused leaves nothing parked.
//! Test: this module.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use trusty_common::uds::server::{RpcResponse, RpcRouter};

use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::{ParkRefused, UnloadLimits};
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::{
    hold_for_rescan, hold_index, index_semaphore, mark_index_permit_holder, HoldReason,
};
use crate::service::rpc::error::CODE_CONFLICT;
use crate::service::rpc::project_map;

const REPO: &str = "bobmatnyc/decom";

/// A resident, watched main checkout with one indexed file on disk.
struct Fixture {
    tmp: tempfile::TempDir,
    _root_guard: tempfile::TempDir,
    root: PathBuf,
    id: &'static str,
    state: Arc<SearchAppState>,
    router: RpcRouter,
}

/// An index's permit and its holder label, dropped label first as
/// `watch_rescan::reconcile_registered` drops them.
struct HeldPermit {
    _label: Box<dyn Send>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Fixture {
    fn corpus(&self) -> PathBuf {
        self.root.join(".trusty-search").join("index.redb")
    }

    fn map_path(&self) -> PathBuf {
        crate::core::project_map_io::map_path_beside(&self.tmp.path().join("indexes.toml"))
    }

    async fn call(&self, params: serde_json::Value) -> RpcResponse {
        self.call_method(project_map::METHOD_PROJECT_PARK, params)
            .await
    }

    async fn call_method(&self, method: &str, params: serde_json::Value) -> RpcResponse {
        let frame = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .expect("frame");
        self.router.dispatch(&frame).await
    }

    /// The result of a decommission park; a refusal panics with its RPC error.
    async fn decommissioned(&self) -> serde_json::Value {
        let answer = self
            .call(serde_json::json!({ "index_id": self.id, "decommission": true }))
            .await;
        match answer.result {
            Some(result) => result,
            None => panic!("the decommission park was refused: {:?}", answer.error),
        }
    }

    /// Take the index's permit as `label`'s task does; dropping it ends the task.
    async fn hold_permit(&self, label: &'static str) -> HeldPermit {
        let id = IndexId::new(self.id);
        let permit = index_semaphore(&id).acquire_owned();
        let permit = tokio::time::timeout(Duration::from_secs(30), permit)
            .await
            .expect("the watcher's own rescan ends")
            .expect("the permit is never closed");
        HeldPermit {
            _label: Box::new(mark_index_permit_holder(&id, label)),
            _permit: permit,
        }
    }

    /// A decommission park with short limits, counted from now.
    async fn park_within(&self, wait: Duration, detach: Duration) -> RpcResponse {
        let now = tokio::time::Instant::now();
        let limits = UnloadLimits {
            wait_until: now + wait,
            detach_by: now + detach,
        };
        let id = serde_json::json!(1);
        match project_map::park_report(&self.state, self.id, Some(limits)).await {
            Ok(result) => RpcResponse::success(id, result),
            Err(error) => RpcResponse::failure(id, error),
        }
    }

    /// A refused decommission park left the index loaded, watched and unparked,
    /// and its error names `holder`.
    async fn assert_refused_by(&self, answer: RpcResponse, holder: &str) {
        let err = answer.error.unwrap_or_else(|| {
            panic!(
                "held by {holder}, yet the park answered {:?}",
                answer.result
            )
        });
        assert_eq!(err.code, CODE_CONFLICT, "{err:?}");
        assert!(
            err.message.contains(holder),
            "the refusal must name '{holder}': {}",
            err.message
        );
        let data = err.data.expect("data");
        assert_eq!(data["error"], "park_unload_refused", "{data}");
        assert_eq!(data["rolled_back"], true, "{data}");
        let id = IndexId::new(self.id);
        assert!(self.state.registry.get(&id).is_some(), "still resident");
        assert!(self.watching().await, "still watched");
        let map = crate::core::project_map_io::load(&self.map_path())
            .expect("map readable")
            .expect("map exists");
        assert!(!map.is_parked(self.id), "no parked row is left behind");
    }

    async fn watching(&self) -> bool {
        self.state
            .watcher_manager
            .is_watching(&IndexId::new(self.id))
            .await
    }
}

/// Register, load and watch a main checkout under `id` (ids are per test:
/// the reindex claim slot is process-global, #10307).
async fn fixture(id: &'static str) -> Fixture {
    // #14094: with RUST_LOG set, a run shows the residency-park refusal line.
    if std::env::var_os("RUST_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let (root_guard, root) = super::test_support::allowlisted_index_root("ts-10989-decom-");
    std::fs::create_dir_all(root.join(".git")).expect("a main checkout's .git directory");
    let row = PersistedIndex {
        colocated: true,
        repo_identity: Some(REPO.to_string()),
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
    let req = serde_json::from_value(serde_json::json!({
        "path": "src/a.rs", "content": "fn decommission() -> bool { true }",
    }))
    .expect("IndexFileRequest");
    super::files::index_file_report(&state, id, req)
        .await
        .expect("the write loads the main checkout");
    // #14094: each test names its own holder, so the load's must be gone.
    super::test_support::load_settled(id).await;
    let handle = state.registry.get(&IndexId::new(id)).expect("resident");
    state.watcher_manager.spawn_for_index(&handle).await;
    let router = project_map::register(RpcRouter::new(), &state);
    let router = crate::service::rpc::project::register(router, &state);
    Fixture {
        tmp,
        _root_guard: root_guard,
        root,
        id,
        state,
        router,
    }
}

/// Why: acceptance 1 of #10989 — a main checkout parks for a decommission:
/// unloaded, unwatched, corpus and registration kept. A plain park of the
/// same index is still refused.
/// Test: this test. Fails if the watcher still runs after the park or the
/// corpus is removed.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_decommission_park_unloads_a_main_checkout_stops_its_watcher_and_keeps_its_corpus() {
    let fx = fixture("decom-main-10989").await;
    let id = IndexId::new(fx.id);
    assert!(fx.corpus().exists(), "premise: the fixture wrote a corpus");
    assert!(fx.watching().await, "premise: the main checkout is watched");

    let plain = fx.call(serde_json::json!({ "index_id": fx.id })).await;
    let err = plain
        .error
        .expect("a plain park still refuses a main checkout");
    assert_eq!(err.code, CODE_CONFLICT);
    assert_eq!(err.data.expect("data")["error"], "park_refused");

    let parked = fx.decommissioned().await;
    assert_eq!(parked["parked"], true, "{parked}");
    assert_eq!(parked["reason"], "decommissioned", "{parked}");
    assert_eq!(parked["unloaded"], true, "{parked}");
    assert!(fx.state.registry.get(&id).is_none(), "unloaded");
    assert!(!fx.state.cold_store.contains(&id), "never lazy-loaded");
    assert!(!fx.watching().await, "the watcher stopped");
    assert!(fx.corpus().exists(), "the corpus is kept");
    let rows =
        crate::service::persistence::load_index_registry_at(&fx.tmp.path().join("indexes.toml"))
            .expect("rows");
    assert!(
        rows.iter().any(|e| e.id == fx.id),
        "the registration is kept"
    );
}

/// Why: the unload path stops a watch the index is no longer resident for
/// (#10989), so "parked" always means "unwatched".
/// What: the handle leaves the registry with its watch still running, then a
/// decommission park takes the non-resident branch of `detach_parked`.
/// Test: this test. Fails if `detach_parked` stops the watcher only for a
/// resident index.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_decommission_park_stops_a_watch_left_on_a_non_resident_index() {
    let fx = fixture("decom-cold-10989").await;
    let id = IndexId::new(fx.id);
    assert!(fx.state.registry.unregister(&id), "premise: was resident");
    assert!(
        fx.watching().await,
        "premise: the watch outlived the handle"
    );

    let parked = fx.decommissioned().await;
    assert_eq!(parked["unloaded"], true, "{parked}");
    assert!(!fx.watching().await, "the stale watch stopped");
    assert!(fx.corpus().exists(), "the corpus is kept");
}

/// Why: Fail-Open Check (#10989) — a decommission park whose unload is
/// refused (a reindex runs) must not answer parked while the index stays
/// loaded, and must leave it resolvable so a retry finds it.
/// Test: this test. Fails if the rollback arm in `park_report` is removed.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_decommission_park_whose_unload_is_refused_leaves_the_index_unparked() {
    let fx = fixture("decom-busy-10989").await;
    let id = IndexId::new(fx.id);
    let running = Arc::new(crate::service::reindex::ReindexProgress::new());
    running
        .status
        .store(crate::service::reindex::ReindexStatus::Running);
    fx.state.reindex_progress.insert(id.clone(), running);

    let err = fx
        .call(serde_json::json!({ "index_id": fx.id, "decommission": true }))
        .await
        .error
        .expect("a refused unload fails the decommission park");
    assert_eq!(err.code, CODE_CONFLICT);
    let data = err.data.expect("data");
    assert_eq!(data["error"], "park_unload_refused", "{data}");
    assert_eq!(data["rolled_back"], true, "{data}");
    assert!(fx.state.registry.get(&id).is_some(), "still resident");
    let map = crate::core::project_map_io::load(&fx.map_path())
        .expect("map readable")
        .expect("map exists");
    assert!(!map.is_parked(fx.id), "no parked row is left behind");
    assert_eq!(
        map.pin_for(REPO).map(|p| p.index_id.as_str()),
        Some(fx.id),
        "the dropped pin is restored"
    );
}

/// Why: #10989 HIGH finding — a project started again after a decommission
/// must get its index back: tm unparks it on spawn, and the unpark must
/// reload the index, restart the watcher the park stopped, and leave the
/// project resolvable.
/// Test: this test. Fails if `reindex_after_unpark` does not restart the
/// watcher (the index would stay unwatched until its first query).
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_decommission_park_then_unpark_reloads_the_index_and_restarts_its_watcher() {
    let fx = fixture("decom-unpark-10989").await;
    let id = IndexId::new(fx.id);
    let parked = fx.decommissioned().await;
    assert_eq!(parked["unloaded"], true, "{parked}");
    assert!(
        !fx.watching().await,
        "premise: the park stopped the watcher"
    );

    let unparked = fx
        .call_method(
            project_map::METHOD_PROJECT_UNPARK,
            serde_json::json!({ "index_id": fx.id }),
        )
        .await
        .result
        .expect("the unpark succeeds");

    assert!(fx.watching().await, "the unpark restarted the watcher");
    assert_eq!(unparked["unparked"], true, "{unparked}");
    assert_eq!(unparked["watching"], true, "{unparked}");
    assert!(
        fx.state.registry.get(&id).is_some(),
        "the index is reloaded"
    );
    let map = crate::core::project_map_io::load(&fx.map_path())
        .expect("map readable")
        .expect("map exists");
    assert!(!map.is_parked(fx.id), "the parked row is gone");
    let resolved = fx
        .call_method(
            crate::service::rpc::project::METHOD_PROJECT_RESOLVE,
            serde_json::json!({ "project": REPO }),
        )
        .await
        .result
        .expect("the project resolves again");
    assert_eq!(resolved["index_id"], fx.id, "{resolved}");
    fx.state.watcher_manager.stop_for_index(&id).await;
}

/// Why: #14094 — the watcher's start rescan made a decommission park fail,
/// and no caller asks again.
/// What: the test holds the permit as a rescan does, so nothing depends on
/// timing. The park succeeds, and only after the rescan has ended.
/// Test: this test. Fails if a rescan refuses the park, or if the park does
/// not wait for it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_decommission_park_waits_for_a_rescan_then_unloads_14094() {
    let fx = fixture("decom-rescan-14094").await;
    let id = IndexId::new(fx.id);
    let rescan = fx.hold_permit("rescan").await;
    let ended = AtomicBool::new(false);
    let park = async {
        let parked = fx.decommissioned().await;
        (parked, ended.load(Ordering::SeqCst))
    };
    let end_rescan = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let resident = fx.state.registry.get(&id).is_some();
        ended.store(true, Ordering::SeqCst);
        drop(rescan);
        resident
    };
    let ((parked, ended_first), resident_during) = tokio::join!(park, end_rescan);
    assert!(resident_during, "unloaded while the rescan was writing");
    assert!(ended_first, "the park answered before the rescan ended");
    assert_eq!(parked["unloaded"], true, "{parked}");
    assert!(fx.state.registry.get(&id).is_none(), "unloaded");
    assert!(!fx.watching().await, "the watcher stopped");
    assert!(fx.corpus().exists(), "the corpus is kept");
}

/// Why: #14094 — a refusal always said that a reindex was running.
/// Test: this test. Fails if the message does not name the permit's holder.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_refused_decommission_park_names_the_actual_holder_14094() {
    let fx = fixture("decom-holder-14094").await;
    let _relocate = fx.hold_permit("relocate").await;
    let answer = fx
        .call(serde_json::json!({ "index_id": fx.id, "decommission": true }))
        .await;
    fx.assert_refused_by(answer, "relocate").await;
}

/// Why: #14094 — waiting out a rescan must not wait out, or hide, a reindex or
/// an embed job that starts meanwhile.
/// What: a rescan holds the index throughout; the other job takes its hold
/// 300 ms into the call. The refusal names that job.
/// Test: this test. Fails if the wait looks at the oldest holder only.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_job_that_starts_while_a_park_waits_for_a_rescan_refuses_it_14094() {
    let fx = fixture("decom-midwait-14094").await;
    let id = IndexId::new(fx.id);
    let _rescan = fx.hold_permit("rescan").await;
    for (reason, label) in [
        (HoldReason::Reindex, "reindex for"),
        (HoldReason::Embedding, "embedding for"),
    ] {
        let start_job = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            hold_index(&id, reason)
        };
        let park = fx.call(serde_json::json!({ "index_id": fx.id, "decommission": true }));
        let (answer, _job) = tokio::join!(park, start_job);
        fx.assert_refused_by(answer, label).await;
    }
}

/// Why: #14094 — the watcher can start one rescan after another. The wait
/// must end at its bound, with a refusal that changes nothing.
/// What: each stand-in rescan starts before the last one ends, for as long as
/// the park runs, so the index is never free.
/// Test: this test. Fails if a new rescan restarts the wait: it then hangs
/// until the 20 s ceiling.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn back_to_back_rescans_do_not_extend_the_wait_14094() {
    let fx = fixture("decom-bound-14094").await;
    let id = IndexId::new(fx.id);
    let mut current = vec![hold_for_rescan(&id)];
    let rescans = tokio::spawn(async move {
        // 30 s of rescans: longer than the ceiling below.
        for _ in 0..1_500 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            current.push(hold_for_rescan(&id));
            drop(current.remove(0));
        }
    });
    let wait = Duration::from_millis(400);
    let started = std::time::Instant::now();
    let answer = tokio::time::timeout(
        Duration::from_secs(20),
        fx.park_within(wait, Duration::from_secs(60)),
    )
    .await
    .expect("the wait has an upper bound");
    assert!(started.elapsed() >= wait, "it waited for the rescans");
    fx.assert_refused_by(answer, "rescan").await;
    rescans.abort();
}

/// Why: #14094 — tm gives up on the call after 30 s, so a park must not
/// complete later than that.
/// Test: this test. Fails if a late park still detaches the index.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_park_past_its_detach_deadline_is_refused_14094() {
    let fx = fixture("decom-late-14094").await;
    let answer = fx
        .park_within(Duration::from_secs(20), Duration::ZERO)
        .await;
    fx.assert_refused_by(answer, "took too long").await;
}

/// Why: #14094 — only a decommission park waits; a plain one answers at once.
/// Test: this test. Fails if a park without limits waits for the rescan.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_plain_park_does_not_wait_for_a_rescan_14094() {
    let fx = fixture("decom-plain-14094").await;
    let _rescan = fx.hold_permit("rescan").await;
    let rows =
        crate::service::persistence::load_index_registry_at(&fx.tmp.path().join("indexes.toml"))
            .expect("rows");
    let row = rows.into_iter().find(|e| e.id == fx.id);
    let plain = super::detach_parked(&fx.state, fx.id, row, None);
    let refused = tokio::time::timeout(Duration::from_secs(10), plain)
        .await
        .expect("no wait")
        .expect_err("held by a rescan");
    assert!(
        matches!(refused, ParkRefused::Held(h) if h.is_rescan()),
        "{refused}"
    );
    assert!(fx.watching().await, "still watched");
}
