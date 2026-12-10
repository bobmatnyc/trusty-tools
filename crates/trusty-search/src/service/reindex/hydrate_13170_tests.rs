//! Tests for the hydrate phase (#13170).
//!
//! Why: the phase downloads remote content, so its bounds (budget, disk
//! floor, per-file and phase deadlines, slot cap, per-thread I/O policy) are
//! the safety contract.
//! What: drives [`hydrate`] with a fake fetch and an injected free-space
//! probe; no real cloud provider is involved.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Semaphore;

use super::hydrate::{hydrate, Candidate, FetchFn, FreeSpaceFn, HydrateLimits, HydrateSkip};

fn cands(sizes: &[(&str, u64)]) -> Vec<Candidate> {
    sizes
        .iter()
        .map(|(name, size)| Candidate {
            path: PathBuf::from(format!("/cloud/{name}")),
            size: *size,
        })
        .collect()
}

fn limits(slots: usize, per_file_ms: u64, phase_ms: u64) -> HydrateLimits {
    HydrateLimits {
        slots: Arc::new(Semaphore::new(slots)),
        per_file: Duration::from_millis(per_file_ms),
        phase: Duration::from_millis(phase_ms),
        disk_floor: 1000,
        in_flight: Default::default(),
        cancel: None,
    }
}

fn plenty() -> FreeSpaceFn {
    Arc::new(|_: &Path| Ok(u64::MAX / 2))
}

fn ok_fetch() -> FetchFn {
    Arc::new(|_: &Path| Ok(1))
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    let mut v: Vec<String> = paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    v.sort();
    v
}

/// The budget stops downloads at the limit; a smaller later file still fits,
/// and the rest are reported as `budget` with their bytes.
#[tokio::test]
#[serial_test::parallel]
async fn budget_stops_at_the_limit_and_reports_the_rest() {
    let list = cands(&[("a.md", 100), ("b.md", 100), ("c.md", 100), ("d.md", 10)]);
    let out = hydrate(
        Path::new("/cloud"),
        list,
        210,
        &limits(1, 5000, 60_000),
        ok_fetch(),
        plenty(),
    )
    .await;
    assert_eq!(names(&out.downloaded), vec!["a.md", "b.md", "d.md"]);
    assert_eq!(out.downloaded_bytes, 210);
    assert_eq!(out.skipped.get(&HydrateSkip::Budget), Some(&(1, 100)));
}

/// A file whose download would take free space under the floor is skipped.
#[tokio::test]
#[serial_test::parallel]
async fn disk_floor_skips_a_file() {
    let used = Arc::new(AtomicU64::new(0));
    let (u1, u2) = (Arc::clone(&used), Arc::clone(&used));
    let free: FreeSpaceFn = Arc::new(move |_: &Path| Ok(1150 - u1.load(Ordering::SeqCst)));
    let fetch: FetchFn = Arc::new(move |_: &Path| {
        u2.fetch_add(100, Ordering::SeqCst);
        Ok(100)
    });
    let list = cands(&[("a.md", 100), ("b.md", 100)]);
    let out = hydrate(
        Path::new("/cloud"),
        list,
        u64::MAX,
        &limits(1, 5000, 60_000),
        fetch,
        free,
    )
    .await;
    assert_eq!(names(&out.downloaded), vec!["a.md"]);
    assert_eq!(out.skipped.get(&HydrateSkip::DiskFloor), Some(&(1, 100)));
}

/// A stalled download is skipped at the per-file deadline and the phase moves
/// on; the stalled thread keeps its slot until it ends.
#[tokio::test]
#[serial_test::parallel]
async fn stalled_fetch_is_released_at_its_deadline() {
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let fetch: FetchFn = Arc::new(move |p: &Path| {
        if p.ends_with("a.md") {
            let _ = release_rx.lock().map(|rx| rx.recv());
        }
        Ok(1)
    });
    let lim = limits(2, 200, 60_000);
    let started = std::time::Instant::now();
    let list = cands(&[("a.md", 1), ("b.md", 1)]);
    let out = hydrate(Path::new("/cloud"), list, u64::MAX, &lim, fetch, plenty()).await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(names(&out.downloaded), vec!["b.md"]);
    assert_eq!(
        out.skipped.get(&HydrateSkip::DownloadTimeout),
        Some(&(1, 1))
    );
    assert_eq!(
        lim.slots.available_permits(),
        1,
        "the stalled thread keeps its slot"
    );
    let _ = release_tx.send(());
}

/// At most the slot count of downloads run at once; when every slot is held
/// by a stalled download the rest wait for the next run, and reads (another
/// index's indexing) are not blocked meanwhile.
#[tokio::test]
#[serial_test::parallel]
async fn download_slots_cap_concurrency() {
    let (live, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (l, pk) = (Arc::clone(&live), Arc::clone(&peak));
    let fetch: FetchFn = Arc::new(move |_: &Path| {
        let now = l.fetch_add(1, Ordering::SeqCst) + 1;
        pk.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(40));
        l.fetch_sub(1, Ordering::SeqCst);
        Ok(1)
    });
    let names20: Vec<(String, u64)> = (0..20).map(|i| (format!("f{i:02}.md"), 1)).collect();
    let refs: Vec<(&str, u64)> = names20.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let lim = limits(super::hydrate::DOWNLOAD_SLOTS, 5000, 60_000);
    let out = hydrate(
        Path::new("/cloud"),
        cands(&refs),
        u64::MAX,
        &lim,
        fetch,
        plenty(),
    )
    .await;
    assert_eq!(out.downloaded.len(), 20);
    assert!(peak.load(Ordering::SeqCst) <= super::hydrate::DOWNLOAD_SLOTS);

    // Every slot stalled: the stalled ones time out, the rest are deferred.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let stall: FetchFn = Arc::new(move |_: &Path| {
        let _ = release_rx
            .lock()
            .map(|rx| rx.recv_timeout(Duration::from_secs(10)));
        Ok(1)
    });
    let lim = limits(super::hydrate::DOWNLOAD_SLOTS, 150, 60_000);
    let out = hydrate(
        Path::new("/cloud"),
        cands(&refs),
        u64::MAX,
        &lim,
        stall,
        plenty(),
    )
    .await;
    assert_eq!(
        out.skipped.get(&HydrateSkip::DownloadTimeout),
        Some(&(8, 8))
    );
    assert_eq!(
        out.skipped.get(&HydrateSkip::NotYetDownloaded),
        Some(&(12, 12))
    );
    assert_eq!(lim.slots.available_permits(), 0);
    let read = crate::core::bounded_io::run_with_slot(
        &crate::core::bounded_io::read_slots(),
        || 7,
        Duration::from_secs(2),
    )
    .await;
    assert!(matches!(read, Ok(7)), "a read waited on a download slot");
    for _ in 0..8 {
        let _ = release_tx.send(());
    }
}

/// The phase deadline leaves the remaining files as `not_yet_downloaded`;
/// files already downloaded stay downloaded, and a later run takes the rest.
#[tokio::test]
#[serial_test::parallel]
async fn phase_deadline_leaves_the_rest_for_the_next_run() {
    let fetch: FetchFn = Arc::new(|_: &Path| {
        std::thread::sleep(Duration::from_millis(150));
        Ok(1)
    });
    let list = cands(&[("a.md", 1), ("b.md", 1), ("c.md", 1), ("d.md", 1)]);
    let out = hydrate(
        Path::new("/cloud"),
        list.clone(),
        u64::MAX,
        &limits(1, 5000, 250),
        Arc::clone(&fetch),
        plenty(),
    )
    .await;
    let done = names(&out.downloaded);
    assert!(!done.is_empty() && done.len() < 4, "{done:?}");
    // Deferred, or still downloading when the phase ended.
    let count = |r| out.skipped.get(&r).map_or(0, |s: &(u64, u64)| s.0);
    let left = count(HydrateSkip::NotYetDownloaded) + count(HydrateSkip::DownloadTimeout);
    assert!(count(HydrateSkip::NotYetDownloaded) > 0);
    assert_eq!(left, 4 - done.len() as u64);

    let rest: Vec<Candidate> = list
        .into_iter()
        .filter(|c| !out.downloaded.contains(&c.path))
        .collect();
    let next = hydrate(
        Path::new("/cloud"),
        rest,
        u64::MAX,
        &limits(1, 5000, 60_000),
        fetch,
        plenty(),
    )
    .await;
    assert_eq!(done.len() + next.downloaded.len(), 4);
}

/// The materialize policy is set on the download threads, and the fetch runs
/// under it; the caller's thread and the read slots never get it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn policy_is_set_on_hydrate_threads_only() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let fetch: FetchFn = Arc::new(move |_: &Path| {
        let name = std::thread::current().name().unwrap_or("").to_string();
        let allowed = crate::core::cloud_fetch::materialize_allowed_on_this_thread();
        s.lock().map(|mut v| v.push((name, allowed))).ok();
        Ok(1)
    });
    let list = cands(&[("a.md", 1), ("b.md", 1)]);
    let out = hydrate(
        Path::new("/cloud"),
        list,
        u64::MAX,
        &limits(2, 5000, 60_000),
        fetch,
        plenty(),
    )
    .await;
    assert_eq!(out.downloaded.len(), 2);
    let seen = seen.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(seen.len(), 2);
    for (name, allowed) in &seen {
        assert_eq!(name, "ts-hydrate");
        assert_eq!(
            *allowed,
            cfg!(target_os = "macos"),
            "fetch ran without the policy"
        );
    }
    let recorded = crate::core::cloud_fetch::policy_threads_for_test();
    assert!(recorded.iter().all(|n| n == "ts-hydrate"), "{recorded:?}");
    assert!(!crate::core::cloud_fetch::materialize_allowed_on_this_thread());
    let in_read_slot = crate::core::bounded_io::run_with_slot(
        &crate::core::bounded_io::read_slots(),
        crate::core::cloud_fetch::materialize_allowed_on_this_thread,
        Duration::from_secs(2),
    )
    .await;
    assert!(
        matches!(in_read_slot, Ok(false)),
        "a read slot has the policy"
    );
}

/// The disk floor counts bytes in flight in every phase: two concurrent
/// phases cannot together cross it, and a download abandoned at its deadline
/// keeps counting until its thread exits.
#[tokio::test]
#[serial_test::parallel]
async fn in_flight_bytes_count_across_phases_until_the_thread_exits() {
    let free: FreeSpaceFn = Arc::new(|_: &Path| Ok(1150));
    let slow: FetchFn = Arc::new(|_: &Path| {
        std::thread::sleep(Duration::from_millis(300));
        Ok(100)
    });
    let lim = limits(4, 5000, 60_000);
    let (x, y) = tokio::join!(
        hydrate(
            Path::new("/cloud"),
            cands(&[("x.md", 100)]),
            u64::MAX,
            &lim,
            Arc::clone(&slow),
            Arc::clone(&free)
        ),
        hydrate(
            Path::new("/cloud"),
            cands(&[("y.md", 100)]),
            u64::MAX,
            &lim,
            slow,
            Arc::clone(&free)
        ),
    );
    assert_eq!(
        x.downloaded.len() + y.downloaded.len(),
        1,
        "two concurrent phases crossed the floor together"
    );

    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let stall: FetchFn = Arc::new(move |_: &Path| {
        let _ = release_rx
            .lock()
            .map(|rx| rx.recv_timeout(Duration::from_secs(10)));
        Ok(100)
    });
    let lim = limits(4, 150, 60_000);
    let first = hydrate(
        Path::new("/cloud"),
        cands(&[("a.md", 100)]),
        u64::MAX,
        &lim,
        stall,
        Arc::clone(&free),
    )
    .await;
    assert_eq!(
        first.skipped.get(&HydrateSkip::DownloadTimeout),
        Some(&(1, 100))
    );
    assert_eq!(lim.in_flight.load(Ordering::SeqCst), 100);
    let second = hydrate(
        Path::new("/cloud"),
        cands(&[("b.md", 100)]),
        u64::MAX,
        &lim,
        ok_fetch(),
        Arc::clone(&free),
    )
    .await;
    assert_eq!(
        second.skipped.get(&HydrateSkip::DiskFloor),
        Some(&(1, 100)),
        "the abandoned download stopped counting at its deadline"
    );

    let _ = release_tx.send(());
    let drained = tokio::time::timeout(Duration::from_secs(5), async {
        while lim.in_flight.load(Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        drained.is_ok(),
        "the thread's bytes were not released on exit"
    );
    let third = hydrate(
        Path::new("/cloud"),
        cands(&[("b.md", 100)]),
        u64::MAX,
        &lim,
        ok_fetch(),
        free,
    )
    .await;
    assert_eq!(names(&third.downloaded), vec!["b.md"]);
}

/// The phase deadline caps the wait for the last running download: it is
/// counted as `download_timeout` at the phase end, not at its own deadline.
#[tokio::test]
#[serial_test::parallel]
async fn phase_deadline_caps_the_final_wait() {
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let stall: FetchFn = Arc::new(move |_: &Path| {
        let _ = release_rx
            .lock()
            .map(|rx| rx.recv_timeout(Duration::from_secs(15)));
        Ok(1)
    });
    let started = std::time::Instant::now();
    let out = hydrate(
        Path::new("/cloud"),
        cands(&[("a.md", 1)]),
        u64::MAX,
        &limits(1, 10_000, 200),
        stall,
        plenty(),
    )
    .await;
    let took = started.elapsed();
    let _ = release_tx.send(());
    assert!(
        took < Duration::from_secs(3),
        "waited past the phase: {took:?}"
    );
    assert_eq!(
        out.skipped.get(&HydrateSkip::DownloadTimeout),
        Some(&(1, 1))
    );
}

/// A download past its per-file deadline may still be running, so its bytes
/// stay committed against the phase's budget: a later file that fits only if
/// they were freed is skipped as `budget`.
#[tokio::test]
#[serial_test::parallel]
async fn timed_out_download_keeps_its_budget_share() {
    // a.md stalls past the 150 ms deadline, then succeeds.
    let fetch: FetchFn = Arc::new(|p: &Path| {
        if p.ends_with("a.md") {
            std::thread::sleep(Duration::from_millis(400));
        }
        Ok(1)
    });
    // The free-space read for m.md (the second read) holds the loop for
    // 300 ms, so a.md's deadline has passed when z.md is checked.
    let reads = Arc::new(AtomicUsize::new(0));
    let free: FreeSpaceFn = Arc::new(move |_: &Path| {
        if reads.fetch_add(1, Ordering::SeqCst) == 1 {
            std::thread::sleep(Duration::from_millis(300));
        }
        Ok(u64::MAX / 2)
    });
    let list = cands(&[("a.md", 100), ("m.md", 1), ("z.md", 60)]);
    let out = hydrate(
        Path::new("/cloud"),
        list,
        150,
        &limits(2, 150, 60_000),
        fetch,
        free,
    )
    .await;
    assert_eq!(
        out.skipped.get(&HydrateSkip::DownloadTimeout),
        Some(&(1, 100))
    );
    assert_eq!(
        out.skipped.get(&HydrateSkip::Budget),
        Some(&(1, 60)),
        "a timed-out download's bytes were freed while it may still run"
    );
    assert_eq!(names(&out.downloaded), vec!["m.md"]);
}

/// A set cancel flag (a DELETE of the index) stops the phase before the next
/// file: nothing more is fetched and the rest wait for a later run.
#[tokio::test]
#[serial_test::parallel]
async fn cancel_flag_stops_the_phase() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let fetch: FetchFn = Arc::new(move |_: &Path| {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(1)
    });
    let mut lim = limits(2, 5000, 60_000);
    lim.cancel = Some(Arc::new(std::sync::atomic::AtomicBool::new(true)));
    let out = hydrate(
        Path::new("/cloud"),
        cands(&[("a.md", 1), ("b.md", 1)]),
        u64::MAX,
        &lim,
        fetch,
        plenty(),
    )
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a cancelled phase fetched");
    assert_eq!(
        out.skipped.get(&HydrateSkip::NotYetDownloaded),
        Some(&(2, 2))
    );
}
