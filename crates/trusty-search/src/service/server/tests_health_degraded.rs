//! Health-honesty regression tests for issue #1870.
//!
//! Why: these tests landed in their own module (rather than joining
//! `tests_health.rs`) to keep that file under the 500-SLOC production cap —
//! it is not classified as a test file by the line-cap gate because its
//! basename does not end in `_test.rs`/`_tests.rs`, so adding these cases
//! there would have pushed it over the limit. Nothing was moved out of
//! `tests_health.rs`; this module is new.
//! What: covers the `/health` degraded-status path when a registered index's
//! durable corpus failed to open on warm-boot, plus the healthy-path guard.
//! Test: these tests.
use super::*;

/// Why (issue #1870): the daemon used to report `status: "ok"` even when a
/// registered index's durable redb corpus failed to open on warm-boot — a
/// silent, total search outage (every free-text query returns `[]`) that the
/// daemon self-certified as healthy. `/health` must instead report `degraded`
/// and surface a machine-readable count so downstream consumers that gate on
/// `/health` can detect the degradation.
/// What: registers an index and drives its stages to the exact state the
/// warm-boot classifier produces on a corpus-open failure
/// (`derive_warm_boot_stages` with `corpus_open_failed: true` → all lanes
/// `Failed`), then asserts `/health` downgrades `status` to `"degraded"`, sets
/// `warm_boot_degraded = true`, and reports `indexes_corpus_failed == 1`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_when_corpus_open_failed() {
    use crate::core::{
        indexer::CodeIndexer,
        registry::{IndexHandle, IndexId, IndexRegistry},
    };
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};
    use serde_json::Value;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();

    // A healthy index (all lanes non-failed) so we prove the count is scoped
    // to the broken one, not "any registered index".
    registry.register(IndexHandle::bare(
        IndexId::new("healthy"),
        Arc::new(RwLock::new(CodeIndexer::new("healthy", "/tmp/healthy"))),
        "/tmp/healthy".into(),
    ));

    // The #1870 index: registered, but its redb corpus failed to open on
    // warm-boot, so the classifier marks every lane Failed.
    let broken = registry.register(IndexHandle::bare(
        IndexId::new("apex-green"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "apex-green",
            "/tmp/apex-green",
        ))),
        "/tmp/apex-green".into(),
    ));
    {
        // #5927 fixture correction: this test simulates a corpus-open failure,
        // so it must set the flag that IS the corpus-open failure. Before
        // #5927 `indexes_corpus_failed` was derived from the stage lanes, so
        // stamping the stages alone was enough; it now reads this flag.
        let mut indexer = broken.indexer.write().await;
        indexer.corpus_open_failed = true;
    }
    {
        let mut stages = broken.stages.write().await;
        *stages = derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 47_946,
            hnsw_snapshot_ready: true,
            graph_node_count: 1_000,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: Some(crate::core::corpus::CorpusOpenFailure::FormatIncompatible),
        });
        assert!(
            stages.any_failed(),
            "precondition: broken index must have a failed lane"
        );
    }

    let state = Arc::new(SearchAppState::new(registry));
    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["status"], "degraded",
        "#1870: /health must NOT report 'ok' when a registered corpus failed to open"
    );

    let json: Value = serde_json::to_value(&resp).expect("serialize");
    let summary = &json["warmboot_summary"];
    assert_eq!(
        summary["indexes_corpus_failed"].as_u64(),
        Some(1),
        "#1870: exactly the one all-lanes-Failed index must be counted; json={json}"
    );
    assert_eq!(
        summary["warm_boot_degraded"].as_bool(),
        Some(true),
        "#1870: corpus-open failure must flip the machine-readable degraded flag"
    );
}

/// Why: the healthy path must stay `"ok"` — the #1870 downgrade is scoped to
/// indexes with a failed lane and must not regress the common case that
/// external probes (trusty-agents, `ensure_daemon_running`) depend on.
/// What: registers a single index left in its default (non-failed) stage state
/// and asserts `/health` still reports `status: "ok"`, `indexes_corpus_failed:
/// 0`, and does not spuriously set `warm_boot_degraded`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn health_stays_ok_when_no_corpus_failed() {
    use crate::core::{
        indexer::CodeIndexer,
        registry::{IndexHandle, IndexId, IndexRegistry},
    };
    use serde_json::Value;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("healthy"),
        Arc::new(RwLock::new(CodeIndexer::new("healthy", "/tmp/healthy"))),
        "/tmp/healthy".into(),
    ));

    let state = Arc::new(SearchAppState::new(registry));
    let resp = health_report(state).await;

    assert_eq!(resp["status"], "ok");
    let json: Value = serde_json::to_value(&resp).expect("serialize");
    let summary = &json["warmboot_summary"];
    assert_eq!(summary["indexes_corpus_failed"].as_u64(), Some(0));
    assert_eq!(summary["warm_boot_degraded"].as_bool(), Some(false));
}

/// Issue #3748 slice A: `warm_boot_degraded` must stop being sticky once the
/// deferred-embed catch-up queue drains cleanly — a boot that had no TCC
/// skip, no scan timeout, and no count drop, and whose one in-flight index
/// finished Ready, must recompute to `false` rather than staying frozen at
/// whatever `record_warm_boot_result` set (here: pre-seeded `true` to prove
/// the recompute actually changes it, not just confirms a default).
///
/// Why: before this fix, nothing ever re-derived the persisted
/// `warmboot_summary.warm_boot_degraded` after boot completion — a
/// transient/stale `true` (or one set for a since-resolved reason) would
/// have wedged `warm_boot_degraded: true` in every `/health` response for
/// the rest of the daemon's life, and trusty-review's context gate reads
/// exactly that field to decide whether to skip.
/// What: seeds `warmboot_summary` with `warm_boot_degraded = true` and
/// `indexes_skipped_tcc = 0` / `indexes_skipped_timeout = 0` (i.e. nothing
/// that should be permanently sticky), registers one healthy (Ready) index,
/// calls `recompute_warm_boot_degraded` directly, and asserts the persisted
/// flag flips to `false`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn warm_boot_degraded_recomputes_to_false_once_catch_up_drains_cleanly() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(
        IndexId::new("healthy-after-drain"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "healthy-after-drain",
            "/tmp/healthy-after-drain",
        ))),
        "/tmp/healthy-after-drain".into(),
    ));
    {
        let mut stages = handle.stages.write().await;
        stages.semantic.status = crate::core::registry::StageStatus::Ready;
        stages.graph.status = crate::core::registry::StageStatus::Ready;
    }

    let state = Arc::new(SearchAppState::new(registry));
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.warm_boot_degraded = true;
        summary.indexes_skipped_tcc = 0;
        summary.indexes_skipped_timeout = 0;
    }

    super::health::recompute_warm_boot_degraded(&state);

    let summary = state.warmboot_summary.lock().expect("lock").clone();
    assert!(
        !summary.warm_boot_degraded,
        "recompute must clear a stale warm_boot_degraded once no genuine \
         cause (tcc/timeout/count/failed-stage) remains"
    );
}

/// Issue #3748 slice A: a deferred-embed pass that genuinely FAILED (issue
/// #928's `semantic = Failed`) must keep `warm_boot_degraded = true` through
/// the recompute — the fix must never weaken a real degraded signal.
///
/// Why: this is the explicit non-goal call-out from the issue: "an index
/// that failed its embed pass must still count as degraded".
/// What: registers an index with `stages.semantic = Failed`, seeds
/// `warmboot_summary` with `warm_boot_degraded = false` and no tcc/timeout
/// skips (proving the Failed stage ALONE drives the result, not a
/// pre-existing sticky value), calls `recompute_warm_boot_degraded`, and
/// asserts the flag is `true`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn warm_boot_degraded_recompute_keeps_a_genuinely_failed_embed_degraded() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageState};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(
        IndexId::new("failed-embed-3748"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "failed-embed-3748",
            "/tmp/failed-embed-3748",
        ))),
        "/tmp/failed-embed-3748".into(),
    ));
    {
        let mut stages = handle.stages.write().await;
        stages.semantic = StageState::failed("injected embed failure for test".to_string());
    }

    let state = Arc::new(SearchAppState::new(registry));
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.warm_boot_degraded = false;
        summary.indexes_skipped_tcc = 0;
        summary.indexes_skipped_timeout = 0;
    }

    super::health::recompute_warm_boot_degraded(&state);

    let summary = state.warmboot_summary.lock().expect("lock").clone();
    assert!(
        summary.warm_boot_degraded,
        "a genuinely failed embed pass must still count as degraded after recompute (#3748)"
    );
}

/// Issue #3748 slice A: an index whose semantic (or graph) stage is merely
/// `InProgress` — i.e. still catching up, not failed and not skipped — must
/// NOT be treated as degraded by the recompute. This is the "tail-blocked"
/// case: once every OTHER index is Ready and only the final (largest) job is
/// still embedding, `warm_boot_degraded` must already read `false` (assuming
/// no genuine tcc/timeout/count/failure cause), because
/// `indexes_component_catch_up_in_progress` was never one of the flag's
/// inputs to begin with.
///
/// Why: documents/pins the "flip earlier" design decision described in
/// `recompute_warm_boot_degraded`'s doc comment — no separate "tail-blocked"
/// carve-out was needed because InProgress was never a degraded input.
/// What: registers an index with `stages.semantic = InProgress`, seeds a
/// clean `warmboot_summary` (no tcc/timeout skips, `warm_boot_degraded =
/// false`), recomputes, and asserts the flag stays `false`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn recompute_does_not_flag_an_in_progress_tail_job_as_degraded() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(
        IndexId::new("tail-blocked-3748"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "tail-blocked-3748",
            "/tmp/tail-blocked-3748",
        ))),
        "/tmp/tail-blocked-3748".into(),
    ));
    {
        let mut stages = handle.stages.write().await;
        stages.semantic.status = crate::core::registry::StageStatus::InProgress;
    }

    let state = Arc::new(SearchAppState::new(registry));
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.warm_boot_degraded = false;
        summary.indexes_skipped_tcc = 0;
        summary.indexes_skipped_timeout = 0;
    }

    super::health::recompute_warm_boot_degraded(&state);

    let summary = state.warmboot_summary.lock().expect("lock").clone();
    assert!(
        !summary.warm_boot_degraded,
        "an InProgress (still embedding) tail job must not read as degraded (#3748)"
    );
}

/// Issue #3706: `overall_status` used to only inspect
/// `indexes_corpus_failed` and the watcher-network-degraded count, ignoring
/// the other three conditions `warm_boot_degraded` itself aggregates (see
/// its doc comment in `state.rs`) — a TCC/FDA denial. A daemon that skipped
/// loading a volume purely because of a TCC denial had
/// `warm_boot_degraded: true` in the JSON body, yet the top-level `status`
/// field consumers actually gate on (`HealthResponse::is_serving` in
/// trusty-review, `status != "ok"` monitors) still read `"ok"`.
/// What: seeds `warmboot_summary.indexes_skipped_tcc = 1` and
/// `warm_boot_degraded = true` (exactly what `record_warm_boot_result` would
/// have set at boot for a pure TCC-denial boot, with zero corpus failures
/// and zero timeouts), registers one healthy index so `indexes_corpus_failed`
/// stays `0`, and asserts `/health` still reports `status: "degraded"`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_when_tcc_skip_recorded() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("healthy"),
        Arc::new(RwLock::new(CodeIndexer::new("healthy", "/tmp/healthy"))),
        "/tmp/healthy".into(),
    ));

    let state = Arc::new(SearchAppState::new(registry));
    // #12365: the count is read from the live probe-skip cohort, so park the
    // skipped entry the boot would have parked (as #4250 did for timeouts).
    state
        .cold_store
        .park_probe_skipped(vec![crate::service::persistence::PersistedIndex::new(
            "probe-skipped".to_string(),
            std::path::PathBuf::from("/tmp/probe-skipped"),
        )]);
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.indexes_skipped_tcc = 1;
        summary.warm_boot_degraded = true;
    }

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["status"], "degraded",
        "#3706: /health must report 'degraded' when warm_boot_degraded is true \
         from a TCC skip alone, even though indexes_corpus_failed is 0"
    );
}

/// Issue #3706: same gap as `health_reports_degraded_when_tcc_skip_recorded`
/// but for the scan-timeout condition (`indexes_skipped_timeout > 0`, issue
/// #1091) — the second of the three previously-ignored inputs.
/// What: parks a timed-out index and asserts `/health` reports
/// `status: "degraded"` while it is still down, with one healthy index
/// registered so `indexes_corpus_failed` stays `0`.
///
/// #4250 changed the SETUP, not the assertion. This test used to set
/// `indexes_skipped_timeout = 1` with an empty cold store — a state the daemon
/// cannot actually be in, since `record_warm_boot_result` writes that counter
/// and `park_if_parkable` parks the entry in the same warm boot (#4087 parks
/// every `TimedOut` outcome). Now that the counter is derived from the live
/// cohort rather than frozen at boot, the old setup asserted that a daemon with
/// nothing wrong must report degraded. Parking a real timed-out entry restores
/// the scenario the test is named for and keeps the original assertion intact.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_when_scan_timeout_recorded() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("healthy"),
        Arc::new(RwLock::new(CodeIndexer::new("healthy", "/tmp/healthy"))),
        "/tmp/healthy".into(),
    ));

    let state = Arc::new(SearchAppState::new(registry));
    // #4250: a real scan timeout parks the index (#4087) as well as bumping the
    // counter. Reproduce both halves.
    state.cold_store.park_if_parkable(
        crate::service::persistence::PersistedIndex {
            id: "timed-out".to_string(),
            ..Default::default()
        },
        crate::service::warm_boot::BoundedRestoreOutcome::TimedOut,
    );
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.indexes_skipped_timeout = 1;
        summary.warm_boot_degraded = true;
    }

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["status"], "degraded",
        "#3706: /health must report 'degraded' when warm_boot_degraded is true \
         from a scan timeout alone, even though indexes_corpus_failed is 0"
    );
    assert_eq!(
        resp["warmboot_summary"]["indexes_skipped_timeout"], 1,
        "#4250: the reported count must be the live cohort, so it falls as \
         indexes are recovered instead of staying frozen at the boot value"
    );
}

/// Issue #3706: same gap as the two tests above but for the mass-index-loss
/// condition (`indexes_loaded` below 80% of the prior-known count) — the
/// third of the three previously-ignored inputs.
/// What: sets `state.prior_index_count = 10` and registers only 2 handles
/// (2 < 10 * 80%), which is exactly the live signal
/// `recompute_warm_boot_degraded` itself re-derives as `degraded_by_count`
/// — so the assertion holds regardless of whether the deferred-embed-epoch
/// recompute happens to fire during this call. Seeds `warm_boot_degraded =
/// true` (what `record_warm_boot_result` would have set at boot) and asserts
/// `/health` reports `status: "degraded"` even though `indexes_corpus_failed`
/// stays `0` (neither registered handle has a failed stage).
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_on_mass_index_loss() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    for name in ["survivor-1", "survivor-2"] {
        registry.register(IndexHandle::bare(
            IndexId::new(name),
            Arc::new(RwLock::new(CodeIndexer::new(name, "/tmp/does-not-exist"))),
            "/tmp/does-not-exist".into(),
        ));
    }

    let state = Arc::new(SearchAppState::new(registry));
    state.prior_index_count.store(10, Ordering::Relaxed);
    {
        let mut summary = state.warmboot_summary.lock().expect("lock");
        summary.warm_boot_degraded = true;
    }

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["status"], "degraded",
        "#3706: /health must report 'degraded' on mass index loss (loaded < 80% \
         of prior), even though indexes_corpus_failed is 0"
    );
}

/// Issue #3706: the widened `overall_status` gate must not report degraded
/// unconditionally — a boot with none of the four `warm_boot_degraded`
/// inputs set (no TCC skip, no timeout, no corpus failure, no count drop)
/// and no watcher-network degradation must still report `status: "ok"`.
/// What: registers a single healthy index with a fresh `SearchAppState`
/// (every `warmboot_summary` field at its zero/false default) and asserts
/// `/health` reports `status: "ok"`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_status_stays_ok_when_no_warm_boot_degraded_condition_holds() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("healthy"),
        Arc::new(RwLock::new(CodeIndexer::new("healthy", "/tmp/healthy"))),
        "/tmp/healthy".into(),
    ));

    let state = Arc::new(SearchAppState::new(registry));

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["status"], "ok",
        "#3706: folding warm_boot_degraded into overall_status must not report \
         'degraded' when none of its inputs are set"
    );
}

/// Regression guard for the false-green half of issue #4680.
///
/// Why: a production daemon served nothing from 221 of its 222 indexes for 44
/// days while `/health` reported `status: "ok"`, `warm_boot_degraded: false`,
/// `indexes_loaded: 222/222`. Every existing signal was structurally blind to
/// it — `indexes` and `indexes_loaded` count registered SLOTS, not populated
/// ones, and `indexes_corpus_failed` keys off `stages.any_failed()`, which a
/// stuck index never trips: it is indefinitely, falsely, `"walking"`. The
/// operator had nothing to poll. Against the pre-fix implementation this test
/// fails on both assertions (`status` is `"ok"`, and the field does not exist).
/// What: registers one index in the exact production-stuck shape — lexical
/// `InProgress` with `WalkDiagnostics` never touched — and asserts `/health`
/// both counts it and downgrades the top-level status that `status != "ok"`
/// monitors gate on.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_for_a_stuck_never_walked_index() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(
        IndexId::new("stuck-4680"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "stuck-4680",
            "/tmp/stuck-4680",
        ))),
        "/tmp/stuck-4680".into(),
    ));
    {
        // What `derive_warm_boot_stages` stamps for a restored, empty corpus.
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::InProgress;
    }
    // `walk_diagnostics` is left at its default — no walk has ever run.

    let state = Arc::new(SearchAppState::new(registry));

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["indexes_stuck_empty"], 1,
        "#4680: an index claiming 'walking' with no walk ever driven must be counted"
    );
    assert_eq!(
        resp["status"], "degraded",
        "#4680: /health must not self-certify as healthy while an index is \
         stuck at zero chunks with a frozen stage surface"
    );
}

/// Why: the #4680 stuck count must not fire for an index that has genuinely
/// been walked — including one whose walk legitimately found zero indexable
/// files. Without this, a corpus that is correctly empty would pin the daemon
/// at `degraded` forever, and the signal would be worthless.
/// What: the same `InProgress` lexical lane, but with `last_walk_started_at`
/// set as the reindex runner sets it. Asserts the count stays 0 and the status
/// stays `"ok"`.
///
/// #5336 fixture correction: the assertion "an in-flight reindex must not
/// degrade the daemon's status" needs an in-flight reindex, and stamping
/// `last_walk_started_at` is not one — the runner also holds the index's
/// mutual-exclusion permit for the whole walk, and this fixture held nothing.
/// It was, exactly, an abandoned walk. The permit is now held so the fixture
/// matches its own claim; without it the index is `stuck_mid_walk`, which is
/// what `health_reports_degraded_for_an_abandoned_mid_walk_index` asserts.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_does_not_flag_a_walked_index_as_stuck() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let id = IndexId::new("walking-4680");
    let handle = registry.register(IndexHandle::bare(
        id.clone(),
        Arc::new(RwLock::new(CodeIndexer::new(
            "walking-4680",
            "/tmp/walking-4680",
        ))),
        "/tmp/walking-4680".into(),
    ));
    {
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::InProgress;
    }
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-03T00:00:00Z".to_owned());
    }
    let _driver = crate::service::reindex::index_semaphore(&id)
        .acquire_owned()
        .await
        .expect("per-index semaphore is never closed");

    let state = Arc::new(SearchAppState::new(registry));

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["indexes_stuck_empty"], 0,
        "#4680: a genuinely in-flight walk is not a stuck index"
    );
    assert_eq!(
        resp["status"], "ok",
        "#4680: an in-flight reindex must not degrade the daemon's status"
    );
}

/// THE false-positive guard for #5336, and the assertion that matters most: a
/// reindex that is genuinely running must never be reported as stuck.
///
/// Why: the detector's whole value is telling "a walk is running" from "the
/// stage says a walk is running and nothing is". Get that wrong in this
/// direction and every long reindex on the box reads as broken, `/health` sits
/// permanently at `degraded`, and the signal is worse than none. The fixture
/// reproduces what `runner::run_reindex` holds mid-walk: the per-index permit
/// (taken before it flips the stage, released only when the task returns),
/// lexical `InProgress`, and a stamped `last_walk_started_at`.
/// What: asserts the count is 0 and the status stays `"ok"` while the permit is
/// held, then drops the permit and asserts the SAME registry now reports the
/// index as stuck — so the test proves the permit is what the detector keys on,
/// not some other difference between the two fixtures.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_does_not_flag_an_in_flight_reindex_as_stuck_mid_walk() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let id = IndexId::new("live-reindex-5336");
    let handle = registry.register(IndexHandle::bare(
        id.clone(),
        Arc::new(RwLock::new(CodeIndexer::new(
            "live-reindex-5336",
            "/tmp/live-reindex-5336",
        ))),
        "/tmp/live-reindex-5336".into(),
    ));
    {
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::InProgress;
        stages.lexical.started_at = Some("2026-08-11T00:00:00Z".to_owned());
    }
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-11T00:00:00Z".to_owned());
    }

    let state = Arc::new(SearchAppState::new(registry));

    let driver = crate::service::reindex::index_semaphore(&id)
        .acquire_owned()
        .await
        .expect("per-index semaphore is never closed");
    let running = health_report(Arc::clone(&state)).await;
    assert_eq!(
        running["indexes_stuck_mid_walk"], 0,
        "#5336: a reindex holding this index's permit is doing the work the \
         stage claims — it must never be counted as stuck"
    );
    assert_eq!(
        running["status"], "ok",
        "#5336: a live multi-minute reindex must not pin /health at degraded"
    );

    // Same registry, same stages, same walk timestamp — only the driver is gone.
    drop(driver);
    let abandoned = health_report(Arc::clone(&state)).await;
    assert_eq!(
        abandoned["indexes_stuck_mid_walk"], 1,
        "#5336: with no task holding the permit, the identical stage surface is \
         an abandoned walk — proving the detector keys on driver liveness"
    );
}

/// Regression guard for the reported half of #5336: a walk that started and was
/// then abandoned is counted and degrades the daemon.
///
/// Why: `ReindexTerminationGuard` marks the `ReindexProgress` `Failed` and emits
/// an SSE error when the reindex task panics or is cancelled, but it never
/// touches `handle.stages`. The lexical lane is left at `InProgress` forever,
/// which `lifecycle_status` renders as `"walking"` — byte-for-byte what a live
/// reindex looks like. #4680's `indexes_stuck_empty` cannot see it: that
/// predicate requires `last_walk_started_at` to be `None`, and this walk
/// stamped it. Against the pre-fix implementation this test fails on both
/// assertions (`status` is `"ok"`, and the field does not exist).
/// What: registers the observed shape — lexical `InProgress`, walk timestamp
/// stamped, no task holding the index permit — and asserts `/health` counts it
/// and downgrades the status that `status != "ok"` monitors gate on. Also
/// asserts `indexes_stuck_empty` stays 0, so the two counters partition rather
/// than double-count.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_reports_degraded_for_an_abandoned_mid_walk_index() {
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(
        IndexId::new("abandoned-5336"),
        Arc::new(RwLock::new(CodeIndexer::new(
            "abandoned-5336",
            "/tmp/abandoned-5336",
        ))),
        "/tmp/abandoned-5336".into(),
    ));
    {
        // What `reset_stages_for_reindex` stamps, left frozen by a task that
        // died before any terminal transition.
        let mut stages = handle.stages.write().await;
        stages.lexical.status = StageStatus::InProgress;
        stages.lexical.started_at = Some("2026-08-11T00:00:00Z".to_owned());
    }
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-11T00:00:00Z".to_owned());
    }

    let state = Arc::new(SearchAppState::new(registry));

    let resp = health_report(Arc::clone(&state)).await;

    assert_eq!(
        resp["indexes_stuck_mid_walk"], 1,
        "#5336: a walk that started and has no driver left must be counted"
    );
    assert_eq!(
        resp["indexes_stuck_empty"], 0,
        "#5336: the two stuck predicates partition on walk_started — a started \
         walk belongs to exactly one of them"
    );
    assert_eq!(
        resp["status"], "degraded",
        "#5336: /health must not self-certify as healthy while an index is \
         frozen at 'walking' with nothing driving it"
    );
}

/// #12587 AC4/AC5: `/health` reports, live, how many probe-skipped roots sit on
/// an external volume, separate from `indexes_skipped_tcc`. A stall on the boot
/// volume counts in the second and never in the first, so a consumer can name
/// Full Disk Access only for the external one.
/// What: parks one probe-skipped entry under `/Volumes` and one on a local
/// path; asserts `indexes_skipped_tcc == 2` and `indexes_skipped_external == 1`.
/// Test: this IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn health_counts_only_external_probe_skips_as_external() {
    use crate::core::registry::IndexRegistry;
    use crate::service::persistence::PersistedIndex;
    use std::sync::Arc;

    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    state.cold_store.park_probe_skipped(vec![
        PersistedIndex::new("external-12587", "/Volumes/ExternalSSD-12587/project"),
        PersistedIndex::new("local-12587", "/nonexistent-12587/local-project"),
    ]);

    let resp = health_report(Arc::clone(&state)).await;
    let json = serde_json::to_value(&resp).expect("serialize");
    let summary = &json["warmboot_summary"];
    assert_eq!(summary["indexes_skipped_tcc"].as_u64(), Some(2), "{json}");
    assert_eq!(
        summary["indexes_skipped_external"].as_u64(),
        Some(1),
        "only the /Volumes root is external: {json}"
    );
}
