//! #12819 — a corpus open that outlasts its timeout must give the index back
//! once the open returns, with no restart, and a refused reopen must not
//! re-run the whole restore on every query.
//!
//! Why: after a SIGTERM stop left the 4.29 GB `trusty-tools` corpus unclosed,
//! its reopen ran past the 30 s open timeout. The timeout latched the path and
//! every later query ran a full restore (HNSW load, generation bump, three log
//! lines) only to be refused again: 168 refusal lines in six minutes, and the
//! index answered `503 index_loading` until a restart.
//! What: drives `resolve_or_load_index` against a colocated corpus on disk,
//! with `open_guard::TEST_OPEN_DELAY` making one open outlast a 1 s timeout.
//! Test: this file.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use super::index_resolve::{
    resolve_or_load_index, TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use super::state::SearchAppState;
use crate::core::corpus::open_guard::TEST_OPEN_DELAY;
use crate::core::corpus::test_support::{sample_chunk, write_unclean_corpus};
use crate::core::corpus::{open_serialized, CorpusOpenFailure, CorpusStore};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::{corpus_redb_path_for_entry, PersistedIndex};

const ENV_VARS: [&str; 2] = [
    "TRUSTY_CORPUS_OPEN_TIMEOUT_SECS",
    "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS",
];

/// Sets both timeouts to 1 s and disarms every hook again, even on panic.
struct Hooks;

impl Hooks {
    fn arm(open_fragment: &str, open_delay: Duration, restore_id: &str) -> Self {
        for var in ENV_VARS {
            // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
            unsafe { std::env::set_var(var, "1") };
        }
        *TEST_OPEN_DELAY.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((open_fragment.to_string(), open_delay));
        // A zero delay only counts the restores that start.
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((restore_id.to_string(), Duration::ZERO));
        TEST_DETACHED_RESTORE_STARTS.store(0, Ordering::SeqCst);
        Self
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        for var in ENV_VARS {
            // SAFETY: as in `arm`.
            unsafe { std::env::remove_var(var) };
        }
        *TEST_OPEN_DELAY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

async fn mock_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// A colocated cold entry under a fresh allowlisted root, its redb path, and
/// the root's directory name (unique per test, used as the hook fragment).
fn cold_entry(
    state: &SearchAppState,
    prefix: &str,
    id: &str,
) -> (
    tempfile::TempDir,
    PersistedIndex,
    std::path::PathBuf,
    String,
) {
    let (dir, root) = super::test_support::allowlisted_index_root(prefix);
    let fragment = root
        .file_name()
        .and_then(|n| n.to_str())
        .expect("tempdir name")
        .to_string();
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    let redb = corpus_redb_path_for_entry(&entry).expect("redb path");
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    (dir, entry, redb, fragment)
}

/// The `error` field of a refusal, or `"ok"` for a resolved handle.
async fn verdict(state: &Arc<SearchAppState>, id: &IndexId) -> String {
    match resolve_or_load_index(state, id).await {
        Ok(_) => "ok".to_string(),
        Err((_status, body)) => {
            assert_eq!(body["retryable"], true, "must stay retryable: {}", body.0);
            body["error"].as_str().unwrap_or("<none>").to_string()
        }
    }
}

/// The index's durable chunk count, once it is resident.
async fn resident_chunks(state: &SearchAppState, id: &IndexId) -> Option<usize> {
    let handle = state.registry.get(id)?;
    let indexer = handle.indexer.read().await;
    indexer.corpus_store().and_then(|c| c.chunk_count().ok())
}

/// The query that starts an unclean corpus's repair gets `index_loading`; the
/// index becomes resident, with its chunk, the moment that open returns.
///
/// Why (#12819 AC1, AC2): pre-fix the open times out at 1 s while the repair
/// still runs, the restore registers nothing, and the index stays cold until
/// some later query opens the corpus a second time. The residency wait fails
/// on that code.
/// What: an unclean corpus whose open takes 3 s under a 1 s open timeout and a
/// 1 s restore deadline; one query; then waits, with no further query, for the
/// index to become resident; asserts its chunk and an `ok` verdict.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn repairing_open_registers_the_index_once_it_finishes() {
    let state = mock_state().await;
    let name = "unclean-12819";
    let id = IndexId::new(name.to_string());
    let (_dir, _entry, redb, fragment) = cold_entry(&state, "ts-12819-repair-", name);
    write_unclean_corpus(&redb, &[sample_chunk("unclean-1")]).expect("unclean corpus");
    let hooks = Hooks::arm(&fragment, Duration::from_secs(3), name);

    assert_eq!(verdict(&state, &id).await, "index_loading");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while state.registry.get(&id).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the index never became resident after its repairing open returned"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(hooks);
    assert_eq!(resident_chunks(&state, &id).await, Some(1));
    assert_eq!(verdict(&state, &id).await, "ok");
}

/// While another open of the corpus is past its timeout, queries are refused
/// without starting a restore; once that open returns, the next query serves.
///
/// Why (#12819 AC2, AC3): pre-fix each refused query ran a full restore that
/// the latch then refused, logging three lines per query. The restore-count
/// assertion fails on that code.
/// What: a clean corpus; a competing 3 s open under a 1 s timeout latches the
/// path; three queries; asserts each is `index_loading` and no restore
/// started. Then waits for the competing open to return and asserts `ok`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn refused_reopen_starts_no_restore_and_serves_once_the_open_returns() {
    let state = mock_state().await;
    let name = "latched-12819";
    let id = IndexId::new(name.to_string());
    let (_dir, _entry, redb, fragment) = cold_entry(&state, "ts-12819-latch-", name);
    {
        let store = CorpusStore::open(&redb).expect("clean corpus");
        store
            .upsert_chunks(&[sample_chunk("latched-1")])
            .expect("seed chunk");
    }
    let hooks = Hooks::arm(&fragment, Duration::from_secs(3), name);

    let competing = redb.clone();
    let timed_out = open_serialized(&redb, move || CorpusStore::open(&competing)).await;
    assert!(timed_out.is_err(), "the competing open must time out");
    *TEST_OPEN_DELAY.lock().unwrap_or_else(|e| e.into_inner()) = None;

    for _ in 0..3 {
        assert_eq!(verdict(&state, &id).await, "index_loading");
    }
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        0,
        "a refused reopen must not run the restore on every query"
    );

    tokio::time::sleep(Duration::from_secs(3)).await;
    drop(hooks);
    assert_eq!(verdict(&state, &id).await, "ok");
    assert_eq!(resident_chunks(&state, &id).await, Some(1));
}

/// A registered index whose corpus is quarantined after a timed-out open, the
/// state a boot leaves behind (#8085). With `unclean`, its corpus file is one
/// an unclean stop left, so the next open repairs it.
async fn quarantined_index(
    state: &SearchAppState,
    prefix: &str,
    id: &str,
    unclean: bool,
) -> TempDir {
    let (dir, root) = super::test_support::allowlisted_index_root(prefix);
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    let mut entry = PersistedIndex::new(id.to_string(), root.clone());
    entry.colocated = true;
    let redb = corpus_redb_path_for_entry(&entry).expect("redb path");
    let mut indexer =
        crate::service::persistence_loader::build_indexer_from_entry(&entry, &embedder)
            .await
            .expect("build indexer");
    let corpus = indexer.take_corpus_store().expect("corpus wired at build");
    if unclean {
        drop(corpus);
        write_unclean_corpus(&redb, &[sample_chunk("repair-1")]).expect("unclean corpus");
    } else {
        corpus
            .upsert_chunks(&[sample_chunk("quick-1")])
            .expect("seed chunk");
        drop(corpus);
    }
    indexer.quarantine_detached_corpus(CorpusOpenFailure::OpenTimeout, "test: a timed-out open");
    state.registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        root,
    ));
    dir
}

async fn quarantined(state: &SearchAppState, id: &IndexId) -> bool {
    let handle = state.registry.get(id).expect("registered");
    let indexer = handle.indexer.read().await;
    indexer.is_write_quarantined()
}

/// A corpus repair on one index delays no other index's re-open or restore.
///
/// Why (#12819 follow-up): the background sweep re-opened quarantined indexes
/// one after another, and a re-open now waits through a repair for up to an
/// hour, so one repair held every other index's re-open and the next tick. At
/// 20a5ab0381 either B's re-open or the sweep's return waits out A's 4 s repair.
/// What: two indexes under repair for 4 s each, one re-opened by the sweep (A)
/// and one by a lazy restore (A2); then asserts that a second quarantined
/// index (B) is re-opened by the same sweep within 1.5 s, that a cold index
/// (C) restores within 1.5 s, and that the sweep returns within 3 s. Runs
/// about 6 s, because it lets both repairs finish before cleanup.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_repair_on_one_index_delays_no_other_reopen_or_restore() {
    let state = mock_state().await;
    let a = IndexId::new("repair-sweep-12819".to_string());
    let a2 = IndexId::new("repair-lazy-12819".to_string());
    let b = IndexId::new("quick-sweep-12819".to_string());
    let c = IndexId::new("quick-lazy-12819".to_string());
    let _a_dir = quarantined_index(&state, "ts-12819-slow-", &a.0, true).await;
    let (_a2_dir, _, a2_redb, _) = cold_entry(&state, "ts-12819-slow-", &a2.0);
    write_unclean_corpus(&a2_redb, &[sample_chunk("repair-2")]).expect("unclean corpus");
    let _b_dir = quarantined_index(&state, "ts-12819-fast-", &b.0, false).await;
    let (_c_dir, _, c_redb, _) = cold_entry(&state, "ts-12819-fast-", &c.0);
    {
        let store = CorpusStore::open(&c_redb).expect("clean corpus");
        store
            .upsert_chunks(&[sample_chunk("quick-2")])
            .expect("seed chunk");
    }
    let hooks = Hooks::arm("ts-12819-slow-", Duration::from_secs(4), "no-restore-hook");
    let started = tokio::time::Instant::now();

    // A2's lazy restore starts its repair and answers within its 1 s deadline.
    assert_eq!(verdict(&state, &a2).await, "index_loading");

    let sweep_state = Arc::clone(&state);
    let swept_at = tokio::time::Instant::now();
    let sweep = tokio::spawn(async move {
        crate::service::corpus_reopen::reopen_sweep_once(&sweep_state).await
    });

    while quarantined(&state, &b).await {
        assert!(
            swept_at.elapsed() < Duration::from_millis(1_500),
            "index B's re-open waited behind index A's repair"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let restore_started = tokio::time::Instant::now();
    assert_eq!(verdict(&state, &c).await, "ok");
    assert!(
        restore_started.elapsed() < Duration::from_millis(1_500),
        "index C's restore waited behind a repair: {:?}",
        restore_started.elapsed()
    );

    let reopened = tokio::time::timeout_at(swept_at + Duration::from_secs(3), sweep)
        .await
        .expect("the sweep must return without waiting out index A's repair")
        .expect("the sweep task must not panic");
    assert!(reopened >= 1, "the sweep re-opened index B");
    assert!(quarantined(&state, &a).await, "index A is still repairing");

    // Let both repairs finish before the tempdirs go away.
    tokio::time::sleep_until(started + Duration::from_secs(6)).await;
    drop(hooks);
}
