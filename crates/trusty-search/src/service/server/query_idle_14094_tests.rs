//! #14094 C1: query-idle eviction, at an injected clock.
//!
//! Why: the 12 h window is a time rule; these tests walk it without sleeping.
//! Isolation: the tick reads `indexes.toml` under `TRUSTY_DATA_DIR`, so every
//! state-level test is `#[serial_test::serial]` with a private tempdir.
//! Test: `cargo test -p trusty-search -- query_idle_14094`

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::RwLock as TokioRwLock;
use trusty_common::residency::{ActiveProject, ActiveProjectSet};

use super::idle_budget_sweep::run_idle_budget_tick_at;
use super::query_activity::{
    idle_since_unix, parse_query_idle_evict_secs, query_idle_expired, QueryActivity,
    DEFAULT_QUERY_IDLE_EVICT_SECS,
};
use super::state::SearchAppState;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::service::persistence::{save_index_registry_at, PersistedIndex};
use crate::service::reindex::{ReindexProgress, ReindexStatus};

pub(super) const H12: u64 = 12 * 60 * 60;
/// The injected wall clock: the last query is exactly `H12` before it.
pub(super) const QUERIED_AT: u64 = 1_000_000;

fn bare_handle(id: &str) -> IndexHandle {
    let root = PathBuf::from(format!("/tmp/query-idle-14094-{id}"));
    let indexer = Arc::new(TokioRwLock::new(CodeIndexer::new(id, &root)));
    IndexHandle::bare(IndexId::new(id.to_string()), indexer, root)
}

pub(super) fn entry(
    id: &str,
    last_queried: Option<u64>,
    last_indexed: Option<u64>,
) -> PersistedIndex {
    PersistedIndex {
        id: id.to_string(),
        root_path: PathBuf::from(format!("/tmp/query-idle-14094-{id}")),
        last_queried_unix: last_queried,
        last_indexed_unix: last_indexed,
        ..Default::default()
    }
}

pub(super) fn isolate(entries: &[PersistedIndex]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    unsafe { std::env::set_var("TRUSTY_DATA_DIR", tmp.path()) };
    let path = crate::service::persistence::indexes_toml_path().expect("indexes_toml_path");
    save_index_registry_at(&path, entries).expect("seed indexes.toml");
    tmp
}

pub(super) fn clear_env() {
    unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
}

/// A state with `entries` resident and the byte budget off, so only the
/// query-idle rule can evict.
pub(super) fn state_with(entries: &[PersistedIndex]) -> Arc<SearchAppState> {
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.resident_budget = Arc::new(super::resident_budget::ResidentBudget::new(None));
    for e in entries {
        state.registry.register(bare_handle(&e.id));
    }
    Arc::new(state)
}

pub(super) fn resident(state: &SearchAppState, id: &str) -> bool {
    state.registry.get(&IndexId::new(id.to_string())).is_some()
}

/// The pure rule at the boundary: just before, exactly at, and after 12 h.
#[test]
#[serial_test::parallel]
fn query_idle_boundary_just_before_at_and_after_12h() {
    assert!(!query_idle_expired(QUERIED_AT, QUERIED_AT + H12 - 1, H12));
    assert!(query_idle_expired(QUERIED_AT, QUERIED_AT + H12, H12));
    assert!(query_idle_expired(QUERIED_AT, QUERIED_AT + H12 + 1, H12));
    assert!(
        !query_idle_expired(0, u64::MAX, 0),
        "a zero window disables the rule"
    );
}

/// The clock runs from the latest real query, else from residency start.
#[test]
#[serial_test::parallel]
fn idle_clock_prefers_a_query_and_falls_back_to_residency() {
    assert_eq!(idle_since_unix(Some(10), Some(20), 5), 20);
    assert_eq!(idle_since_unix(Some(30), None, 5), 30);
    assert_eq!(idle_since_unix(None, None, 5), 5);
}

/// `TRUSTY_QUERY_IDLE_EVICT_SECS`: unset is 12 h, `off`/`0` disable, a
/// number is seconds, garbage falls back to the default.
#[test]
#[serial_test::parallel]
fn query_idle_evict_secs_parses_default_off_and_value() {
    assert_eq!(
        parse_query_idle_evict_secs(None),
        DEFAULT_QUERY_IDLE_EVICT_SECS
    );
    assert_eq!(DEFAULT_QUERY_IDLE_EVICT_SECS, H12);
    assert_eq!(parse_query_idle_evict_secs(Some("off")), 0);
    assert_eq!(parse_query_idle_evict_secs(Some("0")), 0);
    assert_eq!(parse_query_idle_evict_secs(Some(" 120 ")), 120);
    assert_eq!(
        parse_query_idle_evict_secs(Some("soon")),
        DEFAULT_QUERY_IDLE_EVICT_SECS
    );
}

/// The guard counts in flight while alive and releases on drop.
#[test]
#[serial_test::parallel]
fn in_flight_guard_counts_and_releases() {
    let activity = QueryActivity::default();
    let id = IndexId::new("a".to_string());
    assert!(!activity.in_flight("a"));
    let first = activity.begin(&id);
    let second = activity.begin(&id);
    drop(first);
    assert!(activity.in_flight("a"), "one query is still in flight");
    drop(second);
    assert!(!activity.in_flight("a"));
}

/// Only `stamp` moves the clock, and never backwards; residency does not.
#[test]
#[serial_test::parallel]
fn only_a_stamp_moves_the_query_clock() {
    let activity = QueryActivity::default();
    let id = IndexId::new("a".to_string());
    let _guard = activity.begin(&id);
    activity.note_resident("a", 50);
    assert_eq!(activity.last_query_unix("a"), None);
    activity.stamp(&id, 100);
    activity.stamp(&id, 90);
    assert_eq!(activity.last_query_unix("a"), Some(100));
}

/// The tick at the boundary: kept 1 s before 12 h, evicted at and after it.
#[tokio::test]
#[serial_test::serial]
async fn query_idle_boundary_evicts_at_and_after_12h_not_before() {
    clear_env();
    let entries = vec![
        entry("before", Some(QUERIED_AT + 1), None),
        entry("at", Some(QUERIED_AT), None),
        entry("after", Some(QUERIED_AT - 1), None),
    ];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);

    let outcome = run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;

    assert!(
        resident(&state, "before"),
        "1 s short of 12 h stays resident"
    );
    assert!(!resident(&state, "at"), "exactly 12 h idle is evicted");
    assert!(!resident(&state, "after"), "past 12 h is evicted");
    assert_eq!(outcome.idle_evicted, 2);
    assert!(state.cold_store.contains(&IndexId::new("at".to_string())));
    clear_env();
}

/// A trusted active-set pin, fresh watcher/ingest activity on the indexer
/// clock, and a recent reindex stamp all leave the query clock alone.
#[tokio::test]
#[serial_test::serial]
async fn pins_and_watcher_activity_do_not_hold_an_idle_index() {
    clear_env();
    let now = QUERIED_AT + H12;
    let entries = vec![entry("pinned", Some(QUERIED_AT), Some(now - 10))];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    let mut project = ActiveProject::default();
    project.index_ids = vec!["pinned".to_string()];
    let mut set = ActiveProjectSet::default();
    set.projects = vec![project];
    let registered = super::residency_pins::registered_in(&state);
    state
        .residency_pins
        .observe(set, Instant::now(), &registered);
    assert!(state
        .residency_pins
        .members(Instant::now(), &registered)
        .is_some_and(|m| m.contains("pinned")));
    // Watcher ingest and hygiene advance this clock, never the query clock.
    let handle = state
        .registry
        .get(&IndexId::new("pinned".to_string()))
        .expect("resident");
    handle.indexer.read().await.touch_activity();

    run_idle_budget_tick_at(&state, now, H12).await;

    assert!(
        !resident(&state, "pinned"),
        "a pin lapses on query idle; watcher activity and reindex stamps do not hold it"
    );
    clear_env();
}

/// A query in flight keeps an idle index resident; it parks after.
#[tokio::test]
#[serial_test::serial]
async fn an_in_flight_query_blocks_query_idle_eviction() {
    clear_env();
    let entries = vec![entry("busy", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    let guard = state
        .query_activity
        .begin(&IndexId::new("busy".to_string()));

    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(
        resident(&state, "busy"),
        "never evict under an in-flight query"
    );

    drop(guard);
    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(!resident(&state, "busy"));
    clear_env();
}

/// A running reindex keeps an idle index resident.
#[tokio::test]
#[serial_test::serial]
async fn a_running_reindex_blocks_query_idle_eviction() {
    clear_env();
    let entries = vec![entry("indexing", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    let running = Arc::new(ReindexProgress::new());
    running.status.store(ReindexStatus::Running);
    state
        .reindex_progress
        .insert(IndexId::new("indexing".to_string()), running);

    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(resident(&state, "indexing"));
    clear_env();
}

/// A live query stamp resets the clock where the persisted one is stale.
#[tokio::test]
#[serial_test::serial]
async fn a_live_query_keeps_an_index_resident() {
    clear_env();
    let entries = vec![entry("live", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    state
        .query_activity
        .stamp(&IndexId::new("live".to_string()), QUERIED_AT + H12 - 5);

    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(
        resident(&state, "live"),
        "a live query 5 s ago resets the clock"
    );
    clear_env();
}

/// #14094: a warm-all pin is not durable. It lapses on
/// query idle like any other pin: kept just before 12 h, evicted at 12 h.
/// Fails before the fix: `never_evict` answered `warm_pinned`.
#[tokio::test]
#[serial_test::serial]
async fn a_warm_all_pinned_index_is_evicted_after_12h_without_a_query() {
    clear_env();
    let entries = vec![entry("warm", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    state
        .warm
        .pin_for_test("warm", std::time::Duration::from_secs(10 * H12));
    assert!(state.warm.is_pinned("warm"));

    run_idle_budget_tick_at(&state, QUERIED_AT + H12 - 1, H12).await;
    assert!(resident(&state, "warm"), "inside the window");
    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(
        !resident(&state, "warm"),
        "a warm-all pin lapses on query idle"
    );
    clear_env();
}

/// #14094: a config pin (`resident_pin = true`) is
/// durable. It is never idle-evicted, and its bytes are charged.
#[tokio::test]
#[serial_test::serial]
async fn a_config_pinned_index_is_never_idle_evicted_but_is_charged() {
    clear_env();
    let mut pinned = entry("cfg", Some(QUERIED_AT), None);
    pinned.resident_pin = true;
    let entries = vec![pinned, entry("plain", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.resident_budget = Arc::new(super::resident_budget::ResidentBudget::new(Some(
        u64::MAX / 2,
    )));
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    let state = Arc::new(state);

    let outcome = run_idle_budget_tick_at(&state, QUERIED_AT + 10 * H12, H12).await;
    assert_eq!(outcome.idle_evicted, 1, "only the unpinned index");
    assert!(resident(&state, "cfg"), "a config pin has no time limit");
    assert!(!resident(&state, "plain"));
    assert_eq!(
        state.resident_budget.charged_bytes("cfg"),
        Some(super::resident_budget::estimate_resident_bytes(0)),
        "a config-pinned index still counts against the budget"
    );
    clear_env();
}

/// #14094 review: a typeahead read holds an in-flight guard, so the idle
/// tick never parks its index mid-read, even far past the query-idle window.
/// Fails before the fix: typeahead took no guard, `in_flight` stayed false.
#[tokio::test]
#[serial_test::serial]
async fn a_typeahead_read_in_flight_blocks_query_idle_eviction() {
    clear_env();
    let entries = vec![entry("ta", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let state = state_with(&entries);
    let handle = state
        .registry
        .get(&IndexId::new("ta".to_string()))
        .expect("resident");
    // Hold the indexer so the typeahead parks mid-read, guard held.
    let write = handle.indexer.write().await;
    let s = Arc::clone(&state);
    let read = tokio::spawn(async move {
        let params = super::typeahead::TypeaheadParams {
            q: "fn".to_string(),
            limit: None,
            mode: None,
        };
        super::typeahead::typeahead_report(&s, "ta", params)
            .await
            .is_ok()
    });
    for _ in 0..400 {
        if state.query_activity.in_flight("ta") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        state.query_activity.in_flight("ta"),
        "a typeahead read holds an in-flight guard"
    );

    let later = crate::core::project_map::now_unix() + 2 * H12;
    let tick = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_idle_budget_tick_at(&state, later, H12),
    )
    .await;
    assert!(tick.is_ok(), "the tick does not wait on the reader");
    assert!(
        resident(&state, "ta"),
        "never evict under an in-flight typeahead"
    );
    drop(write);
    let _ = read.await;
    clear_env();
}

/// A successful eviction releases the index's budget charge.
#[tokio::test]
#[serial_test::serial]
async fn query_idle_eviction_parks_and_releases_the_charge() {
    clear_env();
    let entries = vec![entry("idle", Some(QUERIED_AT), None)];
    let _tmp = isolate(&entries);
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.resident_budget = Arc::new(super::resident_budget::ResidentBudget::new(Some(
        u64::MAX / 2,
    )));
    state.registry.register(bare_handle("idle"));
    let state = Arc::new(state);

    run_idle_budget_tick_at(&state, QUERIED_AT + H12, H12).await;
    assert!(!resident(&state, "idle"));
    assert_eq!(state.resident_budget.charged_bytes("idle"), None);
    assert!(
        state.resident_budget.known_bytes("idle").is_some(),
        "the last charge stays known as the next load's estimate"
    );
    clear_env();
}

/// A cold pin with no query in the window, or none ever, is not pre-woken.
#[test]
#[serial_test::parallel]
fn a_lapsed_pin_is_not_pre_woken() {
    let state = SearchAppState::new(IndexRegistry::new());
    let _guards = state.cold_store.register_cold_entries(vec![
        entry("stale", Some(QUERIED_AT), None),
        entry("fresh", Some(QUERIED_AT + 10), None),
        entry("never", None, None),
    ]);
    let now = QUERIED_AT + H12;
    let lapsed = |id: &str| {
        super::residency_pull::pin_lapsed(&state, &IndexId::new(id.to_string()), now, H12)
    };
    assert!(lapsed("stale"));
    assert!(!lapsed("fresh"));
    assert!(lapsed("never"));
    assert!(
        !super::residency_pull::pin_lapsed(&state, &IndexId::new("stale".to_string()), now, 0),
        "a zero window disables the lapse"
    );
}
