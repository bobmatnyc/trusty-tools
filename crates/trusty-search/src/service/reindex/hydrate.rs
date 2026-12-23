//! The hydrate phase: download an opted-in root's cloud-only documents.
//!
//! Why (#13170): a folder synced by a cloud-storage provider holds dataless
//! placeholders, which #13137 skips. A user who runs
//! `index add --download-cloud-docs[=BYTES]` on that folder wants its readable
//! documents indexed, within a byte budget and without filling the disk or
//! stalling other indexes.
//! What: [`hydrate`] downloads `candidates` in path order on dedicated threads
//! that first set the per-thread "materialize dataless files" I/O policy
//! (never on a pooled thread, so the policy dies with the thread). At most
//! [`DOWNLOAD_SLOTS`] downloads run daemon-wide, abandoned ones included: the
//! permit moves into the thread. Before each file it skips the file when the
//! budget or the free-disk floor would be crossed; each download has a flat
//! [`PER_FILE_DEADLINE`]; the phase stops at [`PHASE_DEADLINE`] and counts the
//! rest as `not_yet_downloaded`, which the next reindex resumes. Off macOS
//! the caller never runs it.
//! Test: `hydrate_13170_tests.rs`.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

/// Most downloads (running or abandoned at their deadline) at once, daemon-wide.
pub(crate) const DOWNLOAD_SLOTS: usize = 8;
/// Longest a single file's download may take before it is skipped.
pub(crate) const PER_FILE_DEADLINE: Duration = Duration::from_secs(5 * 60);
/// Longest one reindex spends downloading; the rest waits for the next run.
pub(crate) const PHASE_DEADLINE: Duration = Duration::from_secs(2 * 60 * 60);
/// Free space a download may never cross: 200 GiB plus a 10 GiB margin.
pub(crate) const DISK_FLOOR_BYTES: u64 = 210 * (1 << 30);

static DOWNLOAD_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(DOWNLOAD_SLOTS)));

/// Bytes of every download not yet ended, daemon-wide (#13170): every phase's
/// disk-floor check counts them, and a download abandoned at its deadline
/// keeps counting until its thread exits.
static IN_FLIGHT_BYTES: LazyLock<Arc<AtomicU64>> = LazyLock::new(|| Arc::new(AtomicU64::new(0)));

/// One download's share of the in-flight bytes; dropping it (when the
/// download thread exits, or when the download never starts) releases it.
struct InFlight(Arc<AtomicU64>, u64);

impl InFlight {
    /// Reserve `size` bytes; returns the reservation and the new total.
    fn reserve(total: &Arc<AtomicU64>, size: u64) -> (Self, u64) {
        let prior = total.fetch_add(size, Ordering::SeqCst);
        (Self(Arc::clone(total), size), prior.saturating_add(size))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::SeqCst);
    }
}

/// Why the hydrate phase did not download a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum HydrateSkip {
    DownloadTimeout,
    DownloadError,
    Budget,
    DiskFloor,
    NotYetDownloaded,
}

impl HydrateSkip {
    /// The `skipped_by_reason` key in index status.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::DownloadTimeout => "download_timeout",
            Self::DownloadError => "download_error",
            Self::Budget => "budget",
            Self::DiskFloor => "disk_floor",
            Self::NotYetDownloaded => "not_yet_downloaded",
        }
    }
}

/// A dataless file the walker would admit, with its logical size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) size: u64,
}

/// What one hydrate phase did.
#[derive(Debug, Default)]
pub(crate) struct HydrateOutcome {
    /// Files downloaded, in completion order.
    pub(crate) downloaded: Vec<PathBuf>,
    /// Sum of the downloaded files' sizes.
    pub(crate) downloaded_bytes: u64,
    /// Per reason: (files, bytes).
    pub(crate) skipped: BTreeMap<HydrateSkip, (u64, u64)>,
}

impl HydrateOutcome {
    fn skip(&mut self, reason: HydrateSkip, size: u64) {
        let slot = self.skipped.entry(reason).or_insert((0, 0));
        slot.0 += 1;
        slot.1 = slot.1.saturating_add(size);
    }
}

/// Downloads one file on the calling thread; returns the bytes read.
pub(crate) type FetchFn = Arc<dyn Fn(&Path) -> io::Result<u64> + Send + Sync>;
/// Free bytes on the volume holding a path.
pub(crate) type FreeSpaceFn = Arc<dyn Fn(&Path) -> io::Result<u64> + Send + Sync>;

/// The fixed bounds of a hydrate phase; tests shrink them.
#[derive(Clone)]
pub(crate) struct HydrateLimits {
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) per_file: Duration,
    pub(crate) phase: Duration,
    pub(crate) disk_floor: u64,
    /// In-flight bytes shared by every phase using these limits.
    pub(crate) in_flight: Arc<AtomicU64>,
    /// The index's cancel flag (#13170: a DELETE stops the phase).
    pub(crate) cancel: Option<Arc<AtomicBool>>,
}

impl HydrateLimits {
    /// The daemon's constants and its one download semaphore.
    pub(crate) fn production() -> Self {
        Self {
            slots: Arc::clone(&DOWNLOAD_SEMAPHORE),
            per_file: PER_FILE_DEADLINE,
            phase: PHASE_DEADLINE,
            disk_floor: DISK_FLOOR_BYTES,
            in_flight: Arc::clone(&IN_FLIGHT_BYTES),
            cancel: None,
        }
    }
}

/// The production download: the provider fetches the file as it is read.
pub(crate) fn production_fetch() -> FetchFn {
    Arc::new(crate::core::cloud_fetch::drain_file)
}

/// The production free-space probe (`statvfs`).
pub(crate) fn production_free_space() -> FreeSpaceFn {
    Arc::new(crate::core::cloud_fetch::free_bytes)
}

type Settled = (Candidate, Result<Result<io::Result<u64>, ()>, ()>);

/// Download `candidates` under `root` within `budget` bytes.
///
/// What: see the module doc. Candidates are taken in path order. A file is
/// skipped as `budget` when the bytes already downloaded or in flight plus its
/// size exceed `budget`, and as `disk_floor` when the volume's free space,
/// read for this file, less the bytes in flight in every phase and its size,
/// would fall under the floor (a failed free-space read skips it too). The
/// file's bytes are reserved before the read, so two concurrent checks each
/// count the other. A download slot is awaited no longer
/// than the per-file deadline; when none frees (every slot held by stalled
/// downloads) or the phase deadline passes, this file and the rest are
/// `not_yet_downloaded`. A failed or panicked fetch is `download_error`; one
/// past the per-file deadline, or still running when the phase deadline
/// passes, is `download_timeout`; its thread keeps its slot until the
/// filesystem answers, and its bytes stay counted against the budget for the
/// rest of the phase.
/// A set cancel flag defers the rest like the phase deadline does.
/// Test: `cancel_flag_stops_the_phase`, `phase_deadline_caps_the_final_wait`,
/// `timed_out_download_keeps_its_budget_share`,
/// `budget_stops_at_the_limit_and_reports_the_rest`,
/// `disk_floor_skips_a_file`, `stalled_fetch_is_released_at_its_deadline`,
/// `download_slots_cap_concurrency`, `phase_deadline_leaves_the_rest_for_the_next_run`,
/// `policy_is_set_on_hydrate_threads_only`.
#[cfg(test)]
pub(crate) async fn hydrate(
    root: &Path,
    candidates: Vec<Candidate>,
    budget: u64,
    limits: &HydrateLimits,
    fetch: FetchFn,
    free_space: FreeSpaceFn,
) -> HydrateOutcome {
    let phase_end = Instant::now() + limits.phase;
    hydrate_until(
        phase_end, root, candidates, budget, limits, fetch, free_space,
    )
    .await
}

/// [`hydrate`] with a phase deadline the caller started earlier (#13170: the
/// root's candidate selection counts against the phase).
pub(crate) async fn hydrate_until(
    phase_end: Instant,
    root: &Path,
    mut candidates: Vec<Candidate>,
    budget: u64,
    limits: &HydrateLimits,
    fetch: FetchFn,
    free_space: FreeSpaceFn,
) -> HydrateOutcome {
    candidates.sort_by(|a, b| a.path.cmp(&b.path));
    let mut out = HydrateOutcome::default();
    let mut waiting: HashMap<PathBuf, u64> = HashMap::new();
    let mut joins: JoinSet<Settled> = JoinSet::new();
    let mut pending = 0u64; // this phase's bytes in flight, for the budget
    let mut rest = candidates.into_iter();
    while let Some(cand) = rest.next() {
        while let Some(done) = joins.try_join_next() {
            settle(&mut out, &mut pending, &mut waiting, done);
        }
        let cancelled = limits
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire));
        if cancelled || Instant::now() >= phase_end {
            out.skip(HydrateSkip::NotYetDownloaded, cand.size);
            for later in rest.by_ref() {
                out.skip(HydrateSkip::NotYetDownloaded, later.size);
            }
            break;
        }
        let committed = out.downloaded_bytes.saturating_add(pending);
        if committed.saturating_add(cand.size) > budget {
            out.skip(HydrateSkip::Budget, cand.size);
            continue;
        }
        // #13170: reserve first, so concurrent phases cannot together cross.
        let (reserved, committed) = InFlight::reserve(&limits.in_flight, cand.size);
        if !above_floor(root, &free_space, committed, limits.disk_floor).await {
            out.skip(HydrateSkip::DiskFloor, cand.size);
            continue;
        }
        let wait_until = phase_end.min(Instant::now() + limits.per_file);
        let permit =
            match tokio::time::timeout_at(wait_until, Arc::clone(&limits.slots).acquire_owned())
                .await
            {
                Ok(Ok(permit)) => permit,
                // Phase over, every slot held by a stalled download, or closed.
                _ => {
                    out.skip(HydrateSkip::NotYetDownloaded, cand.size);
                    for later in rest.by_ref() {
                        out.skip(HydrateSkip::NotYetDownloaded, later.size);
                    }
                    break;
                }
            };
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (path, fetch) = (cand.path.clone(), Arc::clone(&fetch));
        let spawned = std::thread::Builder::new()
            .name("ts-hydrate".into())
            .spawn(move || {
                // Held until this thread ends, even after the phase gave up.
                let (_permit, _reserved) = (permit, reserved);
                let result = crate::core::cloud_fetch::allow_materialize_on_this_thread()
                    .and_then(|()| fetch(&path));
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            tracing::warn!("hydrate: could not start a download thread ({e}) (#13170)");
            out.skip(HydrateSkip::DownloadError, cand.size);
            continue;
        }
        pending = pending.saturating_add(cand.size);
        waiting.insert(cand.path.clone(), cand.size);
        let per_file = limits.per_file;
        joins.spawn(async move {
            let got = tokio::time::timeout(per_file, rx).await;
            (cand, got.map(|r| r.map_err(|_| ())).map_err(|_| ()))
        });
    }
    // #13170: the phase deadline caps the wait for the last downloads too.
    loop {
        match tokio::time::timeout_at(phase_end, joins.join_next()).await {
            Ok(Some(done)) => settle(&mut out, &mut pending, &mut waiting, done),
            Ok(None) => break,
            Err(_) => {
                for size in waiting.into_values() {
                    out.skip(HydrateSkip::DownloadTimeout, size);
                }
                break;
            }
        }
    }
    out
}

fn settle(
    out: &mut HydrateOutcome,
    pending: &mut u64,
    waiting: &mut HashMap<PathBuf, u64>,
    done: Result<Settled, tokio::task::JoinError>,
) {
    let Ok((cand, got)) = done else {
        // The waiter task only awaits a channel; a join error is shutdown.
        return;
    };
    waiting.remove(&cand.path);
    // #13170: a timed-out download may still be running, so its bytes stay
    // committed against this phase's budget; only an end releases them.
    if got.is_ok() {
        *pending = pending.saturating_sub(cand.size);
    }
    match got {
        Ok(Ok(Ok(_))) => {
            out.downloaded_bytes = out.downloaded_bytes.saturating_add(cand.size);
            out.downloaded.push(cand.path);
        }
        Ok(Ok(Err(e))) => {
            tracing::debug!("hydrate: a download failed ({e}) (#13170)");
            out.skip(HydrateSkip::DownloadError, cand.size);
        }
        // The thread ended without answering (it panicked).
        Ok(Err(())) => out.skip(HydrateSkip::DownloadError, cand.size),
        Err(()) => out.skip(HydrateSkip::DownloadTimeout, cand.size),
    }
}

/// Whether free space less `committed` in-flight bytes stays at or above `floor`.
async fn above_floor(root: &Path, free_space: &FreeSpaceFn, committed: u64, floor: u64) -> bool {
    let (root, probe) = (root.to_path_buf(), Arc::clone(free_space));
    let free =
        crate::core::bounded_io::run_bounded(move || probe(&root), Some(Duration::from_secs(30)))
            .await;
    match free {
        Ok(Ok(free)) => free.saturating_sub(committed) >= floor,
        Ok(Err(e)) => {
            tracing::warn!("hydrate: free-space check failed ({e}); not downloading (#13170)");
            false
        }
        Err(_) => false,
    }
}
