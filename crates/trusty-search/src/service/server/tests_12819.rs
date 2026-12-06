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

use super::index_resolve::{
    resolve_or_load_index, TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use super::state::SearchAppState;
use crate::core::corpus::open_guard::TEST_OPEN_DELAY;
use crate::core::corpus::test_support::{sample_chunk, write_unclean_corpus};
use crate::core::corpus::{open_serialized, CorpusStore};
use crate::core::registry::{IndexId, IndexRegistry};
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
