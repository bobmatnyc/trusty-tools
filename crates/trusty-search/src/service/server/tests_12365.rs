//! #12365 — an index a warm-boot probe stall parked cold loads once its volume
//! answers, and `/health` stops calling it skipped.
//!
//! Why: the boot half (`commands::start::tests_12365`) proves the entry is
//! parked rather than dropped. These tests drive the request half against a
//! real colocated corpus: a still-stalled root must answer a retryable 503
//! without failing the entry, and the first request after the stall clears
//! must load it.
//! Test: this file.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;

use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::warm_boot::stall_probe::StallProbe;

/// Daemon state with a mock embedder, which the cold-load path requires.
async fn mock_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// A colocated entry, so the restore finds its corpus under the root.
fn colocated_entry(id: &str, root: PathBuf) -> PersistedIndex {
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    entry
}

/// Why (#12365): a request against a still-stalled volume must neither hang
/// nor fail the entry for good, and the first request after the volume answers
/// must load it — no restart.
/// What: parks a probe-skipped entry, hangs its probe, and asserts two
/// requests answer `503 index_loading` (the second at once, with no second
/// probe thread) while the entry stays parked and not failed. Then releases
/// the stall and asserts the next request loads the index.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn probe_skipped_index_waits_for_its_volume_then_loads() {
    // SAFETY: `#[serial]` with every other env mutator.
    unsafe { std::env::set_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS", "1") };
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12365-stall-");
    let id = IndexId::new("probe-skipped-12365".to_string());
    state
        .cold_store
        .park_probe_skipped(vec![colocated_entry(&id.0, root.clone())]);

    let stall = StallProbe::stalling(&root);
    for attempt in 0..2 {
        let started = Instant::now();
        let Err((status, body)) = super::index_resolve::resolve_or_load_index(&state, &id).await
        else {
            panic!("attempt {attempt}: a stalled root must not load");
        };
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "attempt {attempt}");
        assert_eq!(
            body["error"], "index_loading",
            "attempt {attempt}: {}",
            body.0
        );
        assert_eq!(body["retryable"], true, "attempt {attempt}");
        // #14256: the message blames the volume, not a load that is not running.
        let message = body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("volume still does not answer"),
            "{message}"
        );
        assert!(message.contains("Retry after"), "{message}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "attempt {attempt}: the re-probe is bounded by the probe deadline"
        );
    }
    assert!(!state.cold_store.is_failed(&id), "a stall is not a failure");
    assert!(state.cold_store.is_probe_skipped(&id), "still parked");
    drop(stall);

    // The released probe thread clears its in-flight mark within a few ms;
    // until then a request answers 503 at once, so poll with a bound.
    let deadline = Instant::now() + Duration::from_secs(10);
    let loaded = loop {
        match super::index_resolve::resolve_or_load_index(&state, &id).await {
            Ok(handle) => break handle,
            Err((_, body)) if Instant::now() < deadline => {
                assert_eq!(body["error"], "index_loading", "{}", body.0);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err((_, body)) => panic!("the index never loaded after the stall cleared: {}", body.0),
        }
    };
    // SAFETY: as above.
    unsafe { std::env::remove_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS") };

    assert_eq!(loaded.id, id);
    assert!(state.registry.get(&id).is_some(), "the index is resident");
    assert!(
        !state.cold_store.contains(&id),
        "the load consumed the entry"
    );
}

/// Why (#12365): `/health` must not keep reporting an index as skipped, or
/// the daemon as degraded, once that index loaded.
/// What: parks a probe-skipped entry with the boot's summary (`tcc = 1`,
/// degraded), checks `/health` reports it, loads the index, and checks both
/// fields clear.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn health_clears_the_probe_skip_once_the_index_loads() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12365-health-");
    let id = IndexId::new("probe-skipped-health-12365".to_string());
    state
        .cold_store
        .park_probe_skipped(vec![colocated_entry(&id.0, root)]);
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.indexes_skipped_tcc = 1;
        summary.warm_boot_degraded = true;
    }

    let before = super::health::health_report(Arc::clone(&state)).await;
    assert_eq!(before["warmboot_summary"]["indexes_skipped_tcc"], 1);
    assert_eq!(before["warmboot_summary"]["warm_boot_degraded"], true);

    super::index_resolve::resolve_or_load_index(&state, &id)
        .await
        .expect("the volume answers, so the index loads");

    let after = super::health::health_report(Arc::clone(&state)).await;
    assert_eq!(
        after["warmboot_summary"]["indexes_skipped_tcc"], 0,
        "a loaded index is no longer skipped"
    );
    assert_eq!(
        after["warmboot_summary"]["warm_boot_degraded"], false,
        "nothing else is degraded, so the flag clears"
    );
}

/// Why (#12365 round 2): the re-probe's error arm. A TCC-denied root answers
/// the stat (with an error) but cannot be restored; the entry must fail once
/// and move to `indexes_failed`, not stay parked and re-probed forever.
/// What: parks a probe-skipped entry whose root does not exist (the stat
/// answers `ENOENT`, as a TCC denial answers `EPERM`), requests it, and
/// asserts `index_restore_failed`, `is_failed`, an empty probe-skip cohort,
/// and `/health` moving the signal to `indexes_failed`.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn probe_skipped_index_that_answers_but_cannot_restore_fails_once() {
    let state = mock_state().await;
    let (_dir, base) = super::test_support::allowlisted_index_root("ts-12365-denied-");
    let id = IndexId::new("probe-skipped-denied-12365".to_string());
    state
        .cold_store
        .park_probe_skipped(vec![colocated_entry(&id.0, base.join("denied"))]);
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.indexes_skipped_tcc = 1;
        summary.warm_boot_degraded = true;
    }

    let Err((status, body)) = super::index_resolve::resolve_or_load_index(&state, &id).await else {
        panic!("a root that cannot be restored must not load");
    };
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "index_restore_failed", "{}", body.0);
    assert!(state.cold_store.is_failed(&id), "the entry failed once");
    assert_eq!(state.cold_store.probe_skipped_len(), 0, "no longer parked");

    let health = super::health::health_report(Arc::clone(&state)).await;
    assert_eq!(health["warmboot_summary"]["indexes_failed"], 1);
    assert_eq!(health["warmboot_summary"]["indexes_skipped_tcc"], 0);
}

/// Why (#12365 round 3): the rescan's error arm. A held root whose stat
/// answers with an error (TCC `EPERM`, `ENOENT`) was scanned as "empty" and
/// cleared, so `/health` dropped the skip and the degraded flag with nothing
/// parked and nothing failed.
/// What: holds a root that does not exist, runs one recovery pass, and asserts
/// nothing cleared, the root is still held and counted, and `/health` still
/// reports it as skipped and degraded.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn skipped_root_whose_stat_errors_stays_held() {
    let state = mock_state().await;
    let (_dir, base) = super::test_support::allowlisted_index_root("ts-12365-rescan-err-");
    let root = base.join("absent-volume");
    state.cold_store.park_skipped_roots(vec![root.clone()]);
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.indexes_skipped_tcc = 1;
        summary.warm_boot_degraded = true;
    }

    let cleared = crate::service::skipped_root_recovery::recover_skipped_roots(&state).await;

    assert_eq!(cleared, 0, "a scan that errored must not clear the root");
    assert_eq!(state.cold_store.skipped_roots(), vec![root], "still held");
    assert_eq!(state.cold_store.probe_skipped_len(), 1, "still counted");
    let health = super::health::health_report(Arc::clone(&state)).await;
    assert_eq!(health["warmboot_summary"]["indexes_skipped_tcc"], 1);
    assert_eq!(health["warmboot_summary"]["warm_boot_degraded"], true);
}
