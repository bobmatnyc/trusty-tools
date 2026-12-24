//! Tests for `run_residency_sweep_tick` — the per-tick orchestration of the
//! usage-based resident-index cap (issue #2161).
//!
//! Why: `service::lazy_loader::residency::tests` covers the pure
//! selection/detach logic against bare structures with no `SearchAppState`.
//! This file covers the orchestration layer itself: reading `indexes.toml`,
//! cross-referencing it against the live registry, and the reindex-in-progress
//! guard — all of which require a real `SearchAppState`.
//!
//! Isolation: every test overrides `TRUSTY_DATA_DIR` to a private tempdir
//! (mirrors `warm_boot_tests.rs`) and is `#[serial_test::serial]` because
//! `TRUSTY_DATA_DIR` / `TRUSTY_MAX_RESIDENT_INDEXES` are shared process env
//! state.
//!
//! Test: `cargo test -p trusty-search -- residency_sweep`

use super::*;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::service::persistence::{save_index_registry_at, PersistedIndex};
use crate::service::reindex::{ReindexProgress, ReindexStatus};
use std::path::PathBuf;
use tokio::sync::RwLock as TokioRwLock;

/// Build a bare (no durable corpus) registered-style handle for `id`.
fn bare_handle(id: &str) -> IndexHandle {
    let index_id = IndexId::new(id.to_string());
    let root = PathBuf::from(format!("/tmp/residency-sweep-test-{id}"));
    let indexer = Arc::new(TokioRwLock::new(CodeIndexer::new(id, &root)));
    IndexHandle::bare(index_id, indexer, root)
}

fn entry(id: &str, last_queried: Option<u64>) -> PersistedIndex {
    PersistedIndex {
        id: id.to_string(),
        root_path: PathBuf::from(format!("/tmp/residency-sweep-test-{id}")),
        last_queried_unix: last_queried,
        ..Default::default()
    }
}

/// Point `TRUSTY_DATA_DIR` at a fresh tempdir and write `entries` to its
/// `indexes.toml`. Returns the tempdir (keep it alive for the test's duration).
fn isolate_and_seed_toml(entries: &[PersistedIndex]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    unsafe { std::env::set_var("TRUSTY_DATA_DIR", tmp.path()) };
    let path = crate::service::persistence::indexes_toml_path().expect("indexes_toml_path");
    save_index_registry_at(&path, entries).expect("seed indexes.toml");
    tmp
}

fn clear_env() {
    unsafe {
        std::env::remove_var("TRUSTY_DATA_DIR");
        std::env::remove_var("TRUSTY_MAX_RESIDENT_INDEXES");
    }
}

/// Build a state pinned to `tier`, so the tier-scaled default under test does
/// not depend on how much RAM the machine running the suite happens to have.
fn state_on_tier(tier: trusty_common::machine_tier::MemoryTier) -> SearchAppState {
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.machine_tier = tier;
    state
}

/// `TRUSTY_MAX_RESIDENT_INDEXES=off` is what disables the sweep since #6821 —
/// with it set, no resident index is ever parked, however many are registered.
#[tokio::test]
#[serial_test::serial]
async fn sweep_disabled_when_cap_is_off_parks_nothing() {
    clear_env();
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "off") };
    let entries = vec![
        entry("a", Some(1)),
        entry("b", Some(2)),
        entry("c", Some(3)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);

    // Degraded caps at 2, so without the `off` this would park one index.
    let state = state_on_tier(trusty_common::machine_tier::MemoryTier::Degraded);
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    for e in &entries {
        assert!(
            state.registry.get(&IndexId::new(e.id.clone())).is_some(),
            "'{}' must remain resident when the cap is off",
            e.id
        );
    }
    assert!(
        state.cold_store.is_empty(),
        "nothing should ever be parked when TRUSTY_MAX_RESIDENT_INDEXES=off"
    );
    clear_env();
}

/// The #6821 behaviour change, end to end through the tick: with
/// `TRUSTY_MAX_RESIDENT_INDEXES` unset the sweep now parks down to the machine
/// tier's default. Before #6821 this tick was a no-op and all three stayed
/// resident forever.
#[tokio::test]
#[serial_test::serial]
async fn sweep_parks_down_to_the_tier_default_when_the_env_var_is_unset() {
    clear_env();
    let entries = vec![
        entry("coldest", Some(100)),
        entry("warm", Some(200)),
        entry("hottest", Some(300)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);

    // Degraded's default is 2, so exactly the coldest of the three is parked.
    let state = state_on_tier(trusty_common::machine_tier::MemoryTier::Degraded);
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    for keep in ["hottest", "warm"] {
        assert!(
            state
                .registry
                .get(&IndexId::new(keep.to_string()))
                .is_some(),
            "'{keep}' is inside the Degraded tier default of 2 and must stay resident"
        );
    }
    assert!(
        state
            .registry
            .get(&IndexId::new("coldest".to_string()))
            .is_none(),
        "with no env var set, the tier default must now park the coldest index (#6821)"
    );
    assert!(
        state
            .cold_store
            .contains(&IndexId::new("coldest".to_string())),
        "the parked index must be discoverable in the cold store"
    );
    clear_env();
}

/// Core acceptance test: the sweep keeps exactly the top-N most-recently
/// searched resident indexes and parks the rest.
#[tokio::test]
#[serial_test::serial]
async fn sweep_keeps_top_n_by_recency_parks_rest() {
    clear_env();
    // c is hottest (300), b is mid (200), a is coldest (100).
    let entries = vec![
        entry("a", Some(100)),
        entry("b", Some(200)),
        entry("c", Some(300)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "2") };

    let state = SearchAppState::new(IndexRegistry::new());
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    assert!(
        state.registry.get(&IndexId::new("c".to_string())).is_some(),
        "hottest index 'c' must remain resident"
    );
    assert!(
        state.registry.get(&IndexId::new("b".to_string())).is_some(),
        "second-hottest index 'b' must remain resident"
    );
    assert!(
        state.registry.get(&IndexId::new("a".to_string())).is_none(),
        "coldest index 'a' must be cold-parked beyond the top-2 cap"
    );
    assert!(
        state.cold_store.contains(&IndexId::new("a".to_string())),
        "parked index must be discoverable in the cold store"
    );
    clear_env();
}

/// An index with a `Running` reindex must never be cold-parked, even if it
/// is the coldest candidate by recency — parking it would detach the
/// registry entry the in-flight reindex task is still mutating.
#[tokio::test]
#[serial_test::serial]
async fn sweep_never_parks_index_with_running_reindex() {
    clear_env();
    // "a" is coldest (would normally be parked first) but has an in-flight
    // reindex; "b" is hotter. Cap = 1 forces exactly one park decision.
    let entries = vec![entry("a", Some(100)), entry("b", Some(200))];
    let _tmp = isolate_and_seed_toml(&entries);
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "1") };

    let state = SearchAppState::new(IndexRegistry::new());
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    let running = Arc::new(ReindexProgress::new());
    running.status.store(ReindexStatus::Running);
    state
        .reindex_progress
        .insert(IndexId::new("a".to_string()), running);

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    assert!(
        state.registry.get(&IndexId::new("a".to_string())).is_some(),
        "an index with a Running reindex must never be parked"
    );
    assert!(
        !state.cold_store.contains(&IndexId::new("a".to_string())),
        "the guarded index must not appear in the cold store either"
    );
    clear_env();
}

/// #6957 regression: a reindex that starts AFTER the sweep's pre-park check
/// but BEFORE the registry detach must still abort the park.
///
/// Why this window exists at all: `cold_park_index_inner` runs
/// `persist_before_park` — a filesystem write of the HNSW snapshot — between
/// the sweep's single `reindex_progress` read and `registry.remove_and_get`.
/// A `POST /indexes/<id>/reindex` landing in that window inserts a `Running`
/// progress entry and spawns against the SAME `Arc<IndexHandle>`, so the
/// round-4 `Arc::ptr_eq` identity guard sees an undisturbed handle and the
/// detach succeeds mid-reindex. The reindex task then keeps writing
/// `handle.stages` on an `Arc` no later request can reach, and the first query
/// afterwards lazily rebuilds a fresh handle from the cold entry — the reindex
/// completes into nothing and its status is wedged forever.
///
/// What this drives: the `hook` seam fires inside the park, in exactly that
/// window, and inserts the `Running` progress a real HTTP handler would. The
/// late re-check must then abort with the registry entry intact and no
/// leftover cold-store record — the park must leave `id` exactly as it found
/// it, not half-parked.
///
/// Fails on origin/main (whose park has no late re-check): `'a' must still be
/// resident — the park had to abort when the reindex started mid-park (#6957)`.
#[tokio::test]
#[serial_test::serial]
async fn sweep_aborts_park_when_a_reindex_starts_inside_the_park_window() {
    clear_env();
    // "a" is coldest so it is the single park candidate at cap = 1; "b" stays.
    let entries = vec![entry("a", Some(100)), entry("b", Some(200))];
    let _tmp = isolate_and_seed_toml(&entries);
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "1") };

    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    // Precondition: the sweep's pre-park check sees nothing Running, so it
    // reaches the park. Without this the test would pass for the wrong reason.
    assert!(
        state.reindex_progress.is_empty(),
        "sanity: no reindex is in flight when the sweep starts"
    );

    let hook_state = Arc::clone(&state);
    run_residency_sweep_tick_inner(&state, move |id| {
        // What `reindex_report` does at the moment it accepts the request.
        let running = Arc::new(ReindexProgress::new());
        running.status.store(ReindexStatus::Running);
        hook_state.reindex_progress.insert(id.clone(), running);
    })
    .await;

    assert!(
        state.registry.get(&IndexId::new("a".to_string())).is_some(),
        "'a' must still be resident — the park had to abort when the reindex \
         started mid-park (#6957)"
    );
    assert!(
        !state.cold_store.contains(&IndexId::new("a".to_string())),
        "the aborted park must roll its own cold-store insertion back — 'a' in \
         both stores would let a later loader reap the entry from under it (#6957)"
    );
    assert!(
        state.registry.get(&IndexId::new("b".to_string())).is_some(),
        "sanity: 'b' was inside the cap and was never a park candidate"
    );
    clear_env();
}

/// #9027: a warm-all pin keeps an index resident past the cap for its window.
///
/// Why: warm-all promises a resident window; a sweep that parked the warmed
/// index two minutes later would undo it silently.
/// What: the tier-default case above, with the coldest index pinned — nothing
/// is parked.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn sweep_never_parks_a_warm_pinned_index() {
    clear_env();
    let entries = vec![
        entry("coldest", Some(100)),
        entry("warm", Some(200)),
        entry("hottest", Some(300)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);
    let state = state_on_tier(trusty_common::machine_tier::MemoryTier::Degraded);
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    state
        .warm
        .pin_for_test("coldest", std::time::Duration::from_secs(60));

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    assert!(
        state
            .registry
            .get(&IndexId::new("coldest".to_string()))
            .is_some(),
        "a pinned index must stay resident past the cap"
    );
    assert!(
        state.cold_store.is_empty(),
        "nothing else was beyond the cap"
    );
    clear_env();
}

/// #14094: a config pin (`resident_pin = true`) is durable. The tier-default
/// cap above, with the coldest index config-pinned: it ranks beyond the cap
/// and is still not parked. Fails before the fix: the cap filtered only
/// warm-all pins and parked `coldest`.
#[tokio::test]
#[serial_test::serial]
async fn sweep_never_parks_a_resident_pin_index() {
    clear_env();
    let mut coldest = entry("coldest", Some(100));
    coldest.resident_pin = true;
    let entries = vec![
        coldest,
        entry("mid", Some(200)),
        entry("hottest", Some(300)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);
    let state = state_on_tier(trusty_common::machine_tier::MemoryTier::Degraded);
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }

    run_residency_sweep_tick(&Arc::new(state.clone())).await;

    assert!(
        state
            .registry
            .get(&IndexId::new("coldest".to_string()))
            .is_some(),
        "a config-pinned index stays resident past the cap"
    );
    clear_env();
}

/// A queued embed job on a resident index; it ends when the guard drops.
fn queue_embed_job(state: &SearchAppState, id: &IndexId) -> crate::service::reindex::LiveJob {
    let handle = state.registry.get(id).expect("resident");
    crate::service::reindex::push_job(handle, Arc::new(ReindexProgress::new()), 1)
}

/// #14094: the cap sweep never parks an index with a queued embed job, and
/// parks it once the job has ended.
///
/// Fails before the fix: the sweep read `reindex_progress` alone.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn sweep_never_parks_an_index_with_a_queued_embed_job() {
    clear_env();
    let entries = vec![entry("cap-emb-a", Some(100)), entry("cap-emb-b", Some(200))];
    let _tmp = isolate_and_seed_toml(&entries);
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "1") };
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    let id = IndexId::new("cap-emb-a");
    let job = queue_embed_job(&state, &id);

    run_residency_sweep_tick(&state).await;
    assert!(
        state.registry.get(&id).is_some(),
        "an index with a queued embed job must never be parked"
    );
    assert!(!state.cold_store.contains(&id), "no cold entry either");

    drop(job);
    run_residency_sweep_tick(&state).await;
    assert!(
        state.registry.get(&id).is_none(),
        "parked once the job ended"
    );
    clear_env();
}

/// #14094: an embed job queued inside the park window, after the early check
/// and the pre-park save, still aborts the park.
///
/// What: the `hook` seam queues the job where #6957's test starts a reindex;
/// the late re-check must answer as the early one does.
/// Fails before the fix: the late re-check saw only a registered reindex.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn sweep_aborts_park_when_an_embed_job_is_queued_inside_the_park_window() {
    clear_env();
    let entries = vec![
        entry("late-emb-a", Some(100)),
        entry("late-emb-b", Some(200)),
    ];
    let _tmp = isolate_and_seed_toml(&entries);
    unsafe { std::env::set_var("TRUSTY_MAX_RESIDENT_INDEXES", "1") };
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    for e in &entries {
        state.registry.register(bare_handle(&e.id));
    }
    let job = Arc::new(std::sync::Mutex::new(None));
    let (hook_state, hook_job) = (Arc::clone(&state), Arc::clone(&job));
    run_residency_sweep_tick_inner(&state, move |id| {
        *hook_job.lock().expect("job slot") = Some(queue_embed_job(&hook_state, id));
    })
    .await;

    let id = IndexId::new("late-emb-a");
    assert!(
        job.lock().expect("job slot").is_some(),
        "premise: the park reached its late window"
    );
    assert!(
        state.registry.get(&id).is_some(),
        "a job queued during the park must abort it"
    );
    assert!(
        !state.cold_store.contains(&id),
        "the aborted park rolls its cold entry back"
    );
    clear_env();
}
