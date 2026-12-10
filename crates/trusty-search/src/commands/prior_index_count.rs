//! Prior-boot loaded-index-count persistence and warm-boot summary helpers (issue #873).
//!
//! Why: extracted from `commands/start.rs` to keep that file under the
//! 500-line cap allowlist budget. Persisting the prior count lets the daemon
//! detect a large drop in loaded indexes on the NEXT boot and say so.
//! #12587: the drop warning names Full Disk Access only when a skipped root is
//! on an external volume; otherwise it names no permission cause.
//! What: `prior_index_count_path` (file location), `save_prior_index_count`
//! (write), `load_prior_index_count` (read, public),
//! `record_warm_boot_result` (write WarmBootSummary + emit warnings).
//! Test: write-then-read round-trip in `commands/start.rs` tests via the
//! public `load_prior_index_count` function.

/// Path to the file that persists the prior-boot loaded index count (issue #873).
///
/// Why: a boot that loads far fewer indexes than the last one is a silent
/// regression (#873). Persisting the prior count lets the daemon detect the
/// drop on the NEXT boot and warn.
/// What: `<daemon_dir>/prior_index_count.txt` — a single ASCII decimal line.
/// Test: `save_prior_index_count` / `load_prior_index_count` round-trip.
pub(crate) fn prior_index_count_path() -> Option<std::path::PathBuf> {
    crate::service::daemon::daemon_lock_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("prior_index_count.txt")))
}

/// Write the loaded index count to disk for comparison on the next boot.
///
/// Why (issue #873): the prior count is used by `restore_indexes` to detect
/// when a large fraction of indexes was skipped.
/// What: writes `count\n` to `prior_index_count.txt` in the daemon data dir.
/// Best-effort: failures are logged at debug level and do not abort warm-boot.
/// Test: `save_prior_index_count` / `load_prior_index_count` write-read roundtrip.
pub(crate) fn save_prior_index_count(count: usize) {
    let Some(path) = prior_index_count_path() else {
        return;
    };
    let content = format!("{count}\n");
    if let Err(e) = std::fs::write(&path, content) {
        tracing::debug!(
            "warm-boot: could not save prior index count to {}: {e}",
            path.display()
        );
    }
}

/// Read the prior-boot loaded index count from disk (issue #873).
///
/// Why: called at daemon startup to load the prior count before warm-boot
/// so `restore_indexes` can detect a large drop.
/// What: reads `prior_index_count.txt`; returns `0` when absent or unparseable.
/// Test: write then read roundtrip in the `tests` submodule of `commands/start.rs`.
pub(crate) fn load_prior_index_count() -> usize {
    let Some(path) = prior_index_count_path() else {
        return 0;
    };
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0)
}

/// Write the WarmBootSummary onto `state`, warn when the loaded count dropped
/// below 80% of the prior count, and persist the new count for the next boot
/// (issues #873, #993).
///
/// Why: factored out of `restore_indexes` in `commands/start.rs` to keep that
/// file under the line-cap allowlist budget. Gathers the three counter-update
/// concerns (summary write, FDA warning, count save) into one callable.
/// What: writes `WarmBootSummary` to `state.warmboot_summary`, emits
/// `tracing::error!` when `total < prior * 80%`, persists
/// `total` via `save_prior_index_count`, and updates `state.prior_index_count`.
/// #12587: reads the probe-skipped roots on an external volume from
/// `state.cold_store` (parked before this runs) into
/// `indexes_skipped_external`. Only a non-zero count names Full Disk Access, in
/// its own error line; [`count_drop_cause`] picks the drop line's cause.
/// `indexes_lazy` is stored in the summary and reflects the count at warm-boot
/// completion; the health handler re-reads from `cold_store.len()` live so the
/// value decreases as lazy loads occur.
/// `total_skipped_unapproved` (#5926) counts entries the allowlist gate excluded
/// before restore ever ran. It degrades the boot on its own AND redirects the
/// 80%-of-prior message to the allowlist.
/// Test: covered indirectly by the warm-boot integration tests in `start.rs`;
/// `warmboot_summary_unapproved_sets_degraded_flag`,
/// `count_drop_without_an_external_skip_names_no_permission_cause`,
/// `external_volume_skip_names_full_disk_access` below.
pub(crate) fn record_warm_boot_result(
    state: &crate::service::SearchAppState,
    total: usize,
    total_skipped_tcc: usize,
    total_skipped_timeout: usize,
    indexes_lazy: usize,
    total_skipped_unapproved: usize,
) {
    let prior_count = state
        .prior_index_count
        .load(std::sync::atomic::Ordering::Relaxed);
    let degraded_by_tcc = total_skipped_tcc > 0;
    // Issue #1091: scan timeouts must also set warm_boot_degraded so monitors
    // can distinguish "timed-out index (0 chunks)" from "healthy empty index".
    let degraded_by_timeout = total_skipped_timeout > 0;
    // #5926: an allowlist exclusion is a real drop in served indexes and must
    // raise the same machine-readable signal as a TCC denial or a timeout.
    let degraded_by_unapproved = total_skipped_unapproved > 0;
    // Single source of truth for the 80%-of-prior threshold (issue #873 review nit).
    let degraded_by_count = prior_count > 0 && total < prior_count * 4 / 5;
    let warm_boot_degraded =
        degraded_by_tcc || degraded_by_timeout || degraded_by_unapproved || degraded_by_count;
    // #12587: the probe-skipped roots were parked before this runs; only those
    // on an external volume may be attributed to Full Disk Access.
    let skipped_external = state.cold_store.probe_skipped_external_len();

    if let Ok(mut summary) = state.warmboot_summary.lock() {
        *summary = crate::service::server::WarmBootSummary {
            indexes_loaded: total,
            indexes_skipped_tcc: total_skipped_tcc,
            indexes_skipped_external: skipped_external,
            indexes_skipped_timeout: total_skipped_timeout,
            indexes_skipped_unapproved: total_skipped_unapproved,
            warm_boot_degraded,
            // Issue #993: stored at boot-completion; health handler re-reads
            // from cold_store.len() live so it decreases as lazy loads happen.
            indexes_lazy,
            // Issue #1106: stored at boot-completion as 0; health handler
            // re-reads from cold_store.failed_len() live so it increases as
            // restore failures are recorded during the daemon's lifetime.
            indexes_failed: 0,
            // Issue #1870: stored at boot-completion as 0; the health handler
            // recomputes both live every poll — the corpus count from each
            // indexer's `corpus_open_failed` flag and the lane count from
            // `stages.any_failed()` (#5927) — so neither stored value is read.
            indexes_corpus_failed: 0,
            indexes_stage_failed: 0,
            // Issue #1870 review follow-up: same rationale — the health
            // handler recomputes this live every poll; the stored value here
            // is never read.
            indexes_health_scan_skipped: 0,
        };
    }

    // Issue #1091: emit error! (not just warn!) when scan timeouts occurred so
    // this is visible without trace-level logging. The individual per-index
    // warn! logs in `restore_one_index_bounded` identify which indexes timed out;
    // this error! surfaces the aggregate on /health and in log aggregators.
    if degraded_by_timeout {
        tracing::error!(
            loaded = total,
            skipped_timeout = total_skipped_timeout,
            "warm-boot DEGRADED: {total_skipped_timeout} index(es) TIMED OUT during restore \
             and were NOT loaded. These indexes are missing from search results and /health. \
             The skipped indexes may have been on a slow or temporarily inaccessible filesystem. \
             Increase TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS (default 10s) if the filesystem is \
             legitimately slow, or investigate the per-index warn! logs above for root causes. \
             (issue #1091)"
        );
    }

    // #5926: the allowlist gate gets its own error line, and it must be emitted
    // whether or not the drop also crossed the 80%-of-prior threshold — an
    // upgrade can exclude a large cohort on a box with no prior count recorded.
    if degraded_by_unapproved {
        tracing::error!(
            loaded = total,
            skipped_unapproved = total_skipped_unapproved,
            "warm-boot DEGRADED: {total_skipped_unapproved} registered index(es) were NOT \
             loaded because the #767 allowlist does not approve their root. This is a \
             CONFIGURATION decision. The indexes are still registered in indexes.toml and their \
             on-disk data is intact. Review the approved set with `trusty-search index list` \
             and re-approve what you want served with `trusty-search index add <path>`. \
             The per-index warn! lines above name each excluded root. (#5926)"
        );
    }

    // #12587: Full Disk Access is named only for a skipped external root.
    if skipped_external > 0 {
        tracing::error!(
            loaded = total,
            skipped_external,
            "warm-boot DEGRADED: {skipped_external} index root(s) on an external volume \
             were skipped because the volume did not answer. {} (#12587)",
            crate::service::warm_boot::fda::FDA_NOTICE
        );
    }

    if degraded_by_count {
        let cause = count_drop_cause(skipped_external, total_skipped_unapproved);
        tracing::error!(
            loaded = total,
            prior = prior_count,
            skipped_tcc = total_skipped_tcc,
            skipped_unapproved = total_skipped_unapproved,
            skipped_external,
            "warm-boot DEGRADED: only {total}/{prior_count} indexes loaded (< 80% of prior). \
             {cause} \
             This is NOT data loss — all on-disk indexes are intact. (issue #873)"
        );
    }

    if total > 0 {
        save_prior_index_count(total);
        state
            .prior_index_count
            .store(total, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The cause sentence of the 80%-of-prior count-drop warning.
///
/// Why (#5926, #12587): the drop line used to blame a revoked Full Disk Access
/// grant whenever nothing else explained it, while `skipped_tcc: 0` in the same
/// line was the evidence against it. Full Disk Access is a cause only for a
/// root on an external volume.
/// What: names the allowlist error when it excluded indexes; points at the
/// external-volume line when a skipped root is external; otherwise names no
/// cause and points at the per-index lines.
/// Test: `count_drop_without_an_external_skip_names_no_permission_cause`,
/// `external_volume_skip_names_full_disk_access`.
fn count_drop_cause(skipped_external: usize, skipped_unapproved: usize) -> &'static str {
    if skipped_unapproved > 0 {
        "The allowlist error above already accounts for indexes that were excluded; \
         re-approve them."
    } else if skipped_external > 0 {
        "The external-volume error above accounts for some or all of the drop."
    } else {
        "No skipped root is on an external volume. The per-index warn! lines above name \
         the indexes that did not load."
    }
}

#[cfg(test)]
mod tests {
    //! Regression tests for WarmBootSummary degraded-flag logic (issues #873, #1091).
    //!
    //! Why: `record_warm_boot_result` is the single source of truth for the
    //! `warm_boot_degraded` flag. These tests pin the flag semantics so
    //! refactors cannot accidentally drop the timeout-degrades-flag behaviour
    //! added for issue #1091.
    //! Test: run with `cargo test -p trusty-search -- prior_index_count::tests`.

    use super::*;
    use crate::core::registry::IndexRegistry;
    use crate::service::SearchAppState;

    fn make_state() -> SearchAppState {
        SearchAppState::new(IndexRegistry::new())
    }

    /// Why (issue #1091): `warm_boot_degraded` must be `true` when at least one
    /// index timed out during restore, even when no TCC denials occurred and
    /// `indexes_loaded` is above 80% of prior. Previously the flag was only set
    /// for TCC skips and count drops, so a pure-timeout scenario produced
    /// `warm_boot_degraded: false` — indistinguishable from a clean boot.
    /// What: call `record_warm_boot_result` with 1 timeout and 0 TCC skips;
    /// assert `warm_boot_degraded = true` and `indexes_skipped_timeout = 1`.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn warmboot_summary_timeout_sets_degraded_flag() {
        let state = make_state();
        // 5 loaded, 1 timed out, 0 TCC denials, prior count = 0 (first run).
        record_warm_boot_result(&state, 5, 0, 1, 0, 0);
        let summary = state.warmboot_summary.lock().unwrap().clone();
        assert_eq!(summary.indexes_loaded, 5, "loaded count must be recorded");
        assert_eq!(
            summary.indexes_skipped_timeout, 1,
            "timeout count must be recorded"
        );
        assert_eq!(summary.indexes_skipped_tcc, 0, "tcc count must be 0");
        assert!(
            summary.warm_boot_degraded,
            "warm_boot_degraded must be true when at least one index timed out (issue #1091)"
        );
    }

    /// Why (regression for issue #873): `warm_boot_degraded` must be `true`
    /// when `indexes_skipped_tcc > 0`, even if no timeouts or count drops occurred.
    /// What: call with 1 TCC skip, 0 timeouts, prior = 0; assert degraded = true.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn warmboot_summary_tcc_skip_sets_degraded_flag() {
        let state = make_state();
        record_warm_boot_result(&state, 5, 1, 0, 0, 0);
        let summary = state.warmboot_summary.lock().unwrap().clone();
        assert!(
            summary.warm_boot_degraded,
            "warm_boot_degraded must be true when TCC skips occurred"
        );
    }

    /// Why (#5926): an allowlist exclusion must raise `warm_boot_degraded` on
    /// its own, exactly as a TCC denial or a scan timeout does. Before this,
    /// nothing read the exclusion at all: a boot that dropped 103 of 121
    /// registered indexes surfaced as `indexes_skipped_tcc: 0` and a generic
    /// "< 80% of prior" error, and on a box with no prior count recorded it
    /// would not have surfaced on `/health` at all. Note the prior count is 0
    /// here and `indexes_loaded` is 5 — the 80% rule cannot fire, so the flag
    /// can only come from the new counter.
    /// What: 5 loaded, 0 TCC, 0 timeouts, 2 excluded by the allowlist.
    /// Test: this test.
    #[test]
    fn warmboot_summary_unapproved_sets_degraded_flag() {
        let state = make_state();
        record_warm_boot_result(&state, 5, 0, 0, 0, 2);
        let summary = state.warmboot_summary.lock().unwrap().clone();
        assert_eq!(
            summary.indexes_skipped_unapproved, 2,
            "the allowlist exclusion count must be recorded"
        );
        assert_eq!(summary.indexes_skipped_tcc, 0, "tcc count must be 0");
        assert!(
            summary.warm_boot_degraded,
            "warm_boot_degraded must be true when the allowlist excluded a registered index"
        );
    }

    /// Why: when all indexes load cleanly (0 TCC, 0 timeout, count above 80% of
    /// prior), `warm_boot_degraded` must be `false` — no false alarms.
    /// What: call with 5 loaded, 0 skipped, prior = 5; assert degraded = false.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn warmboot_summary_clean_boot_not_degraded() {
        let state = make_state();
        state
            .prior_index_count
            .store(5, std::sync::atomic::Ordering::Relaxed);
        record_warm_boot_result(&state, 5, 0, 0, 0, 0);
        let summary = state.warmboot_summary.lock().unwrap().clone();
        assert!(
            !summary.warm_boot_degraded,
            "warm_boot_degraded must be false on a clean boot with no skips"
        );
    }

    /// Why (regression for issue #873): count-drop (loaded < 80% of prior) must
    /// trigger `warm_boot_degraded` even with zero TCC skips and zero timeouts.
    /// What: set prior = 10, load only 7 (70%), call with 0 skips; assert degraded.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn warmboot_summary_count_drop_sets_degraded_flag() {
        let state = make_state();
        state
            .prior_index_count
            .store(10, std::sync::atomic::Ordering::Relaxed);
        record_warm_boot_result(&state, 7, 0, 0, 0, 0);
        let summary = state.warmboot_summary.lock().unwrap().clone();
        assert!(
            summary.warm_boot_degraded,
            "warm_boot_degraded must be true when loaded < 80% of prior count"
        );
    }

    /// A `Write` sink the fmt subscriber appends log lines to.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("capture lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Run `record_warm_boot_result` with this thread's ERROR lines captured.
    fn logged_errors(
        state: &SearchAppState,
        total: usize,
        tcc: usize,
        unapproved: usize,
    ) -> String {
        let cap = Capture::default();
        let writer = cap.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::ERROR)
            .with_ansi(false)
            .without_time()
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            record_warm_boot_result(state, total, tcc, 0, 0, unapproved);
        });
        let bytes = cap.0.lock().expect("capture lock").clone();
        String::from_utf8(bytes).expect("utf8")
    }

    /// Words that attribute a warm-boot drop to a permission cause.
    const PERMISSION_CAUSES: [&str; 5] = ["Full Disk Access", "FDA", "TCC", "cdhash", "re-grant"];

    /// Why (#12587 AC4): a count drop with no skipped root on an external
    /// volume must name no permission cause. The pre-fix line blamed a revoked
    /// Full Disk Access grant whenever the allowlist did not explain the drop,
    /// and the allowlist line itself named Full Disk Access. `skipped_tcc` also
    /// counts probe stalls on the boot volume, so a local stall is a case too.
    /// What: prior = 10, loaded = 7, for three inputs — nothing skipped; the
    /// allowlist excluded 2; one probe stall parked on a local root. Each must
    /// log the drop and none of [`PERMISSION_CAUSES`].
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn count_drop_without_an_external_skip_names_no_permission_cause() {
        for (label, tcc, unapproved, local_stall) in [
            ("no skip", 0, 0, false),
            ("allowlist exclusion", 0, 2, false),
            ("local probe stall", 1, 0, true),
        ] {
            let state = make_state();
            state
                .prior_index_count
                .store(10, std::sync::atomic::Ordering::Relaxed);
            if local_stall {
                state.cold_store.park_probe_skipped(vec![
                    crate::service::persistence::PersistedIndex::new(
                        "local-stall-12587",
                        "/nonexistent-12587/local-project",
                    ),
                ]);
            }
            let logged = logged_errors(&state, 7, tcc, unapproved);
            assert!(
                logged.contains("< 80% of prior"),
                "{label}: the drop must still be reported:\n{logged}"
            );
            for cause in PERMISSION_CAUSES {
                assert!(
                    !logged.contains(cause),
                    "{label}: `{cause}` named with no external skip:\n{logged}"
                );
            }
        }
    }

    /// Why (#12587 AC4): a skipped root on an external volume is the one case
    /// where Full Disk Access may be the cause, and the warm boot must say so
    /// even when the loaded count did not drop below 80% of the prior.
    /// What: parks one probe-skipped entry under `/Volumes`, prior = 0; asserts
    /// an ERROR line names Full Disk Access and the external-volume condition,
    /// and carries no grant steps.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn external_volume_skip_names_full_disk_access() {
        let state = make_state();
        state.cold_store.park_probe_skipped(vec![
            crate::service::persistence::PersistedIndex::new(
                "external-stall-12587",
                "/Volumes/ExternalSSD-12587/project",
            ),
        ]);
        let logged = logged_errors(&state, 5, 1, 0);
        assert!(logged.contains("Full Disk Access"), "{logged}");
        assert!(logged.contains("external or network volumes"), "{logged}");
        for step in ["System Settings", "re-grant", "cdhash"] {
            assert!(!logged.contains(step), "no `{step}` in:\n{logged}");
        }
    }
}
