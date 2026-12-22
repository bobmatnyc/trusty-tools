//! #14094 C2/C3: the resident byte budget, its admission and its sweep.
//!
//! Isolation: admission and the sweep read `indexes.toml` under
//! `TRUSTY_DATA_DIR`, so every state-level test is `#[serial_test::serial]`.
//! Test: `cargo test -p trusty-search -- resident_budget_14094`

use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use tokio::sync::RwLock as TokioRwLock;

use super::budget_admit::{admit_cold_load, capacity_response, pre_load_estimate, LoadAdmission};
use super::idle_budget_sweep::run_idle_budget_tick_at;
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

    let (ra, rb) = tokio::join!(
        admit_cold_load(&state, &id("a"), LoadAdmission::Request),
        admit_cold_load(&state, &id("b"), LoadAdmission::Request),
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
