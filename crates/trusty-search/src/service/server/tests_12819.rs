//! #12819 — a corpus open that outlasts its timeout must give the index back
//! once the open returns, with no restart, and a refused reopen must not
//! re-run the whole restore on every query.
//!
//! Why: after a SIGTERM stop left the 4.29 GB `trusty-tools` corpus unclosed,
//! its reopen ran past the 30 s open timeout. The timeout latched the path and
//! every later query ran a full restore (HNSW load, generation bump, three log
//! lines) only to be refused again: 168 refusal lines in six minutes, and the
//! index answered `503 index_loading` until a restart.
//! What: drives `resolve_or_load_index` against a colocated corpus on disk.
//! The 1 s open timeout and restore deadline run on tokio's paused clock,
//! which a blocking open or restore cannot move; each test advances it only
//! once the open it is about has reached the state under test, so neither
//! slow disk I/O nor a loaded host reaches a timeout.
//! Test: this file.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use super::index_resolve::{
    resolve_or_load_index, TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use super::state::SearchAppState;
use crate::core::corpus::open_guard::TEST_OPEN_DELAY;
use crate::core::corpus::test_support::{
    finished_within, real_pause, real_wait_until, sample_chunk, write_unclean_corpus,
};
use crate::core::corpus::{open_refused, open_serialized, CorpusOpenFailure, CorpusStore};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::{corpus_redb_path_for_entry, PersistedIndex};

const ENV_VARS: [&str; 2] = [
    "TRUSTY_CORPUS_OPEN_TIMEOUT_SECS",
    "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS",
];

/// One 1 s timeout tick of the paused clock, with 5 ms for timer rounding.
const TICK: Duration = Duration::from_millis(1_005);

/// Real-time failure bound for a wait on a real condition: it only fails a
/// hung or wrongly blocked implementation, never a slow one.
const BOUND: Duration = Duration::from_secs(30);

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

/// [`verdict`] as a task, so the test can move the paused clock meanwhile.
fn spawn_verdict(state: &Arc<SearchAppState>, id: &IndexId) -> tokio::task::JoinHandle<String> {
    let (state, id) = (Arc::clone(state), id.clone());
    tokio::spawn(async move { verdict(&state, &id).await })
}

/// The verdict of a [`spawn_verdict`] task, which must answer within [`BOUND`].
async fn answer(task: tokio::task::JoinHandle<String>, what: &str) -> String {
    let Some(task) = finished_within(task, BOUND).await else {
        panic!("{what}: the query never answered");
    };
    task.await.expect("the query task must not panic")
}

/// Wait until the running open of `redb` has started redb's repair.
async fn wait_for_repair(redb: &Path, what: &str) {
    assert!(
        real_wait_until(BOUND, || open_refused(redb)).await,
        "{what}: the open never started redb's repair"
    );
    // #12819: the callback sets its attempt's flag right after the gate's.
    real_pause(50).await;
}

/// Wait until no open of `redb` runs, so the test can rely on its end.
async fn wait_open_ended(redb: &Path, what: &str) {
    assert!(
        real_wait_until(BOUND, || async { !open_refused(redb).await }).await,
        "{what}: the open never returned"
    );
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
/// What: an unclean corpus whose open is held 3 s past its return, under a
/// 1 s open timeout and a 1 s restore deadline on the paused clock. One query
/// starts the open; once its repair shows on the gate, one tick passes both
/// deadlines and the query answers `index_loading`. With no further query and
/// no further tick, the index must become resident; asserts its chunk and an
/// `ok` verdict.
/// Test: this test.
// #12819: paused clock, so redb's I/O before the repair callback never reaches a timeout.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn repairing_open_registers_the_index_once_it_finishes() {
    let state = mock_state().await;
    let name = "unclean-12819";
    let id = IndexId::new(name.to_string());
    let (_dir, _entry, redb, fragment) = cold_entry(&state, "ts-12819-repair-", name);
    write_unclean_corpus(&redb, &[sample_chunk("unclean-1")]).expect("unclean corpus");
    let hooks = Hooks::arm(&fragment, Duration::from_secs(3), name);

    let query = spawn_verdict(&state, &id);
    wait_for_repair(&redb, "the query").await;
    tokio::time::advance(TICK).await;
    assert_eq!(answer(query, "the query").await, "index_loading");

    assert!(
        real_wait_until(BOUND, || std::future::ready(
            state.registry.get(&id).is_some()
        ))
        .await,
        "the index never became resident after its repairing open returned"
    );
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
/// What: a clean corpus; a competing open, held by the test once it opened,
/// times out at one tick of the paused clock and latches the path; three
/// queries; asserts each is `index_loading` and no restore started. Then
/// releases the competing open, waits for it to return, and asserts `ok`.
/// Test: this test.
// #12819: the competing open is held, not slept, so the queries always land inside it.
#[tokio::test(start_paused = true)]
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
    let hooks = Hooks::arm(&fragment, Duration::ZERO, name);

    let (opened_tx, opened_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (gate_path, competing) = (redb.clone(), redb.clone());
    let competing_open = tokio::spawn(async move {
        open_serialized(&gate_path, move || {
            let store = CorpusStore::open(&competing)?;
            opened_tx
                .send(())
                .map_err(|_| anyhow::anyhow!("test gone"))?;
            release_rx
                .recv_timeout(BOUND)
                .map_err(|_| anyhow::anyhow!("no release signal"))?;
            Ok(store)
        })
        .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(BOUND))
        .await
        .expect("join")
        .expect("the competing open must open the corpus");
    tokio::time::advance(TICK).await;
    let Some(competing_open) = finished_within(competing_open, BOUND).await else {
        panic!("the competing open's caller must be released at its 1 s timeout");
    };
    let timed_out = competing_open
        .await
        .expect("the competing open task must not panic");
    assert!(timed_out.is_err(), "the competing open must time out");

    for _ in 0..3 {
        assert_eq!(verdict(&state, &id).await, "index_loading");
    }
    // #14256: the message names the open that blocks the load.
    let Err((_, body)) = resolve_or_load_index(&state, &id).await else {
        panic!("the reopen is still refused");
    };
    let message = body["message"].as_str().unwrap_or_default();
    assert!(message.contains("earlier open of its corpus"), "{message}");
    assert!(message.contains("Retry after"), "{message}");
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        0,
        "a refused reopen must not run the restore on every query"
    );

    release_tx
        .send(())
        .expect("the competing open waits for release");
    wait_open_ended(&redb, "the competing open").await;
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
) -> (TempDir, std::path::PathBuf) {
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
        crate::core::indexer::test_engines::corpus_let_go(indexer.lexical_lane().cloned()).await;
        write_unclean_corpus(&redb, &[sample_chunk("repair-1")]).expect("unclean corpus");
    } else {
        corpus
            .upsert_chunks(&[sample_chunk("quick-1")])
            .expect("seed chunk");
        drop(corpus);
        crate::core::indexer::test_engines::corpus_let_go(indexer.lexical_lane().cloned()).await;
    }
    indexer.quarantine_detached_corpus(CorpusOpenFailure::OpenTimeout, "test: a timed-out open");
    state.registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        root,
    ));
    (dir, redb)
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
/// 20a5ab0381 either B's re-open or the sweep's return waits out A's repair.
/// What: two indexes whose opens repair and are then held 6 s, one re-opened
/// by the sweep (A) and one by a lazy restore (A2), on the paused clock. A2's
/// query answers at one tick after its repair shows. Then, started together
/// with the sweep, a second quarantined index (B) re-opened by it and a cold
/// index (C) restored by a query must both finish while A is still
/// quarantined, and C while A2's open is still held; once A's repair shows, a
/// tick past the sweep's wait must return the sweep while A is still
/// quarantined. Ends when both repairs have returned, about 7 s in.
/// Test: this test.
// #12819: paused clock, and "A still quarantined" in place of wall-clock bounds.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_repair_on_one_index_delays_no_other_reopen_or_restore() {
    let state = mock_state().await;
    let a = IndexId::new("repair-sweep-12819".to_string());
    let a2 = IndexId::new("repair-lazy-12819".to_string());
    let b = IndexId::new("quick-sweep-12819".to_string());
    let c = IndexId::new("quick-lazy-12819".to_string());
    let (_a_dir, a_redb) = quarantined_index(&state, "ts-12819-slow-", &a.0, true).await;
    let (_a2_dir, _, a2_redb, _) = cold_entry(&state, "ts-12819-slow-", &a2.0);
    write_unclean_corpus(&a2_redb, &[sample_chunk("repair-2")]).expect("unclean corpus");
    let (_b_dir, _) = quarantined_index(&state, "ts-12819-fast-", &b.0, false).await;
    let (_c_dir, _, c_redb, _) = cold_entry(&state, "ts-12819-fast-", &c.0);
    {
        let store = CorpusStore::open(&c_redb).expect("clean corpus");
        store
            .upsert_chunks(&[sample_chunk("quick-2")])
            .expect("seed chunk");
    }
    let hooks = Hooks::arm("ts-12819-slow-", Duration::from_secs(6), "no-restore-hook");

    // A2's lazy restore starts its repair and answers at its 1 s deadline.
    let a2_query = spawn_verdict(&state, &a2);
    wait_for_repair(&a2_redb, "index A2").await;
    tokio::time::advance(TICK).await;
    assert_eq!(answer(a2_query, "index A2").await, "index_loading");

    let sweep_state = Arc::clone(&state);
    let sweep = tokio::spawn(async move {
        crate::service::corpus_reopen::reopen_sweep_once(&sweep_state).await
    });
    let c_query = spawn_verdict(&state, &c);

    let b_state = Arc::clone(&state);
    let b_id = b.clone();
    assert!(
        real_wait_until(BOUND, || {
            let (state, b) = (Arc::clone(&b_state), b_id.clone());
            async move { !quarantined(&state, &b).await }
        })
        .await,
        "index B was never re-opened"
    );
    assert!(
        quarantined(&state, &a).await,
        "index B's re-open waited behind index A's repair"
    );

    assert_eq!(answer(c_query, "index C").await, "ok");
    assert!(
        quarantined(&state, &a).await,
        "index C's restore waited behind a repair"
    );
    // #12819: A2's open, and so its restore, is held 6 s; C must not wait for either.
    assert!(
        open_refused(&a2_redb).await && state.cold_store.is_restore_in_flight(&a2),
        "index C's restore waited behind index A2's open or restore"
    );

    wait_for_repair(&a_redb, "index A").await;
    // #12819: one tick past the sweep's 2 s wait.
    tokio::time::advance(Duration::from_millis(2_005)).await;
    let Some(sweep) = finished_within(sweep, BOUND).await else {
        panic!("the sweep must return without waiting out index A's repair");
    };
    let reopened = sweep.await.expect("the sweep task must not panic");
    assert!(
        quarantined(&state, &a).await,
        "the sweep must return without waiting out index A's repair"
    );
    assert!(reopened >= 1, "the sweep re-opened index B");

    // Let both repairs, and A2's restore, finish before the tempdirs go away.
    wait_open_ended(&a_redb, "index A").await;
    wait_open_ended(&a2_redb, "index A2").await;
    assert!(
        real_wait_until(BOUND, || std::future::ready(
            !state.cold_store.is_restore_in_flight(&a2)
        ))
        .await,
        "index A2's restore never ended"
    );
    drop(hooks);
}
