//! Session warming: what becomes ready, what stays cold, and why (#14194).
//!
//! Why: the feature is judged by what is resident before any search, and by
//! what it must never do: load other indexes, push out a working one, or
//! change a search.
//! What: real corpus-backed indexes and the real restore path, driven through
//! `warm_start_report` as the socket method does. RSS comes from a fixed
//! probe. Tests that arm a process-wide hook or env var are `serial`.
//! Test: this module.

use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use crate::core::corpus::CorpusStore;
use crate::core::indexer::{CodeIndexer, RehydrateScanCounter};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
use crate::core::{embed::MockEmbedder, store::UsearchStore, Embedder};
use crate::service::persistence::{save_index_registry_at, PersistedIndex};
use crate::service::server::index_resolve::{
    resolve_or_load_index, TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use crate::service::server::warm_all::{warm_start_report, warm_status_report, WarmStartRequest};
use trusty_common::machine_tier::MemoryTier;

/// The one source file of a [`Fixture`] index.
const TARGET: &str = "fn warm_target() {}\n";

const LONG_IDLE: Duration = Duration::from_secs(100_000);

fn low_rss() -> Option<u64> {
    Some(1)
}

fn huge_rss() -> Option<u64> {
    Some(u64::MAX)
}

/// An embedder that counts calls and can fail.
struct CountingEmbedder {
    calls: AtomicUsize,
    fail: bool,
}

#[async_trait::async_trait]
impl Embedder for CountingEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            anyhow::bail!("sidecar gone");
        }
        Ok(vec![0.0; 8])
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![0.0; 8]).collect())
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// A daemon state with the switch on, its own registry file, and a tempdir
/// that holds that file and every corpus.
struct Fixture {
    dir: tempfile::TempDir,
    state: Arc<SearchAppState>,
    rows: Vec<PersistedIndex>,
    _roots: Vec<tempfile::TempDir>,
}

impl Fixture {
    async fn new() -> Self {
        let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));
        Self::with_embedder(embedder).await
    }

    async fn with_embedder(embedder: Arc<dyn Embedder>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let toml = dir.path().join("indexes.toml");
        save_index_registry_at(&toml, &[]).expect("seed");
        let mut state = SearchAppState::new(IndexRegistry::new()).with_registry_path(toml);
        state.machine_tier = MemoryTier::XLarge;
        state.install_embedder(embedder).await;
        state.warm.session.set_enabled(true);
        state.warm.set_rss_probe(low_rss);
        Self {
            dir,
            state: Arc::new(state),
            rows: Vec::new(),
            _roots: Vec::new(),
        }
    }

    /// The tier decides the resident cap: `Degraded` is 2.
    async fn small() -> Self {
        let mut fx = Self::new().await;
        Arc::get_mut(&mut fx.state)
            .expect("sole owner")
            .machine_tier = MemoryTier::Degraded;
        fx
    }

    fn save(&mut self, row: PersistedIndex) {
        self.rows.push(row);
        save_index_registry_at(&self.dir.path().join("indexes.toml"), &self.rows).expect("save");
    }

    /// A resident index of `repo` holding one file, with or without vectors.
    ///
    /// #14194: the file is on disk and its hash is stored, as after a reindex.
    /// A search starts the watcher, whose first rescan removes a stored file
    /// that is gone from disk (#14284), so a later search found nothing.
    async fn resident(&mut self, id: &str, repo: Option<&str>, vectors: bool) -> Arc<CorpusStore> {
        let root = self.dir.path().join(id);
        std::fs::create_dir_all(root.join("src")).expect("root");
        std::fs::write(root.join("src/a.rs"), TARGET).expect("source");
        let corpus = Arc::new(CorpusStore::open(&root.join("index.redb")).expect("corpus"));
        let mut indexer = CodeIndexer::new(id, &root);
        if vectors {
            indexer = indexer.with_components(
                Arc::new(MockEmbedder::new(8)),
                Arc::new(UsearchStore::new(8).expect("usearch")),
            );
        }
        indexer.set_corpus_store(Arc::clone(&corpus));
        indexer
            .index_files_batch(&[("src/a.rs".into(), TARGET.into())])
            .await
            .expect("index batch");
        let hash = crate::service::reindex::hash::hash_content(TARGET);
        corpus
            .upsert_file_hashes(&[("src/a.rs", hash.as_str())])
            .expect("hash");
        let mut handle = IndexHandle::bare(
            IndexId::new(id),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            root.clone(),
        );
        handle.skip_vector = !vectors;
        handle.stages.write().await.semantic.status = if vectors {
            StageStatus::Ready
        } else {
            StageStatus::Skipped
        };
        self.state.registry.register(handle);
        self.save(PersistedIndex {
            repo_identity: repo.map(str::to_string),
            skip_vector: !vectors,
            last_queried_unix: Some(1),
            ..PersistedIndex::new(id.to_string(), root)
        });
        corpus
    }

    /// [`Self::resident`], then idle-evicted.
    async fn evicted(&mut self, id: &str, repo: Option<&str>, vectors: bool) -> Arc<CorpusStore> {
        let corpus = self.resident(id, repo, vectors).await;
        let handle = self.handle(id);
        assert!(handle.indexer.read().await.reclaim_memory_now().await > 0);
        corpus
    }

    /// A cold-parked index over an approved root, its corpus file on disk.
    fn parked(&mut self, id: &str) {
        let (guard, root) =
            crate::service::server::test_support::allowlisted_index_root("ts-14194-");
        let store = root.join(".trusty-search");
        std::fs::create_dir_all(&store).expect("storage dir");
        drop(CorpusStore::open(&store.join("index.redb")).expect("corpus"));
        let mut row = PersistedIndex::new(id.to_string(), root);
        row.colocated = true;
        self.state
            .cold_store
            .register_cold_entries(vec![row.clone()]);
        self._roots.push(guard);
        self.save(row);
    }

    fn handle(&self, id: &str) -> Arc<IndexHandle> {
        self.state
            .registry
            .get(&IndexId::new(id))
            .expect("resident")
    }

    fn is_resident(&self, id: &str) -> bool {
        self.state.registry.get(&IndexId::new(id)).is_some()
    }

    async fn is_evicted(&self, id: &str) -> bool {
        self.handle(id).indexer.read().await.corpus_evicted()
    }

    fn ask(&self, ids: &[&str]) -> Value {
        warm_start_report(&self.state, Some(request(ids))).expect("accepted")
    }

    fn row(&self, id: &str) -> Value {
        let status = warm_status_report(&self.state);
        status["session"]["indexes"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|r| r["index_id"] == json!(id))
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Wait until `id`'s row is in `state`; fails after 30 s.
    async fn until(&self, id: &str, state: &str) -> Value {
        for _ in 0..3_000 {
            let row = self.row(id);
            if row["state"] == json!(state) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("'{id}' never became {state}: {}", self.row(id));
    }

    async fn set_idle(&self, id: &str) {
        self.handle(id)
            .indexer
            .write()
            .await
            .backdate_activity_for_test(LONG_IDLE);
    }
}

fn request(ids: &[&str]) -> WarmStartRequest {
    WarmStartRequest {
        index_ids: Some(ids.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    }
}

/// Why: the feature. An evicted index is ready before any search, and only it.
/// What: three evicted indexes, one asked for; the other two stay cold and get
/// no row. The warmed one carries no pin and a fresh idle clock.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_requested_evicted_index_becomes_resident_without_a_search() {
    let mut fx = Fixture::new().await;
    for id in ["mine", "other", "third"] {
        fx.evicted(id, None, true).await;
    }
    fx.set_idle("mine").await;
    let body = fx.ask(&["mine"]);
    assert_eq!(body["queued"], json!(["mine"]), "{body}");

    let row = fx.until("mine", "warmed").await;
    assert!(row["took_ms"].is_u64(), "{row}");
    assert!(!fx.is_evicted("mine").await);
    assert!(fx.is_evicted("other").await && fx.is_evicted("third").await);
    assert_eq!(fx.row("other"), Value::Null);
    let idle = fx.handle("mine").indexer.read().await.idle_duration();
    assert!(idle < Duration::from_secs(60), "stamped as used: {idle:?}");
    assert!(!fx.state.warm.is_pinned("mine"), "no pin after the load");
}

/// Why: a cold-parked index must be restored before any query; the others stay
/// parked.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_requested_parked_index_is_restored_without_a_search() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-mine");
    fx.parked("p14194-other");
    fx.ask(&["p14194-mine"]);
    fx.until("p14194-mine", "warmed").await;
    assert!(fx.is_resident("p14194-mine"));
    assert!(!fx.is_resident("p14194-other"));
    assert!(fx.state.cold_store.contains(&IndexId::new("p14194-other")));
}

/// Why: #14528 — a warm loads at a session start, so like an open it starts no
/// repair; the first real use does.
/// Test: this test. A full load leaves no owed row.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_warm_restore_leaves_the_owed_work_to_the_first_use_14528() {
    let mut fx = Fixture::new().await;
    fx.parked("p14528-warm");
    fx.ask(&["p14528-warm"]);
    fx.until("p14528-warm", "warmed").await;
    let id = IndexId::new("p14528-warm");
    assert!(fx.state.opened_idle.contains_key(&id));
}

/// Why: a worktree index has no vectors; a semantic query on it is served by
/// the first sibling with vectors, so that one is warmed too, and no other.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_vectorless_pin_warms_its_sibling_and_no_third_index() {
    let mut fx = Fixture::new().await;
    fx.evicted("wt", Some("acme/widget"), false).await;
    fx.evicted("base-a", Some("acme/widget"), true).await;
    fx.evicted("base-b", Some("acme/widget"), true).await;
    fx.evicted("aaa-foreign", Some("acme/other"), true).await;
    fx.ask(&["wt"]);
    fx.until("wt", "warmed").await;
    fx.until("base-a", "warmed").await;
    assert!(!fx.is_evicted("base-a").await);
    assert!(fx.is_evicted("base-b").await);
    assert!(fx.is_evicted("aaa-foreign").await);
}

/// Why: finding the sibling can wait on its lock (a reindex holds it); the
/// session's own index must be ready regardless.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_busy_sibling_does_not_hold_up_the_pin() {
    let mut fx = Fixture::new().await;
    fx.evicted("wt-busy", Some("acme/widget"), false).await;
    fx.evicted("base-busy", Some("acme/widget"), true).await;
    let base = fx.handle("base-busy");
    let held = base.indexer.write().await;
    fx.ask(&["wt-busy"]);
    fx.until("wt-busy", "warmed").await;
    assert_eq!(fx.row("base-busy"), Value::Null, "still being looked up");
    drop(held);
    fx.until("base-busy", "warmed").await;
}

/// Why: a pin that has vectors answers semantic queries itself.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_pin_with_vectors_warms_no_sibling() {
    let mut fx = Fixture::new().await;
    fx.evicted("pin", Some("acme/widget"), true).await;
    fx.evicted("sibling", Some("acme/widget"), true).await;
    fx.ask(&["pin"]);
    fx.until("pin", "warmed").await;
    assert!(fx.is_evicted("sibling").await);
    assert_eq!(fx.row("sibling"), Value::Null);
}

/// Why: the warm-everything job drops a second request's scope; this must not.
/// What: the first id stalls on a held lock while the second request warms.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_second_request_adds_its_ids() {
    let mut fx = Fixture::new().await;
    fx.evicted("first", None, true).await;
    fx.evicted("second", None, true).await;
    let first = fx.handle("first");
    let held = first.indexer.write().await;
    fx.ask(&["first"]);
    fx.until("first", "loading").await;
    let body = fx.ask(&["second", "first"]);
    assert_eq!(body["queued"], json!(["second"]), "{body}");
    assert_eq!(body["joined"], json!(["first"]), "{body}");
    fx.until("second", "warmed").await;
    assert_eq!(fx.row("first")["state"], json!("loading"));
    drop(held);
    fx.until("first", "warmed").await;
}

/// Why: several sessions of one project ask for the same id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn ten_requests_for_one_id_do_one_rehydrate() {
    let mut fx = Fixture::new().await;
    fx.evicted("shared", None, true).await;
    let handle = fx.handle("shared");
    let scans = RehydrateScanCounter::arm(&*handle.indexer.read().await);
    for _ in 0..10 {
        fx.ask(&["shared"]);
    }
    fx.until("shared", "warmed").await;
    // One more after it is warm: a refresh, not a reload.
    fx.ask(&["shared"]);
    fx.until("shared", "warmed").await;
    assert_eq!(scans.count(), 1);
}

/// Why: a burst of sessions must not load more than two indexes at once.
/// What: three requests whose loads all stall on held locks.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn at_most_two_indexes_load_at_once() {
    let mut fx = Fixture::new().await;
    let ids = ["one", "two", "three"];
    for id in ids {
        fx.evicted(id, None, true).await;
    }
    let handles: Vec<_> = ids.iter().map(|id| fx.handle(id)).collect();
    let mut locks = Vec::new();
    for h in &handles {
        locks.push(h.indexer.write().await);
    }
    for id in ids {
        fx.ask(&[id]);
    }
    let count = |state: &str| ids.iter().filter(|id| fx.row(id)["state"] == state).count();
    for _ in 0..500 {
        if count("loading") == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!((count("loading"), count("queued")), (2, 1));
    drop(locks);
    for id in ids {
        fx.until(id, "warmed").await;
    }
}

/// Why: the ceiling is checked before each index; at it, nothing is loaded.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn the_memory_ceiling_skips_and_loads_nothing() {
    assert!(super::super::session_warm_run::check_memory(Some(5), None).is_err());
    assert!(super::super::session_warm_run::check_memory(None, None).is_ok());
    let mut fx = Fixture::new().await;
    fx.evicted("hot", None, true).await;
    // SAFETY: `serial` keeps every env-var mutator in this crate apart.
    unsafe { std::env::set_var("TRUSTY_WARM_ALL_MAX_RSS_MB", "8000") };
    fx.state.warm.set_rss_probe(huge_rss);
    fx.ask(&["hot"]);
    let row = fx.until("hot", "skipped").await;
    unsafe { std::env::remove_var("TRUSTY_WARM_ALL_MAX_RSS_MB") };
    assert!(row["reason"].as_str().is_some_and(|r| r.contains("memory")));
    assert!(fx.is_evicted("hot").await);
}

/// Why: a warm must never push out an index that is still in use.
/// What: cap 2, two recently used residents; the parked id is skipped, stays
/// parked, and both residents stay.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_cap_full_of_active_indexes_skips_and_parks_nothing() {
    let mut fx = Fixture::small().await;
    fx.resident("busy-a", None, true).await;
    fx.resident("busy-b", None, true).await;
    fx.parked("p14194-late");
    fx.ask(&["p14194-late"]);
    let row = fx.until("p14194-late", "skipped").await;
    assert!(
        row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("no room")),
        "{row}"
    );
    assert!(!fx.is_resident("p14194-late"));
    assert!(fx.is_resident("busy-a") && fx.is_resident("busy-b"));
}

/// Why: an index past its idle window may give way, so a full cap alone does
/// not switch the feature off.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_cap_with_an_idle_index_admits_the_warm() {
    let mut fx = Fixture::small().await;
    fx.resident("idle-a", None, true).await;
    fx.resident("idle-b", None, true).await;
    fx.set_idle("idle-a").await;
    fx.set_idle("idle-b").await;
    fx.parked("p14194-room");
    fx.ask(&["p14194-room"]);
    fx.until("p14194-room", "warmed").await;
    assert!(fx.is_resident("p14194-room"));
}

/// Why: there is no long pin: after its idle window a warmed index goes like
/// any other, and at the next tick it does not.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_warmed_index_is_evicted_after_its_idle_window() {
    use crate::service::server::tickers::run_idle_eviction_tick;
    let mut fx = Fixture::new().await;
    fx.evicted("mine-idle", None, true).await;
    fx.set_idle("mine-idle").await;
    fx.ask(&["mine-idle"]);
    fx.until("mine-idle", "warmed").await;
    run_idle_eviction_tick(&fx.state, 300).await;
    assert!(!fx.is_evicted("mine-idle").await, "survives the next tick");
    fx.set_idle("mine-idle").await;
    run_idle_eviction_tick(&fx.state, 300).await;
    assert!(fx.is_evicted("mine-idle").await, "evicted once idle");
}

/// Why: one bad id reports itself and does not stop the other.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn unknown_and_failed_ids_say_why_and_do_not_stop_the_other() {
    let mut fx = Fixture::new().await;
    fx.evicted("good", None, true).await;
    fx.parked("p14194-broken");
    fx.state
        .cold_store
        .mark_failed(&IndexId::new("p14194-broken"));
    fx.ask(&["nobody", "good"]);
    fx.ask(&["p14194-broken"]);
    fx.until("good", "warmed").await;
    let unknown = fx.until("nobody", "skipped").await;
    assert!(unknown["reason"].is_string(), "{unknown}");
    let broken = fx.until("p14194-broken", "failed").await;
    assert_eq!(broken["reason"], json!("index_restore_failed"));
    assert!(!fx.is_resident("nobody"), "nothing is created");
}

/// Why: a rehydrate that cannot read its corpus must not read as warmed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_unreadable_corpus_is_a_failed_row() {
    const CHUNKS_TABLE: redb::TableDefinition<'static, &str, &[u8]> =
        redb::TableDefinition::new("chunks");
    let mut fx = Fixture::new().await;
    let corpus = fx.evicted("torn", None, true).await;
    let txn = corpus.db().begin_write().expect("begin write");
    assert!(txn.delete_table(CHUNKS_TABLE).expect("drop chunks"));
    txn.commit().expect("commit");
    fx.ask(&["torn"]);
    let row = fx.until("torn", "failed").await;
    assert!(
        row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("rehydrate failed")),
        "{row}"
    );
}

/// Why: a deliberate park is the operator's; a session start must not undo it.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_deliberately_parked_index_stays_parked() {
    use crate::core::project_map::{ParkReason, ParkedIndex, ProjectMap};
    let mut fx = Fixture::new().await;
    fx.parked("p14194-shelved");
    let mut map = ProjectMap::default();
    map.park(ParkedIndex {
        index_id: "p14194-shelved".into(),
        key: "acme/widget".into(),
        root_path: fx.rows[0].root_path.clone(),
        reason: ParkReason::Operator,
        parked_unix: 1,
    });
    let path = crate::core::project_map_io::map_path_beside(&fx.dir.path().join("indexes.toml"));
    std::fs::write(&path, toml::to_string(&map).expect("toml")).expect("write map");
    fx.ask(&["p14194-shelved"]);
    let row = fx.until("p14194-shelved", "skipped").await;
    assert_eq!(row["reason"], json!("index_parked"), "{row}");
    assert!(!fx.is_resident("p14194-shelved"));
}

/// Disarms the slow-restore hook and its deadline, even on panic.
struct SlowRestore;

impl SlowRestore {
    fn arm(id: &str, delay: Duration) -> Self {
        // SAFETY: `serial` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var("TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS", "1") };
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), delay));
        TEST_DETACHED_RESTORE_STARTS.store(0, Ordering::SeqCst);
        Self
    }
}

impl Drop for SlowRestore {
    fn drop(&mut self) {
        // SAFETY: as in `arm`.
        unsafe { std::env::remove_var("TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS") };
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Why: a restore past the wait is slow, not broken, and a search meanwhile
/// gets today's retryable answer.
/// What: 3 s restore under a 1 s deadline; the row says `loading` with the
/// reason, a resolve answers `index_loading`, one restore runs, then `warmed`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_slow_restore_is_loading_then_warmed() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-slow");
    let _armed = SlowRestore::arm("p14194-slow", Duration::from_secs(4));
    fx.ask(&["p14194-slow"]);
    let mut row = Value::Null;
    for _ in 0..400 {
        row = fx.row("p14194-slow");
        assert_ne!(row["state"], json!("failed"), "{row}");
        if row["reason"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(row["state"], json!("loading"), "{row}");
    let id = IndexId::new("p14194-slow");
    let Err((_, body)) = resolve_or_load_index(&fx.state, &id).await else {
        panic!("the restore cannot be done yet");
    };
    assert_eq!(body["error"], json!("index_loading"));
    let done = fx.until("p14194-slow", "warmed").await;
    assert!(
        done["took_ms"].as_u64().is_some_and(|ms| ms >= 3_000),
        "{done}"
    );
    assert_eq!(TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst), 1);
}

/// Why: a load past the bound is still a load, so it keeps its slot and is not
/// a failure.
/// What: two loads stall past a 1 s bound; a third id stays queued until one
/// of them has really ended.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_load_past_the_bound_keeps_its_slot() {
    let mut fx = Fixture::new().await;
    for id in ["stuck-a", "stuck-b", "third"] {
        fx.evicted(id, None, true).await;
    }
    // SAFETY: `serial` keeps every env-var mutator in this crate apart.
    unsafe { std::env::set_var("TRUSTY_WARM_ALL_INDEX_TIMEOUT_SECS", "1") };
    let (a, b) = (fx.handle("stuck-a"), fx.handle("stuck-b"));
    let (held_a, held_b) = (a.indexer.write().await, b.indexer.write().await);
    fx.ask(&["stuck-a", "stuck-b"]);
    fx.until("stuck-a", "loading").await;
    fx.until("stuck-b", "loading").await;
    fx.ask(&["third"]);
    for _ in 0..500 {
        if fx.row("stuck-a")["reason"].is_string() && fx.row("stuck-b")["reason"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    unsafe { std::env::remove_var("TRUSTY_WARM_ALL_INDEX_TIMEOUT_SECS") };
    let row = fx.row("stuck-a");
    assert_eq!(row["state"], json!("loading"), "{row}");
    assert!(row["reason"].is_string(), "{row}");
    assert_eq!(fx.row("third")["state"], json!("queued"));
    assert_eq!(fx.ask(&["stuck-a"])["joined"], json!(["stuck-a"]));
    drop((held_a, held_b));
    for id in ["stuck-a", "stuck-b", "third"] {
        fx.until(id, "warmed").await;
    }
}

/// Why: a volume not mounted at session start must not cost a later search its
/// index (#14194 review).
/// What: the root is absent, then an empty mount point; each warm fails and
/// writes nothing there. With the root back, the load works at once.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_warm_that_cannot_restore_leaves_a_later_search_its_try() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-volume");
    let id = IndexId::new("p14194-volume");
    let root = fx.rows[0].root_path.clone();
    let away = root.with_extension("away");
    std::fs::rename(&root, &away).expect("unmount");
    fx.ask(&["p14194-volume"]);
    fx.until("p14194-volume", "failed").await;
    assert!(!fx.state.cold_store.is_failed(&id));
    assert!(!root.exists(), "the missing root is not created");

    std::fs::create_dir(&root).expect("empty mount point");
    fx.ask(&["p14194-volume"]);
    fx.until("p14194-volume", "failed").await;
    let left = std::fs::read_dir(&root).expect("list").count();
    assert_eq!(left, 0, "nothing is created under the mount point");
    assert!(!fx.is_resident("p14194-volume"));

    std::fs::remove_dir(&root).expect("clear");
    std::fs::rename(&away, &root).expect("mount");
    let query = serde_json::from_value(json!({ "text": "anything" })).expect("query");
    crate::service::server::search::search_report(&fx.state, "p14194-volume", query)
        .await
        .expect("the search loads the index");
    assert!(fx.is_resident("p14194-volume"));
}

/// Why: the restore marks an id failed itself when its corpus does not open;
/// that must not outlive a warm either.
/// What: a directory stands where the corpus file belongs, then the file is
/// back and a search loads the index.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_broken_corpus_during_a_warm_is_not_latched() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-broken");
    let id = IndexId::new("p14194-broken");
    let redb = fx.rows[0].root_path.join(".trusty-search/index.redb");
    let good = redb.with_extension("good");
    std::fs::rename(&redb, &good).expect("set aside");
    std::fs::create_dir(&redb).expect("not a file");
    fx.ask(&["p14194-broken"]);
    fx.until("p14194-broken", "failed").await;
    assert!(fx.state.cold_store.contains(&id) && !fx.state.cold_store.is_failed(&id));

    std::fs::remove_dir(&redb).expect("clear");
    std::fs::rename(&good, &redb).expect("put back");
    let query = serde_json::from_value(json!({ "text": "anything" })).expect("query");
    crate::service::server::search::search_report(&fx.state, "p14194-broken", query)
        .await
        .expect("the search loads the index");
}

/// Why: opening a damaged corpus moves it aside (#4227). Without the failed
/// mark the next search would create an empty corpus and call it healthy.
/// What: the file holds garbage; after the warm a search is refused, as it is
/// without warming, and no new corpus file appears.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_damaged_corpus_found_by_a_warm_is_refused_not_emptied() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-damaged");
    let redb = fx.rows[0].root_path.join(".trusty-search/index.redb");
    std::fs::write(&redb, vec![7u8; 8192]).expect("damage");
    fx.ask(&["p14194-damaged"]);
    fx.until("p14194-damaged", "failed").await;
    let query = serde_json::from_value(json!({ "text": "anything" })).expect("query");
    let answer =
        crate::service::server::search::search_report(&fx.state, "p14194-damaged", query).await;
    assert!(answer.is_err(), "a damaged index must not answer");
    assert!(!redb.exists());
}

/// Why: loading an index that may be parked on purpose is worse than a slow
/// first search.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_unreadable_project_map_skips_the_warm() {
    let mut fx = Fixture::new().await;
    fx.parked("p14194-unsure");
    fx.evicted("hot", None, true).await;
    let path = crate::core::project_map_io::map_path_beside(&fx.dir.path().join("indexes.toml"));
    std::fs::write(&path, "not = [ toml").expect("write map");
    fx.ask(&["p14194-unsure", "hot"]);
    for id in ["p14194-unsure", "hot"] {
        let row = fx.until(id, "skipped").await;
        assert!(
            row["reason"]
                .as_str()
                .is_some_and(|r| r.contains("project map")),
            "{row}"
        );
    }
    assert!(!fx.is_resident("p14194-unsure"));
    assert!(fx.is_evicted("hot").await);
}

/// Why: over the cap, making a long-idle index the newest one displaces an
/// index in use at the next sweep, although nothing new was loaded.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_idle_resident_index_over_the_cap_is_not_warmed() {
    let mut fx = Fixture::small().await;
    fx.evicted("old", None, true).await;
    fx.resident("busy-a", None, true).await;
    fx.resident("busy-b", None, true).await;
    fx.set_idle("old").await;
    fx.ask(&["old"]);
    let row = fx.until("old", "skipped").await;
    assert!(
        row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("no room")),
        "{row}"
    );
    assert!(fx.is_evicted("old").await);
}

/// The real residency sweep over `fx`'s own registry file.
struct Sweep;

impl Sweep {
    /// Points the data dir the sweep reads at a copy of `fx`'s registry.
    fn over(fx: &Fixture) -> Self {
        // SAFETY: `serial` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var("TRUSTY_DATA_DIR", fx.dir.path().join("data")) };
        let path = crate::service::persistence::indexes_toml_path().expect("path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("data dir");
        save_index_registry_at(&path, &fx.rows).expect("seed");
        Self
    }

    async fn run(&self, fx: &Fixture) {
        crate::service::server::residency_sweep::run_residency_sweep_tick(&fx.state).await;
    }
}

impl Drop for Sweep {
    fn drop(&mut self) {
        // SAFETY: as in `over`.
        unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
    }
}

/// Two residents under a cap of 2: `guess`, long idle, and `busy`, in use but
/// queried longest ago. A third in use, `new`, comes later and exceeds the cap.
async fn guess_and_busy() -> Fixture {
    let mut fx = Fixture::small().await;
    fx.evicted("guess", None, true).await;
    fx.resident("busy", None, true).await;
    fx.set_idle("guess").await;
    fx.rows[0].last_queried_unix = Some(50);
    fx.rows[1].last_queried_unix = Some(10);
    fx
}

async fn add_new(fx: &mut Fixture) {
    fx.resident("new", None, true).await;
    fx.rows[2].last_queried_unix = Some(20);
}

/// Why: the case of the review: the warm made its index the newest, and the
/// next sweep parked one in use.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_sweep_parks_the_unused_warmed_index_before_one_in_use() {
    let mut fx = guess_and_busy().await;
    fx.ask(&["guess"]);
    fx.until("guess", "warmed").await;
    add_new(&mut fx).await;
    let sweep = Sweep::over(&fx);
    sweep.run(&fx).await;
    assert!(fx.is_resident("busy") && fx.is_resident("new"));
    assert!(!fx.is_resident("guess"), "the guess gives way");
}

/// Why: a loading index cannot be parked, so the sweep waits rather than take
/// one in use.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_sweep_spares_an_index_in_use_while_a_warm_loads() {
    let mut fx = guess_and_busy().await;
    let guess = fx.handle("guess");
    let held = guess.indexer.write().await;
    // A held lock reads as "in use"; the row is what the sweep must honour.
    fx.ask(&["guess"]);
    fx.until("guess", "loading").await;
    add_new(&mut fx).await;
    let sweep = Sweep::over(&fx);
    sweep.run(&fx).await;
    for id in ["guess", "busy", "new"] {
        assert!(fx.is_resident(id), "{id}");
    }
    sweep.run(&fx).await;
    assert!(!fx.is_resident("busy"), "a load defers one sweep, not two");
    drop(held);
    fx.until("guess", "warmed").await;
}

/// Why: the memory limit wins over warming. An index tm pins cannot be parked,
/// so without a bound its warm would hold the count over the cap for good.
/// What: `guess` is in the active set, warmed and never searched, beside two
/// in use. One sweep spares both; the next returns to the cap. A new warm
/// defers once more.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_warm_defers_the_sweep_only_once() {
    let mut fx = guess_and_busy().await;
    let mut project = trusty_common::residency::ActiveProject::default();
    project.index_ids = ["guess".to_string()].into_iter().collect();
    let mut set = trusty_common::residency::ActiveProjectSet::default();
    set.projects = vec![project];
    let registered = crate::service::server::residency_pins::registered_in(&fx.state);
    let now = std::time::Instant::now();
    fx.state.residency_pins.observe(set, now, &registered);
    drop(registered);

    fx.ask(&["guess"]);
    fx.until("guess", "warmed").await;
    add_new(&mut fx).await;
    let sweep = Sweep::over(&fx);
    sweep.run(&fx).await;
    assert_eq!(fx.state.registry.list().len(), 3, "over the cap once");
    sweep.run(&fx).await;
    assert_eq!(fx.state.registry.list().len(), 2, "back at the cap");
    assert!(fx.is_resident("guess") && fx.is_resident("new"));

    fx.resident("late", None, true).await;
    let sweep = Sweep::over(&fx);
    fx.ask(&["guess"]);
    fx.until("guess", "warmed").await;
    sweep.run(&fx).await;
    assert_eq!(fx.state.registry.list().len(), 3, "a new warm counts anew");
    sweep.run(&fx).await;
    assert_eq!(fx.state.registry.list().len(), 2);
}

/// Why: once searched, a warmed index is an index in use like any other, so
/// the sweep picks by recency as it does today.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_searched_warmed_index_ranks_like_any_other() {
    let mut fx = guess_and_busy().await;
    fx.ask(&["guess"]);
    fx.until("guess", "warmed").await;
    add_new(&mut fx).await;
    let sweep = Sweep::over(&fx);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let query = serde_json::from_value(json!({ "text": "warm_target" })).expect("query");
    crate::service::server::search::search_report(&fx.state, "guess", query)
        .await
        .expect("search");
    sweep.run(&fx).await;
    assert!(fx.is_resident("guess") && fx.is_resident("new"));
    assert!(
        !fx.is_resident("busy"),
        "today's rule: the oldest query goes"
    );
}

/// Why: the sidecar start is shared, so a burst pays for one embed; a later
/// burst does it again, because the sidecar may have stopped since.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn the_embedder_starts_once_per_burst() {
    let embedder = Arc::new(CountingEmbedder {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let mut fx = Fixture::with_embedder(embedder.clone()).await;
    fx.evicted("burst-a", None, true).await;
    fx.evicted("burst-b", None, true).await;
    let a = fx.handle("burst-a");
    let held = a.indexer.write().await;
    fx.ask(&["burst-a", "burst-b"]);
    fx.until("burst-b", "warmed").await;
    drop(held);
    fx.until("burst-a", "warmed").await;
    settle(&fx).await;
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
    fx.ask(&["burst-a"]);
    for _ in 0..500 {
        if embedder.calls.load(Ordering::SeqCst) == 2 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("a new burst starts the embedder again");
}

/// Wait until the status reports an embed outcome.
async fn settle(fx: &Fixture) {
    for _ in 0..500 {
        if warm_status_report(&fx.state)["session"]["embedder"].is_object() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the embed never reported");
}

/// Why: a dead embedder costs the semantic lane only; the index is ready.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_failing_embedder_leaves_the_index_warmed() {
    let mut fx = Fixture::with_embedder(Arc::new(CountingEmbedder {
        calls: AtomicUsize::new(0),
        fail: true,
    }))
    .await;
    fx.evicted("mine-embed", None, true).await;
    fx.ask(&["mine-embed"]);
    fx.until("mine-embed", "warmed").await;
    settle(&fx).await;
    let embedder = warm_status_report(&fx.state)["session"]["embedder"].clone();
    assert_eq!(embedder["state"], json!("failed"), "{embedder}");
    assert!(embedder["error"]
        .as_str()
        .is_some_and(|e| e.contains("sidecar gone")));
}

/// Why: a search must not depend on warming.
/// What: the same query on an evicted index with no warm, with a warm started
/// just before it, and after a skipped warm; the results are equal, and the
/// mid-warm search shares the warm's one corpus scan. #14194: the word index of
/// the new corpus is ready before the first search, and no reply is degraded.
/// `a_search_before_the_word_index_is_built_says_so` covers a search before.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_search_answers_the_same_with_during_and_without_warming() {
    let mut fx = Fixture::new().await;
    fx.evicted("q", None, false).await;
    word_index_built(&fx, "q").await;
    let search = || async {
        let query = serde_json::from_value(json!({ "text": "warm_target" })).expect("query");
        let body = crate::service::server::search::search_report(&fx.state, "q", query)
            .await
            .expect("search");
        let results = body["results"].clone();
        assert!(results.as_array().is_some_and(|r| !r.is_empty()), "{body}");
        assert_eq!(body["meta"]["bm25_lane_degraded"], json!(false), "{body}");
        results
    };
    let evict = || async {
        assert!(
            fx.handle("q")
                .indexer
                .read()
                .await
                .reclaim_memory_now()
                .await
                > 0
        );
    };
    let plain = search().await;

    evict().await;
    let handle = fx.handle("q");
    let scans = RehydrateScanCounter::arm(&*handle.indexer.read().await);
    fx.ask(&["q"]);
    assert_eq!(search().await, plain, "during a warm");
    fx.until("q", "warmed").await;
    assert_eq!(scans.count(), 1, "one scan for both");

    evict().await;
    fx.state
        .warm
        .session
        .finish("q", SessionWarmState::Failed, None);
    assert_eq!(search().await, plain, "after a warm that did nothing");
}

/// Wait until the Tantivy files of `id` are built; at once with `memory`.
async fn word_index_built(fx: &Fixture, id: &str) {
    let lane = fx.handle(id).indexer.read().await.lexical_lane().cloned();
    if let Some(lane) = lane {
        lane.settled().await.expect("the word files are built");
    }
}

/// Why (#14194): a new corpus has no word files, and no search waits until they
/// are built. The test above compared such a search with a later one and saw
/// `fallback:ripgrep` against `bm25`.
/// What: the first build waits in its queue. A search then finds the chunk
/// through the content scan and says that the word lane gave no answer. After
/// the build it is a word hit, the reply is not degraded, and two searches
/// answer the same.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_search_before_the_word_index_is_built_says_so() {
    use crate::core::lexical::{hold_rebuilds, TANTIVY_IDS};
    let _data = crate::service::server::tests_components::IsolatedDataDir::new();
    let id = "p14194-unbuilt";
    TANTIVY_IDS.lock().expect("ids").push(id.to_string());
    let queue = tokio::task::spawn_blocking(hold_rebuilds)
        .await
        .expect("hold the queue");
    let mut fx = Fixture::new().await;
    fx.evicted(id, None, false).await;
    let search = || async {
        let query = serde_json::from_value(json!({ "text": "warm_target" })).expect("query");
        crate::service::server::search::search_report(&fx.state, id, query)
            .await
            .expect("search")
    };

    let early = search().await;
    assert_eq!(early["meta"]["bm25_lane_degraded"], json!(true), "{early}");
    let hit = &early["results"][0];
    assert_eq!(hit["match_reason"], json!("fallback:ripgrep"), "{early}");

    drop(queue);
    word_index_built(&fx, id).await;
    let built = search().await;
    assert_eq!(built["meta"]["bm25_lane_degraded"], json!(false), "{built}");
    assert_eq!(built["results"][0]["match_reason"], json!("bm25"));
    assert_eq!(built["results"][0]["id"], hit["id"], "the same chunk");
    assert_eq!(search().await["results"], built["results"]);
}

/// Why (#14194): the comparison test above once got `[]` with
/// `bm25_lane_degraded: false`. Its file was in the index but not on disk, so
/// the rescan that the first search starts removed it before the next search.
/// The empty reply was right. The missing file is enough for the failure: the
/// test failed 10 of 10 times alone, where no other test can leave a delay.
/// What: a rescan leaves the fixture's file alone, and the same search answers
/// after an eviction. With the file deleted a rescan empties the index; the
/// reply is then empty and does not claim a missing word lane.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_rescan_removes_the_file_of_a_search_only_when_it_left_the_disk() {
    let mut fx = Fixture::new().await;
    let corpus = fx.evicted("rescanned", None, false).await;
    let handle = fx.handle("rescanned");
    let rescan = || async {
        let root = handle.root_path.canonicalize().expect("root");
        crate::service::watch_rescan::reconcile_after_rescan(
            &handle.id,
            &root,
            &handle.root_path,
            &handle.indexer,
            &crate::service::indexed_files::IndexedFiles::new(),
        )
        .await
        .expect("rescan")
    };

    // Asked at the indexer, so no watcher starts and takes part.
    let stats = rescan().await;
    assert_eq!((stats.files_removed, stats.files_unchanged), (0, 1));
    assert!(corpus.chunk_count().expect("count") > 0);
    {
        let indexer = handle.indexer.read().await;
        if let Some(lane) = indexer.lexical_lane() {
            lane.settled().await.expect("the word files are built");
        }
        let query = crate::core::indexer::SearchQuery {
            text: "warm_target".to_string(),
            ..Default::default()
        };
        let found = indexer.search_with_outcome(&query).await.expect("search");
        assert!(!found.results.is_empty(), "the file is still found");
    }

    std::fs::remove_file(handle.root_path.join("src/a.rs")).expect("delete");
    assert_eq!(rescan().await.files_removed, 1);
    assert_eq!(corpus.chunk_count().expect("count"), 0);
    let query = serde_json::from_value(json!({ "text": "warm_target" })).expect("query");
    let body = crate::service::server::search::search_report(&fx.state, "rescanned", query)
        .await
        .expect("search");
    assert_eq!(body["results"], json!([]), "{body}");
    assert_eq!(body["meta"]["bm25_lane_degraded"], json!(false), "{body}");
}

/// Why: the default is off, and off must load nothing.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn the_switch_off_queues_nothing() {
    let mut fx = Fixture::new().await;
    fx.evicted("mine-off", None, true).await;
    fx.state.warm.session.set_enabled(false);
    let body = fx.ask(&["mine-off"]);
    assert_eq!(body["session_warm"], json!("off"), "{body}");
    assert_eq!(body["queued"], json!([]));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fx.is_evicted("mine-off").await);
    let status = warm_status_report(&fx.state);
    assert_eq!(status["session"]["session_warm"], json!("off"));
    assert_eq!(status["session"]["indexes"], json!([]));
}

/// Why: a mistyped switch must stop the daemon, not pick an arm.
/// Test: this test.
#[test]
// #14194: every test of a registry-reaching file joins the unnamed group.
#[serial_test::parallel]
fn the_switch_accepts_only_off_and_on() {
    let parse = |v: Option<&str>| parse_switch(v.map(std::ffi::OsStr::new));
    assert_eq!(parse(None), Ok(false));
    assert_eq!(parse(Some("off")), Ok(false));
    assert_eq!(parse(Some("on")), Ok(true));
    for bad in ["", "1", "true", "ON", "on "] {
        let why = parse(Some(bad)).expect_err(bad);
        assert!(why.contains("TRUSTY_SESSION_WARM"), "{why}");
    }
}

/// Why: an empty list must never become the warm-everything form.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_list_is_validated_before_anything_runs() {
    let fx = Fixture::new().await;
    let windowed = WarmStartRequest {
        window_secs: Some(60),
        ..request(&["a"])
    };
    for bad in [
        request(&[]),
        request(&["a", "b", "c"]),
        request(&[" "]),
        windowed,
    ] {
        let (code, body) = warm_start_report(&fx.state, Some(bad)).expect_err("refused");
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["max_index_ids"], json!(MAX_SESSION_WARM_IDS));
    }
    let status = warm_status_report(&fx.state);
    assert_eq!(status["session"]["indexes"], json!([]));
    assert_eq!(status["run"], Value::Null, "no warm-all run started");
    assert_eq!(fx.ask(&["a", "a"])["queued"], json!(["a"]), "repeats fold");
}

/// Why: the trial reads outcome, reason and time per id from one status call.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn the_status_names_each_outcome_with_its_reason_and_time() {
    let warm = SessionWarm::default();
    for id in ["done", "skip", "wait"] {
        assert!(warm.enqueue(id));
    }
    warm.loading("done", None);
    tokio::time::advance(Duration::from_millis(1_500)).await;
    warm.finish("done", SessionWarmState::Warmed, None);
    warm.finish("skip", SessionWarmState::Skipped, Some("memory".into()));
    let rows = warm.status()["indexes"].clone();
    assert_eq!(rows[0]["state"], json!("warmed"));
    assert_eq!(rows[0]["took_ms"], json!(1_500));
    assert_eq!(rows[1]["state"], json!("skipped"));
    assert_eq!(rows[1]["reason"], json!("memory"));
    assert_eq!(rows[1]["took_ms"], Value::Null, "never loaded");
    assert_eq!(rows[2]["state"], json!("queued"));
}
