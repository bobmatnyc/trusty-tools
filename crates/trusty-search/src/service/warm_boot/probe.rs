//! Per-volume accessibility probe for warm-boot (issue #723).
//!
//! Why (issue #723): when index data lives on a TCC-restricted external/removable
//! volume (e.g. `/Volumes/SSD1`) under macOS launchd, `open()` hangs
//! uninterruptibly in kernel space. With the #718 fix each blocked `open()` leaks
//! one blocking-pool thread; with 57 indexes on one volume that is 57 leaked
//! threads even though the root cause is a single volume denial.
//!
//! This module probes each DISTINCT volume root ONCE on a throwaway detached OS
//! thread with a wall-clock deadline. If the probe does not return in time the
//! whole volume is marked inaccessible — no further `open()` calls are issued for
//! indexes on that volume, so total leaked threads are bounded at ONE per blocked
//! volume instead of one per index.
//!
//! Probe strategy (review #727 finding 2): probe the SAMPLE INDEX PATH inside the
//! volume (e.g. `/Volumes/SSD1/Projects/myrepo`) rather than the bare volume
//! mount root (e.g. `/Volumes/SSD1`). On macOS, `stat("/Volumes/SSD1")` can
//! succeed even when TCC denies access to files inside the volume, because the
//! volume mount-point itself is accessible while its contents are not. Probing
//! the representative deeper path that actually contains index data is what
//! detects the TCC-blocked-inside-volume scenario that issue #723 targets.
//!
//! Issue a `std::fs::metadata` on a bare OS thread (NOT a tokio blocking-pool
//! thread — we never want to consume a pool slot for a syscall that may block
//! forever). Use `std::thread::spawn` + a `std::sync::mpsc::channel` with a
//! receive timeout to impose the wall-clock deadline. When the deadline fires the
//! channel-receive returns `Err(Timeout)`; we log a loud warning and return
//! `VolumeAccessibility::Inaccessible`. The probe thread is detached (its handle
//! is dropped) — it may remain frozen in the kernel indefinitely, but it costs
//! exactly one OS thread (not a tokio pool thread) and does not affect daemon
//! responsiveness.
//!
//! Parallel probing — single shared channel (review #727 pass-3 HIGH):
//! `probe_all_volumes` spawns ALL per-volume probe threads simultaneously, then
//! collects their results from ONE shared `mpsc::channel` tagged with the volume
//! key. The collector loops over `recv_timeout(remaining)` until all N volumes
//! have reported OR the shared deadline elapses, recording results in ARRIVAL
//! ORDER. Any unreported volume at deadline is marked inaccessible and its leaked-
//! thread counter incremented once. This eliminates the fast-volume starvation bug
//! in the previous per-channel sequential design: when a slow volume consumed the
//! full budget, every subsequent volume got Duration::ZERO and was wrongly skipped
//! even if its thread had already finished. Total wait ≈ ONE deadline regardless
//! of N; each blocked volume still leaks exactly one OS thread (invariant
//! unchanged).
//!
//! Probe-thread-failure visibility (review #727 finding 3, renamed in #822):
//! every timed-out probe increments `PROBE_THREAD_FAILURES`, a process-global
//! `AtomicUsize`. The daemon's `/health` endpoint exposes this count as
//! `warmboot_probe_thread_failures` so operators monitoring a launchd-managed
//! daemon that restarts repeatedly can detect accumulation before it matters.
//! (The counter was previously named `PROBE_THREAD_FAILURES` / accessor
//! `leaked_probe_thread_count`; renamed in #822 to avoid implying memory leaks.
//! The old public name is kept as a deprecated alias for one release cycle.)
//!
//! Test: `volume_key_boot_volume`, `volume_key_external_volume`,
//!       `probe_volume_accessible_tempdir`,
//!       `probe_volume_inaccessible_fast_timeout`,
//!       `probe_uses_sample_path_not_volume_root`,
//!       `probe_timeout_increments_leaked_thread_count`,
//!       `probe_all_volumes_parallel_bounded_time`,
//!       `probe_all_volumes_multi_volume_no_fast_starvation`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// ── Process-global probe-thread-failure counter (review #727 finding 3) ──────

/// Running count of OS probe threads that were abandoned due to a deadline
/// timeout (review #727 finding 3, renamed from `PROBE_THREAD_FAILURES`
/// in issue #822).
///
/// Why: each timed-out probe abandons exactly one OS thread (the bare-OS
/// thread we spawn so a frozen `stat()` cannot consume a tokio pool slot).
/// On a launchd-managed daemon that restarts repeatedly these can accumulate.
/// Making the count visible in `/health` lets operators detect accumulation
/// before it becomes a problem.
/// "Failures" is more accurate than "leaked" — the thread OS resource is
/// eventually reclaimed when the process exits; what we are counting is the
/// number of probe attempts that did not return a result within the deadline.
///
/// What: a process-global `AtomicUsize`, incremented by `probe_all_volumes`
/// (and by `probe_volume` when called directly from tests) whenever a probe
/// hits the deadline. Exposed via `probe_thread_failures()`.
///
/// Test: `probe_timeout_increments_probe_thread_failures` below.
static PROBE_THREAD_FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Read the current count of timed-out (abandoned) probe threads.
///
/// Why: `GET /health` surfaces this as `warmboot_probe_thread_failures` so
/// operators can detect deadline-timeout accumulation across daemon restarts.
/// What: loads `PROBE_THREAD_FAILURES` with `Relaxed` ordering; a slightly
/// stale value is acceptable for an observability field.
/// Test: `probe_timeout_increments_probe_thread_failures` verifies the
/// counter is incremented; the health endpoint test verifies it appears in
/// responses.
pub fn probe_thread_failures() -> usize {
    PROBE_THREAD_FAILURES.load(Ordering::Relaxed)
}

/// Deprecated alias for `probe_thread_failures`.
///
/// Why: kept for one release cycle after the rename in #822 so that any
/// downstream code referencing the old name compiles without changes.
/// What: forwards to `probe_thread_failures()`.
/// Test: same as `probe_thread_failures`.
#[deprecated(since = "0.3.23", note = "use probe_thread_failures() instead")]
pub fn leaked_probe_thread_count() -> usize {
    probe_thread_failures()
}

// ── Types used only in tests (probe_volume is a test helper) ─────────────────

/// Whether a volume root is known-accessible or presumed inaccessible.
///
/// Why: used by `probe_volume` (a test-level helper that exercises the
/// single-probe path directly). `probe_all_volumes` inlines the same logic
/// for parallel collection and does not use this enum outside of tests.
/// What: two variants.
/// Test: constructed in `probe_volume_accessible_tempdir` and
///       `probe_timeout_increments_leaked_thread_count`.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VolumeAccessibility {
    /// The probe returned (successfully or with a non-hang error) within the
    /// deadline. The volume can be opened.
    Accessible,
    /// The probe timed out or the probe thread panicked. The volume must be
    /// skipped; no further `open()` calls should be issued for it.
    Inaccessible,
}

// ── Volume key extraction ─────────────────────────────────────────────────────

/// Extract a stable "volume key" from an index path for grouping purposes.
///
/// Why (issue #723): before probing, we must identify which distinct volume
/// each index lives on so we can probe each volume exactly once. Two paths
/// that share the same volume root (e.g. `/Volumes/SSD1/proj-a` and
/// `/Volumes/SSD1/proj-b`) produce the same key and share a single probe.
///
/// What: on macOS, external volumes are conventionally mounted under
/// `/Volumes/<label>/`. For paths starting with `/Volumes/` (exact, case-
/// sensitive — review #727 finding 3: the previous `eq_ignore_ascii_case`
/// mis-classified Linux paths like `/volumes/...` as external macOS volumes)
/// we return the first two components (`/Volumes/<label>`). This special-
/// casing is gated behind `#[cfg(target_os = "macos")]`; on all other
/// platforms every path returns `/`. Boot-volume paths and all non-macOS
/// paths return `/` — this is always safe to probe.
///
/// Falls back gracefully to `/` for very short paths rather than panicking.
///
/// Test: `volume_key_boot_volume`, `volume_key_external_volume`,
///       `volume_key_linux_lowercase_volumes_is_root`.
// `path` is consumed only inside the macOS cfg block; on other platforms it
// intentionally goes unused (the function always returns `/`).
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub(super) fn volume_key(path: &Path) -> PathBuf {
    // The `/Volumes/<label>` convention is macOS-specific.
    #[cfg(target_os = "macos")]
    {
        let mut components = path.components();
        // Skip root "/"
        let first = components.next(); // RootDir
        let second = components.next(); // "Volumes"
        let third = components.next(); // label, e.g. "SSD1"

        use std::path::Component;
        if let (
            Some(Component::RootDir),
            Some(Component::Normal(volumes)),
            Some(Component::Normal(label)),
        ) = (first, second, third)
        {
            // Exact match: on macOS the canonical mount directory is "Volumes"
            // (capital V). Using eq_ignore_ascii_case would incorrectly treat
            // `/volumes/...` (lowercase) as an external-volume key on platforms
            // where that prefix has different semantics (review #727 finding 3).
            if volumes == "Volumes" {
                let mut key = PathBuf::from("/");
                key.push("Volumes");
                key.push(label);
                return key;
            }
        }
    }
    // Everything else: boot volume, Linux, Windows, or non-standard macOS
    // path — probe the root.
    //
    // Non-macOS note (#740): on Linux/Windows every path returns "/" because
    // the `/Volumes/<label>` convention is macOS-only. This means all indexes
    // on a Linux host share a single probe result, which is correct — Linux
    // does not use TCC and its filesystems do not hang on `stat` the same way.
    PathBuf::from("/")
}

// ── Probe implementation ──────────────────────────────────────────────────────

/// Read the per-volume probe deadline from `TRUSTY_WARMBOOT_VOLUME_PROBE_SECS`.
///
/// Why (issue #723): provides a single configurable knob for the per-volume
/// accessibility probe deadline. Operators on machines with very fast or very
/// slow storage can tune this value to balance safety vs. prompt feedback.
///
/// What: parses `TRUSTY_WARMBOOT_VOLUME_PROBE_SECS` as a `u64` of seconds.
/// Falls back to `DEFAULT_PROBE_TIMEOUT` (5 s) on parse failure or if the
/// variable is unset. A value of `0` is treated as the default.
///
/// Test: `volume_probe_timeout_parses_env_var` in this module.
pub(crate) fn volume_probe_timeout() -> Duration {
    const DEFAULT_PROBE_SECS: u64 = 5;
    let secs = std::env::var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(DEFAULT_PROBE_SECS);
    Duration::from_secs(secs)
}

/// Probe whether a single volume is accessible within a wall-clock deadline.
///
/// Why: this is the unit-testable single-probe building block. Production code
/// uses `probe_all_volumes` (which inlines the same pattern in parallel for
/// all volumes at once). `probe_volume` is retained as a `#[cfg(test)]`
/// helper so tests can exercise the probe/counter/timeout path in isolation,
/// without needing multiple volumes.
///
/// What: records the deadline as `end = Instant::now() + deadline` BEFORE
/// spawning (so elapsed spawn time counts against the budget). If the deadline
/// is already expired when we first check, returns `Inaccessible` immediately
/// without waiting — a zero-duration deadline is deterministically a timeout.
/// Otherwise spawns a bare OS thread that calls `std::fs::metadata(probe_path)`.
/// The JoinHandle is dropped immediately (thread is detached). The caller
/// waits with `recv_timeout(remaining)` where `remaining` is recomputed after
/// the spawn so any time consumed by thread creation is also counted. On
/// timeout: increments `PROBE_THREAD_FAILURES`, emits a `tracing::warn!`,
/// and returns `Inaccessible`. On receive: returns `Accessible` regardless of
/// the `metadata` result (ENOENT / EACCES means the kernel answered — no hang).
///
/// Deadline enforcement is deterministic: an already-elapsed deadline is
/// detected by the `end <= Instant::now()` pre-check that runs BEFORE the
/// probe thread can send a result. This removes the race where a zero-duration
/// deadline on a fast system still saw the probe complete before `recv_timeout`
/// was called. (issue #724: probe_timeout_increments_leaked_thread_count flake)
///
/// `volume_root` is used for logging only; `probe_path` is the actual target
/// (review #727 finding 2: probing the deeper sample path, not the mount root).
///
/// Test: `probe_volume_accessible_tempdir`,
///       `probe_timeout_increments_leaked_thread_count`.
#[cfg(test)]
pub(super) fn probe_volume(
    volume_root: &Path,
    probe_path: &Path,
    deadline: Duration,
) -> VolumeAccessibility {
    use std::sync::mpsc;
    use std::time::Instant;

    // Record the absolute end time BEFORE spawning. Elapsed spawn time counts
    // against the budget — a zero-duration deadline is expired before the
    // thread can ever send.
    let end = Instant::now() + deadline;

    let probe_owned = probe_path.to_path_buf();
    let (tx, rx) = mpsc::channel::<()>();

    let _ = std::thread::spawn(move || {
        let _ = std::fs::metadata(&probe_owned);
        let _ = tx.send(());
    });

    // Recompute remaining AFTER spawn; if zero or already elapsed, skip the
    // recv entirely — deadline already expired.  This is the determinism fix:
    // without this pre-check, `recv_timeout(ZERO)` can still see a message
    // that the probe thread queued between the spawn call and the recv call on
    // a fast machine, causing a spurious `Accessible` result.
    // (issue #724: probe_timeout_increments_leaked_thread_count flake, #810)
    let remaining = end.saturating_duration_since(Instant::now());

    // Issue #738: distinguish the two error cases so operators see accurate messages.
    // `Disconnected` means the probe thread dropped the sender without sending —
    // it panicked or fs::metadata never returned before tx was dropped.
    // `Timeout` means the wall-clock deadline elapsed (or the deadline was already
    // zero before we reached recv — the `remaining.is_zero()` pre-check above
    // enforces determinism). Only a timed-out thread is a "leaked" thread;
    // a disconnected-without-send case is unusual but also an unreported probe
    // so we count it toward the leaked total for operator visibility.
    if remaining.is_zero() {
        let prev = PROBE_THREAD_FAILURES.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            "warm-boot: probe thread for volume {} (probing {}) timed out (deadline \
             already elapsed at recv) and was abandoned \
             (probe_thread_failures total: {}). (issue #723, review #727, #738, #810)",
            volume_root.display(),
            probe_path.display(),
            prev + 1,
        );
        return VolumeAccessibility::Inaccessible;
    }

    match rx.recv_timeout(remaining) {
        Ok(()) => VolumeAccessibility::Accessible,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            let prev = PROBE_THREAD_FAILURES.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                "warm-boot: probe thread for volume {} (probing {}) timed out after {:?} \
                 and was abandoned (probe_thread_failures total: {}). \
                 (issue #723, review #727, #738)",
                volume_root.display(),
                probe_path.display(),
                deadline,
                prev + 1,
            );
            VolumeAccessibility::Inaccessible
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            // The probe thread dropped the sender without sending — it panicked or
            // the fs::metadata call never returned a value before tx was dropped.
            // This is NOT a deadline timeout but the probe still did not answer, so
            // the volume must be treated as inaccessible and the leaked counter is
            // incremented once for operator visibility.
            let prev = PROBE_THREAD_FAILURES.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                "warm-boot: probe channel for volume {} (probing {}) disconnected without \
                 a result — probe thread ended unexpectedly \
                 (probe_thread_failures total: {}). (issue #738)",
                volume_root.display(),
                probe_path.display(),
                prev + 1,
            );
            VolumeAccessibility::Inaccessible
        }
    }
}

// ── Batch probe ───────────────────────────────────────────────────────────────

/// Probe every distinct volume in `paths` and return the set of inaccessible
/// volume keys.
///
/// Why (issue #723, review #727 findings 1 and 2): a single call site in
/// `mod.rs::collect_colocated_entries` and `start.rs::restore_indexes` can
/// obtain the full inaccessible set before any restore work begins, then skip
/// index entries that live on blocked volumes without issuing further `open()`
/// calls.
///
/// Parallel probing — single shared channel design (review #727 pass-3 HIGH):
/// all per-volume probe threads send tagged results into ONE shared
/// `mpsc::channel`. The collector loops over `recv_timeout(remaining)` until
/// either all N volumes have reported OR the shared deadline elapses, recording
/// each result as it arrives. Any volume that has not reported by the deadline
/// is marked inaccessible. This eliminates the fast-volume starvation bug in
/// the previous per-channel sequential design: if volume A blocked for the
/// full deadline, volume B's receiver — which already had a result queued —
/// would receive a `Duration::ZERO` timeout and be wrongly classified as
/// inaccessible even though its probe thread completed successfully.
///
/// With the shared channel, the collector consumes results in arrival order
/// (earliest-to-finish first) rather than spawn order, so a fast volume is
/// never penalised for being ordered behind a slow one. Total wait ≈ ONE
/// deadline regardless of N volumes; each blocked volume still leaks exactly
/// one OS thread, and `PROBE_THREAD_FAILURES` is incremented once per
/// timed-out volume (same invariant as before).
///
/// Probe target (review #727 finding 2): each volume is probed via its
/// representative SAMPLE INDEX PATH (the actual deeper path that contains index
/// data), not the bare volume mount-point root. On macOS, `stat` on
/// `/Volumes/SSD1` can succeed even when TCC denies access to files inside the
/// volume — probing the deeper path (e.g. `/Volumes/SSD1/Projects/myrepo`) is
/// what actually exercises the access that will be needed for index restoration.
///
/// What: extracts distinct volume keys (via `volume_key`), keeping one sample
/// path per key as the probe target. Spawns all probe threads simultaneously
/// (one per distinct volume key); each thread sends `(vol_key, sample_path)`
/// into a single shared channel on completion. The collector pulls results
/// until all N arrive or the deadline fires. Returns a `HashSet<PathBuf>` of
/// inaccessible volume keys. An empty set means all probed volumes answered
/// within the deadline.
///
/// Test: `probe_all_volumes_accessible_returns_empty`,
///       `probe_all_volumes_distinct_keys`,
///       `probe_uses_sample_path_not_volume_root`,
///       `probe_all_volumes_parallel_bounded_time`,
///       `probe_all_volumes_multi_volume_no_fast_starvation`.
pub(super) fn probe_all_volumes(
    paths: &[PathBuf],
    deadline: Duration,
) -> std::collections::HashSet<PathBuf> {
    use std::collections::{HashMap, HashSet};
    use std::sync::mpsc;
    use std::time::Instant;

    // Group paths by volume key — we probe each volume key at most once.
    // The sample_path is the representative deeper path used as the actual
    // probe target (review #727 finding 2): the first index path seen for
    // this volume key.
    let mut volume_to_sample: HashMap<PathBuf, PathBuf> = HashMap::new();
    for path in paths {
        let key = volume_key(path);
        volume_to_sample.entry(key).or_insert_with(|| path.clone());
    }

    if volume_to_sample.is_empty() {
        return HashSet::new();
    }

    let n = volume_to_sample.len();

    // Shared wall-clock deadline: record the end instant ONCE before spawning.
    let end = Instant::now() + deadline;

    // Single shared channel — all probe threads send into the same tx clone.
    // Payload: (vol_key, sample_path).  Sending () was sufficient before, but
    // we now need to know WHICH volume answered so we can record it by key.
    let (tx, rx) = mpsc::channel::<(PathBuf, PathBuf)>();

    // Phase 1: spawn ALL probe threads simultaneously. Each thread is a bare
    // OS thread (not a tokio pool slot) that calls std::fs::metadata on the
    // sample path and sends (vol_key, sample_path) when done.  The JoinHandle
    // is dropped immediately (thread is detached).  Sending into the shared
    // channel is cheap and lock-free; order of arrival reflects which probe
    // finished first.
    //
    // We keep a local map of all expected keys so the collector can identify
    // which volumes never reported.
    let mut all_keys: HashSet<PathBuf> = HashSet::with_capacity(n);
    for (vol_key, sample_path) in &volume_to_sample {
        all_keys.insert(vol_key.clone());
        let tx = tx.clone();
        let probe_owned = sample_path.clone();
        let key_owned = vol_key.clone();
        let path_owned = sample_path.clone();
        let _ = std::thread::spawn(move || {
            // #12365: test seam; a no-op unless a `StallProbe` is armed.
            super::stall_probe::wait_while_stalled(&probe_owned);
            // Only care whether the call returned at all, not the result.
            let _ = std::fs::metadata(&probe_owned);
            // Ignore send errors: receiver may have timed out and been dropped.
            let _ = tx.send((key_owned, path_owned));
        });
    }
    // Drop our own tx clone so the channel closes when all probe threads finish
    // (prevents recv from blocking after all senders are gone).
    drop(tx);

    // Phase 2: collect results from the shared channel under the shared
    // deadline.  We pull results in ARRIVAL ORDER (fastest probe first) until
    // either all N volumes have reported or the deadline fires.
    //
    // This is the correctness fix: because we pull from a single channel, a
    // fast volume that finished while a slow one was blocking can be collected
    // immediately — it is never handed a Duration::ZERO timeout just because
    // it was ordered behind the slow volume in the iteration (the previous
    // per-receiver sequential loop bug).
    let mut reported: HashSet<PathBuf> = HashSet::with_capacity(n);

    loop {
        if reported.len() == n {
            break;
        }
        let remaining = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok((vol_key, sample_path)) => {
                tracing::debug!(
                    "warm-boot: volume probe OK for {} (probed sample path: {})",
                    vol_key.display(),
                    sample_path.display(),
                );
                reported.insert(vol_key);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Deadline elapsed — stop waiting.
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                // All senders dropped — every probe thread has finished and
                // delivered its result (or panicked without sending). Either way,
                // reported.len() == n would have triggered the break above if all
                // delivered; any remaining unreported volumes will be handled in
                // the inaccessible-classification loop below. (issue #738)
                break;
            }
        }
    }

    // Any volume that did not report within the deadline is inaccessible.
    // Increment the leaked-thread counter once per such volume and emit loud
    // per-volume warnings with actionable operator hints.
    let mut inaccessible: HashSet<PathBuf> = HashSet::new();
    for vol_key in &all_keys {
        if reported.contains(vol_key) {
            continue;
        }
        // Use the sample path stored in volume_to_sample for log messages.
        let sample_path = volume_to_sample
            .get(vol_key)
            .map(|p| p.as_path())
            .unwrap_or(vol_key.as_path());
        let prev = PROBE_THREAD_FAILURES.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            "warm-boot: probe thread for volume {} (probing {}) timed out and was \
             abandoned (probe_thread_failures total: {}). (issue #723, review #727)",
            vol_key.display(),
            sample_path.display(),
            prev + 1,
        );
        // Emit the actionable operator hint.
        let is_ext = super::scan::is_likely_external_volume(vol_key);
        if is_ext {
            tracing::warn!(
                "warm-boot: volume probe TIMED OUT for {} (>{:.0}s, probed: {}) — \
                 this is likely a TCC denial on an external volume under launchd. \
                 ALL indexes on this volume will be SKIPPED this boot. \
                 HINT: grant Full Disk Access to the launchd agent in \
                 System Settings → Privacy & Security → Full Disk Access, \
                 or move indexes off the external volume. (issue #723)",
                vol_key.display(),
                deadline.as_secs_f32(),
                sample_path.display(),
            );
        } else {
            tracing::warn!(
                "warm-boot: volume probe TIMED OUT for {} (>{:.0}s, probed: {}) — \
                 the volume may be on a network, slow, or permission-restricted \
                 filesystem. ALL indexes on this volume will be SKIPPED this boot. \
                 (issue #723)",
                vol_key.display(),
                deadline.as_secs_f32(),
                sample_path.display(),
            );
        }
        inaccessible.insert(vol_key.clone());
    }

    inaccessible
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
