//! #14094 C2/C3: the resident byte budget, its admission and its sweep.
//!
//! Isolation: admission and the sweep read `indexes.toml` under
//! `TRUSTY_DATA_DIR`, so every state-level test is `#[serial_test::serial]`.
//! Test: `cargo test -p trusty-search -- resident_budget_14094`

use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use tokio::sync::RwLock as TokioRwLock;

use super::budget_admit::{
    admit_at_register, admit_cold_load, capacity_response, gate_eager_on_budget, pre_load_estimate,
    Admitted, LoadAdmission,
};
use super::idle_budget_sweep::{evict_index, run_idle_budget_tick_at, EvictReason};
use super::resident_budget::{
    estimate_resident_bytes, parse_budget_bytes, CapacityError, Reserve, ResidentBudget,
    BYTES_PER_CHUNK, BYTES_PER_INDEX, DEFAULT_RESIDENT_INDEX_BUDGET_MB,
};
use super::state::SearchAppState;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::service::persistence::{save_index_registry_at, PersistedIndex};

const MIB: u64 = 1024 * 1024;
/// The query-idle window is off in budget tests, so only the budget evicts.
const NO_IDLE: u64 = 0;
const NOW: u64 = 2_000_000;

fn bare_handle(id: &str) -> IndexHandle {
    let root = PathBuf::from(format!("/tmp/resident-budget-14094-{id}"));
    let indexer = Arc::new(TokioRwLock::new(CodeIndexer::new(id, &root)));
    IndexHandle::bare(IndexId::new(id.to_string()), indexer, root)
}

fn entry(id: &str, last_queried: Option<u64>) -> PersistedIndex {
    PersistedIndex {
        id: id.to_string(),
        root_path: PathBuf::from(format!("/tmp/resident-budget-14094-{id}")),
        last_queried_unix: last_queried,
        ..Default::default()
    }
}

fn isolate(entries: &[PersistedIndex]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    unsafe { std::env::set_var("TRUSTY_DATA_DIR", tmp.path()) };
    let path = crate::service::persistence::indexes_toml_path().expect("indexes_toml_path");
    save_index_registry_at(&path, entries).expect("seed indexes.toml");
    tmp
}

fn clear_env() {
    unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
}

/// `resident` are registered resident; every bare handle charges
/// `BYTES_PER_INDEX` (no corpus, zero chunks).
fn state_with(budget: Option<u64>, resident: &[&str]) -> Arc<SearchAppState> {
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.resident_budget = Arc::new(ResidentBudget::new(budget));
    for id in resident {
        state.registry.register(bare_handle(id));
    }
    Arc::new(state)
}

/// Seed `id` as a known estimate without a resident charge.
fn seed_known(budget: &ResidentBudget, id: &str, bytes: u64) {
    budget.charge(id, bytes);
    budget.release(id);
}

fn id(s: &str) -> IndexId {
    IndexId::new(s.to_string())
}

#[test]
#[serial_test::parallel]
fn estimate_is_chunks_times_ten_kib_plus_the_redb_cache() {
    assert_eq!(BYTES_PER_CHUNK, 10 * 1024);
    assert_eq!(BYTES_PER_INDEX, 64 * MIB);
    assert_eq!(estimate_resident_bytes(0), 64 * MIB);
    assert_eq!(
        estimate_resident_bytes(100_000),
        100_000 * 10 * 1024 + 64 * MIB
    );
    assert_eq!(estimate_resident_bytes(u64::MAX), u64::MAX, "saturates");
}

#[test]
#[serial_test::parallel]
fn budget_env_parses_default_off_and_value() {
    assert_eq!(
        parse_budget_bytes(None),
        Some(DEFAULT_RESIDENT_INDEX_BUDGET_MB * MIB)
    );
    assert_eq!(DEFAULT_RESIDENT_INDEX_BUDGET_MB, 8192);
    assert_eq!(parse_budget_bytes(Some("off")), None);
    assert_eq!(parse_budget_bytes(Some("0")), None);
    assert_eq!(parse_budget_bytes(Some("512")), Some(512 * MIB));
    assert_eq!(
        parse_budget_bytes(Some("lots")),
        Some(DEFAULT_RESIDENT_INDEX_BUDGET_MB * MIB)
    );
}

/// Two threads race for a budget that holds one load: exactly one is
/// admitted, the other sees a deficit, and nothing overshoots.
#[test]
#[serial_test::parallel]
fn two_threads_racing_for_the_budget_admit_exactly_one() {
    for _ in 0..200 {
        let budget = Arc::new(ResidentBudget::new(Some(100)));
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|name| {
                let budget = Arc::clone(&budget);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    match budget.try_reserve(name, 60) {
                        Reserve::Admitted(r) => Some(r),
                        Reserve::Deficit(d) => {
                            assert_eq!(d, 20);
                            None
                        }
                        Reserve::Shared | Reserve::TooLarge => panic!("unexpected answer"),
                    }
                })
            })
            .collect();
        let held: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect();
        assert_eq!(held.iter().filter(|r| r.is_some()).count(), 1);
        let totals = budget.totals();
        assert!(
            totals.charged_bytes + totals.reserved_bytes <= 100,
            "no overshoot"
        );
    }
}

/// Two simultaneous cold loads that together exceed the budget, with nothing
/// evictable: one is admitted, the other is refused retryably, and the
/// refused one is admitted once the first load's claim is released.
#[tokio::test]
#[serial_test::serial]
async fn two_simultaneous_loads_over_budget_admit_one_and_refuse_the_other() {
    clear_env();
    let _tmp = isolate(&[entry("a", None), entry("b", None)]);
    let state = state_with(Some(100), &[]);
    seed_known(&state.resident_budget, "a", 60);
    seed_known(&state.resident_budget, "b", 60);

    let (id_a, id_b) = (id("a"), id("b"));
    let (ra, rb) = tokio::join!(
        admit_cold_load(&state, &id_a, LoadAdmission::Request),
        admit_cold_load(&state, &id_b, LoadAdmission::Request),
    );
    let (admitted, refused) = match (ra, rb) {
        (Ok(Some(adm)), Err(e)) | (Err(e), Ok(Some(adm))) => (adm, e),
        _ => panic!("exactly one load must be admitted and one refused"),
    };
    assert!(matches!(refused, CapacityError::Full { .. }), "{refused:?}");
    let totals = state.resident_budget.totals();
    assert_eq!(totals.reserved_bytes, 60, "only the admitted claim is held");

    let other = match &refused {
        CapacityError::Full { index_id, .. } => id(index_id),
        CapacityError::TooLarge { .. } => unreachable!(),
    };
    drop(admitted);
    let retried = admit_cold_load(&state, &other, LoadAdmission::Request).await;
    assert!(matches!(retried, Ok(Some(_))), "the retry is served");
    clear_env();
}

/// An index larger than the whole budget is refused as `TooLarge`, retryable,
/// and nothing is evicted or loaded for it.
#[tokio::test]
#[serial_test::serial]
async fn an_index_larger_than_the_budget_is_refused_as_too_large() {
    clear_env();
    let _tmp = isolate(&[entry("small", Some(1)), entry("huge", None)]);
    let state = state_with(Some(100 * MIB), &["small"]);
    seed_known(&state.resident_budget, "huge", 101 * MIB);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;

    let err = match admit_cold_load(&state, &id("huge"), LoadAdmission::Request).await {
        Err(e) => e,
        Ok(_) => panic!("an index over the budget must never be admitted"),
    };
    assert!(matches!(err, CapacityError::TooLarge { .. }), "{err:?}");
    assert!(
        state.registry.get(&id("small")).is_some(),
        "nothing evicted"
    );
    assert!(state.registry.get(&id("huge")).is_none(), "nothing loaded");
    let (status, body) = capacity_response(&err);
    assert_eq!(status.as_u16(), 503);
    assert_eq!(body.0["reason"], "too_large");
    clear_env();
}

/// A deficit evicts the least-recently-queried resident index, then admits.
#[tokio::test]
#[serial_test::serial]
async fn admission_evicts_the_least_recently_queried_index_to_fit() {
    clear_env();
    let entries = [
        entry("old", Some(10)),
        entry("new", Some(20)),
        entry("cold", None),
    ];
    let _tmp = isolate(&entries);
    // Two residents at 64 MiB each; the budget holds two indexes, not three.
    let state = state_with(Some(150 * MIB), &["old", "new"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    seed_known(&state.resident_budget, "cold", 64 * MIB);

    let admitted = admit_cold_load(&state, &id("cold"), LoadAdmission::Request).await;
    assert!(matches!(admitted, Ok(Some(_))));
    assert!(
        state.registry.get(&id("old")).is_none(),
        "LRQ index evicted"
    );
    assert!(
        state.registry.get(&id("new")).is_some(),
        "more recent index kept"
    );
    clear_env();
}

/// A pre-wake fits only into free budget: it evicts nothing.
#[tokio::test]
#[serial_test::serial]
async fn a_prewake_never_evicts_to_fit() {
    clear_env();
    let _tmp = isolate(&[entry("queried", Some(10)), entry("pin", None)]);
    let state = state_with(Some(100 * MIB), &["queried"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    seed_known(&state.resident_budget, "pin", 64 * MIB);

    let res = admit_cold_load(&state, &id("pin"), LoadAdmission::Prewake).await;
    assert!(matches!(res, Err(CapacityError::Full { .. })));
    assert!(state.registry.get(&id("queried")).is_some());
    clear_env();
}

/// Over budget, the sweep evicts LRQ first and stops once under it.
#[tokio::test]
#[serial_test::serial]
async fn budget_sweep_evicts_least_recently_queried_first() {
    clear_env();
    let entries = [
        entry("lrq", Some(5)),
        entry("mid", Some(50)),
        entry("mru", Some(500)),
    ];
    let _tmp = isolate(&entries);
    let state = state_with(Some(150 * MIB), &["lrq", "mid", "mru"]);

    let outcome = run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;

    assert_eq!(outcome.budget_evicted, 1);
    assert_eq!(outcome.over_budget_bytes, 0);
    assert!(state.registry.get(&id("lrq")).is_none());
    assert!(state.registry.get(&id("mid")).is_some());
    assert!(state.registry.get(&id("mru")).is_some());
    clear_env();
}

/// With nothing evictable the sweep reports the overshoot; it never claims
/// to be under budget.
#[tokio::test]
#[serial_test::serial]
async fn budget_sweep_reports_overshoot_when_nothing_is_evictable() {
    clear_env();
    let _tmp = isolate(&[entry("a", Some(1)), entry("b", Some(2))]);
    let state = state_with(Some(100 * MIB), &["a", "b"]);
    let _qa = state.query_activity.begin(&id("a"));
    let _qb = state.query_activity.begin(&id("b"));

    let outcome = run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    assert_eq!(outcome.budget_evicted, 0);
    assert_eq!(outcome.over_budget_bytes, 28 * MIB);
    clear_env();
}

/// A second admission of an id already being loaded shares that load.
#[test]
#[serial_test::parallel]
fn a_second_load_of_the_same_index_shares_the_reservation() {
    let budget = Arc::new(ResidentBudget::new(Some(100)));
    let first = match budget.try_reserve("a", 60) {
        Reserve::Admitted(r) => r,
        _ => panic!("first load fits"),
    };
    assert!(matches!(budget.try_reserve("a", 60), Reserve::Shared));
    first.commit(70);
    assert_eq!(budget.charged_bytes("a"), Some(70));
    assert_eq!(
        budget.totals().reserved_bytes,
        0,
        "commit releases the claim"
    );
}

/// The estimate prefers the last charge recorded for the id.
#[tokio::test]
#[serial_test::serial]
async fn pre_load_estimate_prefers_the_last_known_charge() {
    let state = state_with(Some(u64::MAX), &[]);
    assert_eq!(
        pre_load_estimate(&state, &id("unknown")).await,
        BYTES_PER_INDEX
    );
    seed_known(&state.resident_budget, "seen", 3 * MIB);
    assert_eq!(pre_load_estimate(&state, &id("seen")).await, 3 * MIB);
}

/// Both refusals render a retryable 503 the socket maps to a retryable code.
#[test]
#[serial_test::parallel]
fn capacity_error_renders_a_retryable_503() {
    let err = CapacityError::Full {
        index_id: "x".into(),
        needed_bytes: 5,
        available_bytes: 1,
        budget_bytes: 4,
    };
    let (status, body) = capacity_response(&err);
    assert_eq!(status.as_u16(), 503);
    assert_eq!(body.0["error"], "index_capacity");
    assert_eq!(body.0["reason"], "budget_full");
    assert_eq!(body.0["retryable"], true);
    assert!(body.0["retry_after_secs"].as_u64().is_some());
    let rpc = crate::service::rpc::error::rpc_error_from_http(status, &body.0);
    assert_eq!(
        rpc.code,
        crate::service::rpc::error::code_for(503, false),
        "a capacity refusal is the retryable unavailable code"
    );
}

/// `/health` reports the budget and its charged bytes.
#[tokio::test]
#[serial_test::serial]
async fn health_reports_the_resident_budget_totals() {
    let state = state_with(Some(100 * MIB), &[]);
    state.resident_budget.charge("a", 7);
    let resp = super::health::health_report(Arc::clone(&state)).await;
    assert_eq!(resp["resident_budget"]["budget_bytes"], 100 * MIB);
    assert_eq!(resp["resident_budget"]["charged_bytes"], 7);
    assert_eq!(resp["resident_budget"]["reserved_bytes"], 0);
}

fn admitted(res: Result<Option<Admitted>, CapacityError>) -> Admitted {
    match res {
        Ok(Some(a)) => a,
        Ok(None) => panic!("expected a reservation, got a shared load"),
        Err(e) => panic!("expected admission, got {e:?}"),
    }
}

/// The bytes resident indexes really hold (the formula over each resident
/// bare handle) plus every reservation: what "no overshoot" bounds.
fn real_resident_bytes(state: &SearchAppState) -> u64 {
    let resident = state.registry.list().len() as u64;
    resident * estimate_resident_bytes(0) + state.resident_budget.totals().reserved_bytes
}

/// #14094 review: warm boot loads with no admission, so the ledger starts
/// empty. A cold load then must still see the warm-booted bytes and evict to
/// fit. Fails before the fix: the empty ledger admitted the load with no
/// eviction, leaving 228 MiB resident against a 200 MiB budget.
#[tokio::test]
#[serial_test::serial]
async fn a_warm_booted_set_over_budget_then_a_cold_load_never_overshoots() {
    clear_env();
    let entries = [
        entry("w1", Some(10)),
        entry("w2", Some(20)),
        entry("cold", None),
    ];
    let _tmp = isolate(&entries);
    let state = state_with(Some(200 * MIB), &["w1", "w2"]);
    assert_eq!(state.resident_budget.totals().charged_bytes, 0, "uncharged");
    seed_known(&state.resident_budget, "cold", 100 * MIB);

    let claim = admitted(admit_cold_load(&state, &id("cold"), LoadAdmission::Request).await);
    assert!(
        real_resident_bytes(&state) <= 200 * MIB,
        "no overshoot: {} bytes",
        real_resident_bytes(&state)
    );
    assert!(state.registry.get(&id("w1")).is_none(), "LRQ evicted");
    assert!(state.registry.get(&id("w2")).is_some());
    drop(claim);
    clear_env();
}

/// #14094 review: after a restart the admission estimate comes from the
/// persisted chunk count, the same formula the charge uses. Fails before the
/// fix: the estimate was the on-disk size (absent here) plus 64 MiB.
#[tokio::test]
#[serial_test::parallel]
async fn pre_load_estimate_uses_the_persisted_chunk_count() {
    let state = state_with(Some(u64::MAX), &[]);
    let mut big = entry("big", None);
    big.resident_chunks = Some(20_000);
    let _cold = state.cold_store.register_cold_entries(vec![big]);
    assert_eq!(
        pre_load_estimate(&state, &id("big")).await,
        estimate_resident_bytes(20_000)
    );
}

/// The tick persists each resident index's measured chunk count, so the
/// next process estimates with the formula.
#[tokio::test]
#[serial_test::serial]
async fn the_tick_persists_the_measured_chunk_count() {
    clear_env();
    let _tmp = isolate(&[entry("r", Some(1))]);
    let state = state_with(Some(u64::MAX), &["r"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    let entries = crate::service::persistence::load_index_registry().expect("registry");
    assert_eq!(entries[0].resident_chunks, Some(0));
    clear_env();
}

/// #14094 N1: the registration check refuses a restore whose measured
/// charge does not fit, so it is never registered. Over the whole budget it
/// is `too_large`; over the free budget with no request behind it (a
/// pre-wake, a recovery, an orphaned restore) it is `budget_full` and
/// evicts nothing; a request's restore evicts LRQ indexes to fit. Fails
/// before the fix: no check existed at registration, and the restore
/// committed its reservation at the low pre-load estimate.
#[tokio::test]
#[serial_test::serial]
async fn a_restore_over_the_budget_is_never_registered() {
    clear_env();
    let _tmp = isolate(&[entry("old", Some(10)), entry("new", None)]);

    let small = state_with(Some(50 * MIB), &[]);
    let res = admit_at_register(&small, &id("new"), 0).await;
    assert!(
        matches!(res, Err(CapacityError::TooLarge { .. })),
        "{res:?}"
    );
    assert!(matches!(
        small.resident_budget.take_refusal("new"),
        Some(CapacityError::TooLarge { .. })
    ));
    assert_eq!(small.resident_budget.totals().charged_bytes, 0);

    let state = state_with(Some(120 * MIB), &["old"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    let res = admit_at_register(&state, &id("new"), 0).await;
    assert!(matches!(res, Err(CapacityError::Full { .. })), "{res:?}");
    assert!(state.registry.get(&id("old")).is_some(), "nothing evicted");
    assert_eq!(state.resident_budget.charged_bytes("new"), None);

    seed_known(&state.resident_budget, "new", 10 * MIB);
    let claim = admitted(admit_cold_load(&state, &id("new"), LoadAdmission::Request).await);
    let res = admit_at_register(&state, &id("new"), 0).await;
    assert!(res.is_ok(), "{res:?}");
    assert!(state.registry.get(&id("old")).is_none(), "LRQ evicted");
    assert_eq!(
        state.resident_budget.charged_bytes("new"),
        Some(estimate_resident_bytes(0)),
        "charged at registration"
    );
    let totals = state.resident_budget.totals();
    assert!(totals.charged_bytes + totals.reserved_bytes <= 120 * MIB);
    drop(claim);
    clear_env();
}

/// #14094 N3: no eviction parks an index with a reader in flight, including
/// the eviction a restore runs to fit at registration. Fails before the fix:
/// the over-budget unload (`BudgetOvershoot`) skipped the in-flight check and
/// cold-parked the index under its other readers.
#[tokio::test]
#[serial_test::serial]
async fn an_over_budget_restore_never_parks_an_index_with_a_reader_in_flight() {
    clear_env();
    let _tmp = isolate(&[entry("busy", Some(10)), entry("new", None)]);
    let state = state_with(Some(120 * MIB), &["busy"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    let _reader = state.query_activity.begin(&id("busy"));

    seed_known(&state.resident_budget, "new", 10 * MIB);
    let claim = admitted(admit_cold_load(&state, &id("new"), LoadAdmission::Request).await);
    let res = admit_at_register(&state, &id("new"), 0).await;
    assert!(matches!(res, Err(CapacityError::Full { .. })), "{res:?}");
    assert!(state.registry.get(&id("busy")).is_some(), "reader kept");

    let busy = entry("busy", Some(10));
    for reason in [
        EvictReason::QueryIdle,
        EvictReason::BudgetSweep,
        EvictReason::BudgetAdmission,
    ] {
        assert!(!evict_index(&state, busy.clone(), reason, None).await);
        assert!(state.registry.get(&id("busy")).is_some(), "{reason:?}");
    }
    drop(claim);
    clear_env();
}

/// #14094 review: warm boot keeps only the eager entries that fit the
/// budget; the rest go cold and lazy-load through admission.
#[tokio::test]
#[serial_test::parallel]
async fn warm_boot_defers_the_eager_entries_over_the_budget() {
    let state = state_with(Some(150 * MIB), &[]);
    let eager: Vec<PersistedIndex> = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            let mut e = entry(name, None);
            e.resident_chunks = Some(0);
            e
        })
        .collect();
    let (keep, defer) = gate_eager_on_budget(&state, eager.clone()).await;
    assert_eq!(keep.len(), 2, "two 64 MiB indexes fit 150 MiB");
    assert_eq!(defer.len(), 1);
    assert_eq!(defer[0].id, "c");

    let off = state_with(None, &[]);
    let (keep, defer) = gate_eager_on_budget(&off, eager).await;
    assert_eq!((keep.len(), defer.len()), (3, 0), "budget off");
}

/// Fail-open check: a stale charge from an index unloaded outside the
/// eviction path is dropped before admission, so it never reads as a full
/// budget. Fails before the fix: the stale 90 MiB refused the load.
#[tokio::test]
#[serial_test::serial]
async fn a_stale_charge_never_refuses_a_load() {
    clear_env();
    let _tmp = isolate(&[entry("gone", None), entry("next", None)]);
    let state = state_with(Some(100 * MIB), &[]);
    state.resident_budget.charge("gone", 90 * MIB);
    seed_known(&state.resident_budget, "next", 64 * MIB);
    let res = admit_cold_load(&state, &id("next"), LoadAdmission::Prewake).await;
    assert!(matches!(res, Ok(Some(_))), "stale charge dropped");
    assert_eq!(state.resident_budget.charged_bytes("gone"), None);
    clear_env();
}

/// A queued embed job on a resident index; it ends when the guard drops.
fn queue_embed_job(state: &SearchAppState, name: &str) -> crate::service::reindex::LiveJob {
    let handle = state.registry.get(&id(name)).expect("resident");
    let progress = Arc::new(crate::service::reindex::ReindexProgress::new());
    crate::service::reindex::push_job(handle, progress, 1)
}

/// #14094: over budget with only embedding indexes left, the sweep unloads
/// nothing and reports the overshoot; once one job ends it unloads that index.
/// Fails before the fix: the sweep unloaded an index with a queued job.
#[tokio::test]
#[serial_test::serial]
async fn budget_sweep_keeps_embedding_indexes_and_reports_the_overshoot() {
    clear_env();
    let _tmp = isolate(&[entry("sweep-emb-a", Some(1)), entry("sweep-emb-b", Some(2))]);
    let state = state_with(Some(100 * MIB), &["sweep-emb-a", "sweep-emb-b"]);
    let job_a = queue_embed_job(&state, "sweep-emb-a");
    let _job_b = queue_embed_job(&state, "sweep-emb-b");

    let held = run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    assert_eq!(held.budget_evicted, 0, "nothing is evictable");
    assert_eq!(held.over_budget_bytes, 28 * MIB);
    assert_eq!(state.registry.list().len(), 2);

    drop(job_a);
    let after = run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    assert_eq!((after.budget_evicted, after.over_budget_bytes), (1, 0));
    assert!(state.registry.get(&id("sweep-emb-a")).is_none());
    assert!(state.registry.get(&id("sweep-emb-b")).is_some());
    clear_env();
}

/// #14094: admission passes over an embedding index: it evicts the next one,
/// and refuses the load as a retryable `budget_full` when none is left. An
/// embedding index is never unloaded for a load.
/// Fails before the fix: the least recently queried index went first, job or not.
#[tokio::test]
#[serial_test::serial]
async fn admission_never_evicts_an_embedding_index() {
    clear_env();
    let entries = [
        entry("adm-emb-old", Some(10)),
        entry("adm-emb-new", Some(20)),
        entry("adm-emb-cold", None),
    ];
    let _tmp = isolate(&entries);
    let state = state_with(Some(150 * MIB), &["adm-emb-old", "adm-emb-new"]);
    let _job = queue_embed_job(&state, "adm-emb-old");
    seed_known(&state.resident_budget, "adm-emb-cold", 64 * MIB);

    let cold = id("adm-emb-cold");
    let claim = admitted(admit_cold_load(&state, &cold, LoadAdmission::Request).await);
    assert!(state.registry.get(&id("adm-emb-old")).is_some(), "held");
    assert!(
        state.registry.get(&id("adm-emb-new")).is_none(),
        "the next least recently queried index made room"
    );
    drop(claim);

    seed_known(&state.resident_budget, "adm-emb-cold", 100 * MIB);
    let refused = match admit_cold_load(&state, &cold, LoadAdmission::Request).await {
        Err(e) => e,
        Ok(_) => panic!("a load over the budget must be refused"),
    };
    let (status, body) = capacity_response(&refused);
    assert_eq!(status.as_u16(), 503);
    assert_eq!(body.0["reason"], "budget_full");
    assert_eq!(body.0["retryable"], true);
    assert!(state.registry.get(&id("adm-emb-old")).is_some(), "held");
    clear_env();
}

/// #14094: the registration check of a request's restore refuses rather than
/// unload an embedding index. Fails before the fix: it unloaded the index.
#[tokio::test]
#[serial_test::serial]
async fn a_restore_at_registration_never_evicts_an_embedding_index() {
    clear_env();
    let _tmp = isolate(&[entry("reg-emb-busy", Some(10)), entry("reg-emb-new", None)]);
    let state = state_with(Some(120 * MIB), &["reg-emb-busy"]);
    run_idle_budget_tick_at(&state, NOW, NO_IDLE).await;
    let _job = queue_embed_job(&state, "reg-emb-busy");

    let new = id("reg-emb-new");
    seed_known(&state.resident_budget, "reg-emb-new", 10 * MIB);
    let claim = admitted(admit_cold_load(&state, &new, LoadAdmission::Request).await);
    let res = admit_at_register(&state, &new, 0).await;
    assert!(matches!(res, Err(CapacityError::Full { .. })), "{res:?}");
    assert!(state.registry.get(&id("reg-emb-busy")).is_some(), "held");
    drop(claim);
    clear_env();
}
