//! Per-path serialization + panic-safety guard for opening a corpus redb file
//! under concurrency (issue #3659).
//!
//! Why: warm-boot (eager `restore_indexes`), lazy load (`get_or_load_index`),
//! and the `POST /indexes` create/relocate handlers all eventually call
//! `CorpusStore::open` for a given index's `index.redb` via
//! `persistence_loader::build_indexer_from_entry` (and the reindex atomic-swap
//! path in `service::reindex::corpus_swap` re-opens the same live path after a
//! rename/abort). Before an index is registered in `IndexRegistry`, none of
//! the existing dedup guards can see it: the lazy-load path's per-index
//! `Mutex` (`ColdIndexStore::loading_gate`) only covers callers that go
//! through `get_or_load_index`, and the root-path-collision guard in
//! `server::helpers` only rejects a second *registered* handle — it can't see
//! an in-flight, not-yet-registered restore. So an eager warm-boot restore of
//! index `main` racing an explicit `POST /indexes` (re)create of `main`
//! moments after daemon start — before warm-boot has finished registering it
//! — hits `Database::create`/`open` on the SAME on-disk file from two tasks
//! at once with nothing serializing them.
//!
//! redb's on-disk format is not safe to read while another handle is
//! mid-`Database::create`, writing its header / page-manager metadata. A torn
//! read does not always surface as a clean `DatabaseError` — it can trip an
//! internal `assert!`/bounds check in redb's `page_manager` and PANIC (issue
//! #3659: `page_manager.rs:243`, recurring across ~0.29–0.36.1 despite
//! #702/#703's graceful-old-format handling, which only covers a *complete*,
//! non-racing file — it classifies `DatabaseError` variants, but a page-level
//! panic during a torn concurrent read never reaches that classifier).
//!
//! What: [`open_serialized`] closes this gap with a per-canonical-path async
//! mutex (at most one opener in flight for a given file) plus a panic→`Err`
//! boundary, with two additional invariants added after adversarial review
//! (issue #3659 PR #3666 code-critic findings):
//!  - **Bounded wait, never a permanent hang.** `spawn_blocking` work can
//!    never be cancelled — if the underlying blocking redb call wedges
//!    forever (e.g. a TCC-denied/blocked volume, issue #718), naively
//!    wrapping "acquire gate + await the blocking call" in one
//!    `tokio::time::timeout` would only bound how long the FIRST caller waits
//!    before giving up; the mutex guard it was holding would then be dropped
//!    (releasing the gate) while the abandoned blocking-pool thread might
//!    still be mid-write on the file — letting a fresh caller start a SECOND
//!    concurrent open and reintroducing this exact race. Instead, the actual
//!    gate-acquire + open runs as an independent [`tokio::spawn`] task that
//!    keeps holding the mutex for as long as it genuinely runs (mirroring
//!    `warm_boot::restore::restore_one_index_bounded`'s accepted-leak pattern
//!    for the same underlying #718 hazard); `tokio::time::timeout` only
//!    bounds how long THIS caller waits for it, and on timeout the path is
//!    marked "wedged" so every later caller fails fast instead of queuing
//!    behind a possibly-slow-to-finish opener. Critically, this latch is
//!    **not permanent**: the detached attempt itself — not the caller that
//!    gave up — clears the latch the instant it actually finishes, whether
//!    it succeeds or fails, so a transient stall that eventually resolves
//!    (as opposed to a genuinely permanent TCC denial) does not deny the
//!    index for the rest of the process's lifetime (issue #3659 review
//!    round 2 — an earlier version of this fix latched permanently on a
//!    single timeout, trading the original panic for an equally severe
//!    opposite-polarity bug).
//!  - **A repair is waited for, not timed out (#12819).** An open that runs
//!    redb's repair after an unclean shutdown reports it through
//!    `repair_watch`; its caller keeps waiting past the timeout (up to
//!    `REPAIR_WAIT_CAP`), and other openers are refused until it returns. A
//!    caller still queued behind that repair is released at its own timeout.
//!  - **Time before the repair callback counts against the timeout (#12884).**
//!    redb flushes the header before it reports a repair, and a hung volume
//!    hangs in the same stretch, so the caller is not kept waiting there. If
//!    the timeout fires while the file's header says it was not closed
//!    cleanly and no repair has been reported yet, the caller gets
//!    `CorpusOpenTimeout` with `repair_pending` set, whose message names the
//!    pending repair; the attempt runs on and the path is refused until it
//!    returns. The longest a caller waits is the open timeout, or
//!    `REPAIR_WAIT_CAP` once its own attempt reports a repair.
//!  - **Syscall-isolated, stable gate key.** The gate key is derived by
//!    canonicalizing the file's PARENT directory (never the file itself,
//!    which may not exist yet) inside `spawn_blocking` — never on the calling
//!    async task's thread, which would otherwise be the exact #718 Part-3
//!    worker-starvation class for a TCC-denied volume. See [`gate_key`] for
//!    why the parent (not the full path) is canonicalized.
//!
//! Test: `tests` covers (a) N tasks concurrently opening the same path never
//! panic — exactly one wins with a live store, the rest fail cleanly with
//! `DatabaseAlreadyOpen`; (b) a closure that panics (simulating redb's
//! internal `page_manager` assertion) is converted to a typed `Err`, never a
//! raw panic; (c) two DIFFERENT paths do not serialize against each other;
//! (d) the gate key is stable across the file's own creation (not just at a
//! single instant); (e) a wedged opener times out instead of hanging forever,
//! and a subsequent caller for the same path fails fast while it is still
//! genuinely running; (f) once a slow opener actually finishes — `Ok` or
//! `Err` — the latch clears and a NEXT caller gets a fresh, successful
//! attempt, with no daemon restart involved (the round-2 regression case).

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Result};
use tokio::sync::Mutex as AsyncMutex;

use crate::core::corpus::repair_watch::RepairFlags;

/// Typed marker: this caller gave up waiting for an in-flight corpus open
/// (issue #4333, on top of #3659's timeout).
///
/// Why: the timeout path produces no redb error at all — the open never
/// returned — so downstream classification had nothing to match on and every
/// timeout collapsed into the generic "incompatible or corrupted format"
/// wording that prescribes a destructive rebuild. A typed error survives
/// `anyhow` context wrapping and cannot be broken by rewording.
/// What: carries the path and the deadline that elapsed; `Display` reproduces
/// the pre-#4333 message verbatim so log/output consumers are unaffected.
/// #12884: `repair_pending` marks a timeout whose own attempt was about to
/// repair the file; its message says so instead of the ordinary wording.
/// Test: `open_failure::tests::classify_timeout_marker_is_transient`,
/// `a_slow_pre_repair_flush_times_out_as_repair_pending`.
#[derive(Debug, thiserror::Error)]
#[error(
    "corpus open timed out after {timeout:?} for {path} — {}",
    timeout_detail(.repair_pending)
)]
pub(crate) struct CorpusOpenTimeout {
    pub(crate) path: String,
    pub(crate) timeout: std::time::Duration,
    pub(crate) repair_pending: bool,
}

/// The tail of a [`CorpusOpenTimeout`] message (#12884).
fn timeout_detail(repair_pending: &bool) -> &'static str {
    if *repair_pending {
        "the file was not closed cleanly, so the open may be about to repair it (redb \
         reports a repair only after its header flush); the open continues in the \
         background and this path is refused until it returns; retry shortly (issue #12884)"
    } else {
        "an opener is still running; retry shortly (issue #3659)"
    }
}

/// Typed marker: the per-path wedge latch is set, so this caller was refused
/// without attempting an open (issue #4333, on top of #3659's latch).
///
/// Why/What/Test: see [`CorpusOpenTimeout`]; this is the sibling marker for
/// the fail-fast branch, classified as [`crate::core::corpus::CorpusOpenFailure::Contention`].
#[derive(Debug, thiserror::Error)]
// #12819: the refusal ends by itself when the running open returns, so it no
// longer tells the operator to restart the daemon.
#[error(
    "corpus open still running for {path} (a slow open, or a repair after an unclean \
     shutdown) — refusing to race it (issue #3659); the next open after it returns \
     proceeds normally (issue #12819)"
)]
pub(crate) struct CorpusOpenWedged {
    pub(crate) path: String,
}

/// Per-path serialization gate: an async mutex, a "wedged" latch, and a
/// "repairing" flag.
///
/// Why: split out of a bare `Arc<AsyncMutex<()>>` (issue #3659 review finding
/// #1) so a caller that times out waiting for a wedged opener can record that
/// fact for every LATER caller, without needing the mutex itself to ever be
/// released by the wedged attempt (`spawn_blocking` work cannot be cancelled).
/// The latch is never permanent (#3659 review round 2): it clears when the
/// attempts in flight end, not when a caller gives up.
/// #12819: the latch and the count of attempts in flight share one lock. With
/// a bare flag, a caller whose timeout fired as the attempt ended could set
/// the latch after the attempt cleared it, and nothing would clear it again.
/// What: `mutex` serializes attempts; `latch.live` counts attempts spawned and
/// not yet ended; `latch.wedged` is set by a timed-out caller only while
/// `live > 0` and cleared when `live` reaches 0; `repairing` is set by the
/// running attempt's redb repair callback (see `repair_watch`) and cleared
/// when that attempt ends. A new caller is refused while either is set.
/// Test: `wedge_clears_once_the_slow_opener_finishes_ok`,
/// `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`.
struct PathGate {
    mutex: AsyncMutex<()>,
    latch: StdMutex<Latch>,
    repairing: Arc<AtomicBool>,
}

/// Attempts in flight and the wedge latch, read and written together.
#[derive(Default)]
struct Latch {
    live: usize,
    wedged: bool,
}

impl PathGate {
    fn new() -> Self {
        Self {
            mutex: AsyncMutex::new(()),
            latch: StdMutex::new(Latch::default()),
            repairing: Arc::new(AtomicBool::new(false)),
        }
    }

    fn latch(&self) -> std::sync::MutexGuard<'_, Latch> {
        self.latch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `true` while a new opener must be refused rather than queued.
    fn refusing(&self) -> bool {
        self.latch().wedged || self.repairing.load(Ordering::Acquire)
    }

    /// Latch the path for a caller that gave up; a no-op once no attempt is
    /// in flight, since nothing would be left to clear it (#12819).
    fn mark_wedged(&self) {
        let mut latch = self.latch();
        if latch.live > 0 {
            latch.wedged = true;
        }
    }
}

/// One attempt in flight on a [`PathGate`]; its drop ends the attempt.
///
/// Why (issue #3659 review round 3): the clear must fire however the attempt's
/// future ends, so it lives in `Drop`, not in a statement after `run_open`.
/// What: [`Attempt::begin`] counts the attempt before it is spawned. `Drop`
/// clears `repairing` when this attempt held the mutex (`ran`), uncounts it,
/// and clears the wedge latch when no attempt is left. In the attempt's task
/// it is bound after the mutex guard, so it drops first and the next queued
/// attempt never sees this one's flags.
/// Test: `wedge_clears_once_the_slow_opener_finishes_ok`,
/// `wedge_clears_once_the_slow_opener_finishes_err`.
struct Attempt {
    gate: Arc<PathGate>,
    ran: bool,
}

impl Attempt {
    fn begin(gate: Arc<PathGate>) -> Self {
        gate.latch().live += 1;
        Self { gate, ran: false }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if self.ran {
            self.gate.repairing.store(false, Ordering::Release);
        }
        let mut latch = self.gate.latch();
        latch.live = latch.live.saturating_sub(1);
        if latch.live == 0 {
            latch.wedged = false;
        }
    }
}

/// Process-wide registry of per-canonical-path gates.
fn open_gates() -> &'static StdMutex<HashMap<PathBuf, Arc<PathGate>>> {
    static GATES: OnceLock<StdMutex<HashMap<PathBuf, Arc<PathGate>>>> = OnceLock::new();
    GATES.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Best-effort, syscall-isolated gate key for `path`.
///
/// Why (issue #3659 review findings #2 and #3):
///  - **#2 (blocking syscall off the async thread):** a bare
///    `std::fs::canonicalize` call is a `realpath` syscall that can block
///    indefinitely on a TCC-denied / blocked volume — the exact #718 Part-3
///    worker-starvation class this crate already fixed once for the
///    warm-boot scan itself. Isolating it in `spawn_blocking` keeps a hung
///    syscall confined to a blocking-pool thread, never an async worker.
///  - **#3 (TOCTOU on the file's own existence):** canonicalizing the FULL
///    path (including the redb file itself) is time-dependent — a racer
///    keying BEFORE the file exists falls back to the literal path, while a
///    racer keying AFTER the file exists resolves the real canonical path.
///    On macOS `/var` is itself a symlink to `/private/var` (see
///    `allowlist::mod` for the identical caveat), so those two keys can
///    differ even though they name the same file — silently defeating
///    serialization for exactly the racer pair this module exists to guard
///    (an eager warm-boot restore vs. a create/relocate handler for a
///    not-yet-existing corpus file). The PARENT directory, by contrast, is
///    always provisioned up front (`persistence_loader`/`corpus_swap` only
///    ever resolve a path under an already-created data/colocated directory)
///    and does not change identity as a side effect of the file being
///    created inside it, so canonicalizing the parent and rejoining the file
///    name gives every racer the same key regardless of which one wins.
///    Falling back to the literal full path only when the PARENT itself
///    cannot be resolved (the narrower, genuine first-boot-before-any-
///    directory-exists edge case) keeps behavior sane even then.
///
/// What: canonicalizes `path.parent()` inside `spawn_blocking` and rejoins
/// `path.file_name()`; falls back to the literal `path` when there is no
/// parent/file-name component, or when the parent cannot be canonicalized
/// (e.g. it does not exist yet), or if the blocking task itself cannot be
/// joined.
/// Test: `tests::gate_key_is_stable_across_file_creation`.
async fn gate_key(path: &Path) -> PathBuf {
    let owned = path.to_path_buf();
    let for_task = owned.clone();
    tokio::task::spawn_blocking(move || canonicalize_gate_key(&for_task))
        .await
        .unwrap_or(owned)
}

fn canonicalize_gate_key(path: &Path) -> PathBuf {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    match std::fs::canonicalize(parent) {
        Ok(canonical_parent) => canonical_parent.join(file_name),
        Err(_) => path.to_path_buf(),
    }
}

/// Fetch (creating if absent) the gate guarding `path`.
async fn gate_for(path: &Path) -> Arc<PathGate> {
    let key = gate_key(path).await;
    let mut gates = open_gates().lock().unwrap_or_else(|e| e.into_inner());
    gates
        .entry(key)
        .or_insert_with(|| Arc::new(PathGate::new()))
        .clone()
}

/// Read the per-path corpus-open timeout from `TRUSTY_CORPUS_OPEN_TIMEOUT_SECS`
/// (default 30s).
///
/// Why: mirrors `warm_boot::warmboot_index_timeout`'s env-var-overridable
/// pattern, but is defined locally rather than imported from
/// `service::warm_boot` — this module is the low-level corpus-open primitive
/// underneath BOTH `persistence_loader` (service layer) and
/// `service::reindex::corpus_swap`, and `core` must not take a dependency on
/// `service`. Bounds how long any single caller (whether it is the one
/// actually performing the blocking I/O, or a later caller queued behind it)
/// will wait before giving up and marking the path wedged — see
/// `open_serialized`.
/// What: parses the env var as a positive integer number of seconds;
/// missing, unset, zero, or unparsable falls back to 30s.
/// Test: `tests::corpus_open_timeout_reads_env`,
/// `tests::corpus_open_timeout_defaults_without_env`.
fn corpus_open_timeout() -> Duration {
    let secs = std::env::var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(30);
    Duration::from_secs(secs)
}

/// Extract a human-readable message from a caught panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Run `open_fn` (a blocking redb open/create call) serialized per-path and
/// panic-safe (issue #3659).
///
/// Why/What: see module docs. `open_fn` is the exact `CorpusStore::open` (or
/// `open_fresh`) call the caller would otherwise have run directly; this
/// wrapper adds the per-path gate, a bounded wait, and the panic→`Err`
/// boundary without changing what gets opened.
///
/// Safety note on `AssertUnwindSafe`: `open_fn` is required to be `FnOnce`
/// with no shared/aliased mutable state — it is expected to be a plain
/// constructor call (e.g. `move || CorpusStore::open(&path)`) that owns
/// everything it touches and produces a fresh, fully-owned `T` or `Err`. Do
/// NOT pass a closure here that mutates external state through a shared
/// reference (`&mut` behind an `Arc`/`RwLock` captured by the closure) —
/// `catch_unwind` only guarantees memory safety across the unwind, not
/// logical consistency of state a panicking closure left half-mutated.
///
/// Test: `tests::concurrent_opens_of_same_path_serialize_without_panicking`,
/// `tests::panicking_open_becomes_typed_err_not_a_panic`,
/// `tests::different_paths_do_not_serialize`,
/// `tests::wedged_opener_times_out_and_blocks_future_callers_fast`,
/// `tests::wedge_clears_once_the_slow_opener_finishes_ok`,
/// `tests::wedge_clears_once_the_slow_opener_finishes_err`,
/// `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`,
/// `slow_open_of_a_clean_corpus_still_times_out`,
/// `an_opener_queued_before_a_repair_is_released_at_its_own_timeout`,
/// `a_slow_pre_repair_flush_times_out_as_repair_pending`.
pub(crate) async fn open_serialized<F, T>(path: &Path, open_fn: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    let gate = gate_for(path).await;
    let path_display = path.display().to_string();

    // #12819: a repairing attempt refuses new openers too, so none queues
    // behind a repair that can run for minutes.
    if gate.refusing() {
        // #4333: return the TYPED wedge marker, not a bare string, so
        // `CorpusOpenFailure::classify` can recognise contention by downcast
        // and never mislabel it as a corrupted on-disk format.
        return Err(anyhow::Error::new(CorpusOpenWedged { path: path_display }));
    }

    let timeout_dur = corpus_open_timeout();
    let gate_for_task = Arc::clone(&gate);
    let path_for_task = path_display.clone();
    // #12819: only this call's own attempt earns the repair allowance; the
    // gate flag, set by any attempt's repair, only refuses new openers.
    let flags = RepairFlags {
        attempt: Arc::new(AtomicBool::new(false)),
        gate: Arc::clone(&gate.repairing),
        pending: Arc::new(AtomicBool::new(false)),
    };
    let own_repair = Arc::clone(&flags.attempt);
    let repair_pending = Arc::clone(&flags.pending);
    let attempt = Attempt::begin(Arc::clone(&gate));

    // Issue #3659 review finding #1: the gate-acquire + blocking open run as
    // an INDEPENDENT task, so this caller giving up never releases the mutex
    // while the blocking thread may still be writing `path`. The task holds
    // the mutex for as long as the open genuinely runs; the timeout below only
    // bounds how long THIS caller waits. `attempt` ends the attempt when the
    // task's future ends, however it ends (review rounds 2 and 3). A finished
    // attempt's `CorpusStore` is dropped with its unclaimed output, which
    // releases the redb lock.
    let mut handle = tokio::spawn(async move {
        let _permit = gate_for_task.mutex.lock().await;
        let mut attempt = attempt;
        attempt.ran = true;
        run_open(open_fn, path_for_task, flags).await
    });

    let started = std::time::Instant::now();
    let mut repair_logged = false;
    loop {
        match tokio::time::timeout(timeout_dur, &mut handle).await {
            Ok(Ok(result)) => return result,
            Ok(Err(join_err)) => {
                tracing::error!(
                    path = %path_display,
                    "corpus open supervising task panicked ({join_err}) — treating as an \
                     open failure (issue #3659)"
                );
                return Err(anyhow!(
                    "redb corpus open supervising task panicked for {path_display}: {join_err}"
                ));
            }
            // #12819: a repair is progress this daemon started, not a hung
            // volume. Wait it out rather than report a timeout, up to the cap.
            // A caller still queued behind another attempt's repair has no
            // repair of its own and is released at its timeout.
            Err(_elapsed)
                if own_repair.load(Ordering::Acquire) && started.elapsed() < REPAIR_WAIT_CAP =>
            {
                if !repair_logged {
                    repair_logged = true;
                    tracing::warn!(
                        path = %path_display,
                        timeout = ?timeout_dur,
                        "corpus open is repairing after an unclean shutdown and has passed \
                         the open timeout — waiting for the repair; other openers of this \
                         file are refused until it returns (#12819)"
                    );
                }
            }
            Err(_elapsed) => {
                // The spawned attempt is NOT aborted. Latch the path so later
                // callers fail fast; the attempt clears the latch when it ends.
                gate.mark_wedged();
                // #12884: a timeout before this attempt's repair callback fired
                // must not read as a hung open when the header says a repair is next.
                let pending = repair_pending.load(Ordering::Acquire);
                tracing::error!(
                    path = %path_display,
                    timeout = ?timeout_dur,
                    repair_pending = pending,
                    "corpus open wedged past the timeout — a blocking redb open has not yet \
                     returned (likely a TCC-denied/blocked volume, issue #718, a slow disk, \
                     or the header flush before a repair when repair_pending, issue #12884); \
                     this path is refused for new callers until the in-flight attempt \
                     finishes (issue #3659)"
                );
                // #4333: the TYPED timeout marker is classified transient, never
                // as the corrupted format that invites a destructive rebuild.
                return Err(anyhow::Error::new(
                    crate::core::corpus::open_failure::timeout_marker(
                        path_display,
                        timeout_dur,
                        pending,
                    ),
                ));
            }
        }
    }
}

/// How long a caller waits for an open that is repairing the file (#12819).
///
/// Why: redb's repair scans the whole file three times; a 4.29 GB corpus under
/// startup load took well over the 30 s open timeout, and smaller ones took
/// 3 to 8 minutes. The cap only stops a caller waiting forever on a repair
/// that never returns; past it the path is latched as wedged, as before.
const REPAIR_WAIT_CAP: Duration = Duration::from_secs(60 * 60);

/// Whether a new open of `path` would be refused right now (#12819).
///
/// Why: a query against a cold index whose corpus open is still running used
/// to run the whole restore (HNSW load, generation bump, log lines) only to be
/// refused at the open. Asking first costs one gate-key lookup.
/// What: `true` while the path's gate is wedged or repairing. A path with no
/// gate yet is not refused. Creates no gate.
/// Test: `refused_reopen_starts_no_restore_and_serves_once_the_open_returns`.
pub(crate) async fn open_refused(path: &Path) -> bool {
    let key = gate_key(path).await;
    let gates = open_gates().lock().unwrap_or_else(|e| e.into_inner());
    gates.get(&key).is_some_and(|gate| gate.refusing())
}

/// Run the actual blocking `open_fn` on the blocking pool, converting a
/// panic into a typed `Err` (issue #3659). `flags` are made current for any
/// corpus the open repairs (#12819).
async fn run_open<F, T>(open_fn: F, path_display: String, flags: RepairFlags) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    #[cfg(test)]
    let hook_path = path_display.clone();
    let join_result = tokio::task::spawn_blocking(move || {
        crate::core::corpus::repair_watch::run_watched(flags, || {
            let opened = std::panic::catch_unwind(AssertUnwindSafe(open_fn));
            #[cfg(test)]
            test_open_delay(&hook_path);
            opened
        })
    })
    .await;

    match join_result {
        Ok(Ok(inner)) => inner,
        Ok(Err(panic_payload)) => {
            let msg = panic_message(panic_payload.as_ref());
            tracing::error!(
                path = %path_display,
                "corpus open task PANICKED inside redb ({msg}) — converting to a typed \
                 error so the migration/rebuild retry ladder handles it as a normal Err \
                 (issue #3659)"
            );
            Err(anyhow!(
                "redb corpus open panicked for {path_display}: {msg}"
            ))
        }
        Err(join_err) => {
            tracing::error!(
                path = %path_display,
                "corpus open blocking task could not be joined ({join_err}) — treating as \
                 an open failure (issue #3659)"
            );
            Err(anyhow!(
                "redb corpus open task join failure for {path_display}: {join_err}"
            ))
        }
    }
}

/// #12819 test hook: a blocking cost after the open of any path containing the
/// armed fragment, inside the attempt, so a test can make one open outlast
/// `TRUSTY_CORPUS_OPEN_TIMEOUT_SECS` without a slow fixture.
#[cfg(test)]
pub(crate) static TEST_OPEN_DELAY: StdMutex<Option<(String, Duration)>> = StdMutex::new(None);

/// Runs on the blocking-pool thread, so it blocks with `std::thread::sleep`.
#[cfg(test)]
fn test_open_delay(path_display: &str) {
    let delay = TEST_OPEN_DELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(fragment, _)| path_display.contains(fragment.as_str()))
        .map(|(_, d)| *d);
    if let Some(d) = delay {
        std::thread::sleep(d);
    }
}

#[cfg(test)]
#[path = "open_guard_12819_tests.rs"]
mod tests_12819;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::corpus::CorpusStore;
    use std::io::Write;
    use tempfile::tempdir;

    /// Why: the load-bearing regression test for #3659 — N tasks racing to
    /// open/create the SAME redb path must never PANIC. redb itself only
    /// ever allows one *live* `Database` handle per file (a second `open()`
    /// while the first is still held returns the classified
    /// `DatabaseAlreadyOpen` error, by design — see
    /// `corpus_recovery::tests::database_already_open_variant_is_stable`), so
    /// the correct end state for N racing openers is exactly one `Ok` (the
    /// winner, whose store is kept alive for the duration of the test) and
    /// the rest a clean `Err` — never a raw panic from a torn concurrent
    /// read of a half-initialized file. Without the per-path gate, that torn
    /// read is exactly what trips redb's internal `page_manager` assertion
    /// (issue #3659); with it, every loser's `CorpusStore::open` call only
    /// ever runs after the winner's has fully completed, so it always sees a
    /// byte-consistent file (either not-yet-existing or fully committed) and
    /// fails cleanly via `DatabaseAlreadyOpen` instead.
    /// What: spawns 8 tokio tasks that all call `open_serialized` on the same
    /// not-yet-existing path at once; asserts none of them panicked, exactly
    /// one succeeded, and the losers all report `DatabaseAlreadyOpen`.
    /// Test: this test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_opens_of_same_path_serialize_without_panicking() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("shared.redb");

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let p_ref = path.clone();
            let p_open = path.clone();
            tasks.push(tokio::spawn(async move {
                open_serialized(&p_ref, move || CorpusStore::open(&p_open)).await
            }));
        }
        let mut oks = 0;
        let mut already_open_errs = 0;
        let mut stores = Vec::new();
        for task in tasks {
            // `task.await` itself yields `Err` only on a PANIC inside the
            // spawned task — the key assertion. `open_serialized` must never
            // let a panic escape, so every `task.await` here must be `Ok`.
            let result = task
                .await
                .expect("open_serialized must never let a panic escape the task (issue #3659)");
            match result {
                Ok(store) => {
                    oks += 1;
                    stores.push(store); // keep alive so later contenders see DatabaseAlreadyOpen
                }
                Err(e) => {
                    let is_already_open = e
                        .downcast_ref::<redb::DatabaseError>()
                        .map(|db_err| matches!(db_err, redb::DatabaseError::DatabaseAlreadyOpen))
                        .unwrap_or(false);
                    assert!(
                        is_already_open,
                        "a losing opener must fail cleanly with DatabaseAlreadyOpen, not some \
                         other error (which would indicate a torn/racing read): {e}"
                    );
                    already_open_errs += 1;
                }
            }
        }
        assert_eq!(oks, 1, "exactly one racing opener must win the file");
        assert_eq!(
            already_open_errs, 7,
            "every other racing opener must fail cleanly with DatabaseAlreadyOpen"
        );
    }

    /// Why: a garbage/truncated file that trips a genuine redb-internal panic
    /// (not merely a classified `DatabaseError`) must still surface as a
    /// typed `Err` to the caller — never as a raw unwind — so the existing
    /// migration/rebuild retry ladder can consume it like any other failure.
    /// What: writes garbage bytes, then calls `open_serialized` with a closure
    /// that force-panics (simulating a redb-internal panic on a corrupt page)
    /// instead of returning an `Err`; asserts the wrapper still returns `Err`
    /// and the calling task itself never panics.
    /// Test: this test.
    #[tokio::test]
    async fn panicking_open_becomes_typed_err_not_a_panic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("garbage.redb");
        std::fs::File::create(&path)
            .and_then(|mut f| f.write_all(&[0xAB_u8; 4096]))
            .unwrap();

        let result: Result<()> = open_serialized(&path, || -> Result<()> {
            panic!("simulated redb page_manager.rs:243 assertion (issue #3659)");
        })
        .await;

        assert!(
            result.is_err(),
            "a panicking open must be converted to Err, not propagate as a panic"
        );
    }

    /// Why: the gate must be scoped per-path — two callers opening two
    /// DIFFERENT redb files must never block on each other.
    /// What: opens two distinct paths concurrently via `open_serialized` and
    /// asserts both succeed (a shared/global lock covering all paths would
    /// still pass this test functionally, so this is a sanity check that the
    /// per-path design doesn't regress correctness; the concurrency benefit
    /// is structural, not asserted via timing here).
    /// Test: this test.
    #[tokio::test]
    async fn different_paths_do_not_serialize() {
        let dir = tempdir().unwrap();
        let path_a = dir.path().join("a.redb");
        let path_b = dir.path().join("b.redb");

        let a_ref = path_a.clone();
        let a_open = path_a.clone();
        let b_ref = path_b.clone();
        let b_open = path_b.clone();
        let (ra, rb) = tokio::join!(
            open_serialized(&a_ref, move || { CorpusStore::open(&a_open) }),
            open_serialized(&b_ref, move || { CorpusStore::open(&b_open) })
        );
        assert!(ra.is_ok(), "path a must open successfully");
        assert!(rb.is_ok(), "path b must open successfully");
    }

    /// Why (issue #3659 review finding #3): the gate key must be stable
    /// across the file's OWN creation, not just at a single instant. A naive
    /// full-path canonicalize gives a not-yet-existing-file racer a different
    /// key than a racer that arrives after the file exists (on macOS `/var`
    /// is itself a symlink to `/private/var` — see `allowlist::mod` — so this
    /// is a real, not merely theoretical, divergence), silently defeating
    /// serialization for exactly the racer pair this module exists to guard.
    /// What: computes the gate key before the file exists, creates the file,
    /// then computes the gate key again; asserts they are identical.
    /// Test: this IS the test.
    #[tokio::test]
    async fn gate_key_is_stable_across_file_creation() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("shared.redb");

        let key_before = gate_key(&path).await;
        std::fs::File::create(&path).unwrap();
        let key_after = gate_key(&path).await;

        assert_eq!(
            key_before, key_after,
            "the gate key must be stable across the file's own creation — two callers \
             separated by a real file-creation event must still land on the SAME gate"
        );
    }

    /// Why (issue #3659 review finding #1): a wedged opener (one whose
    /// blocking redb call never returns — the exact #718 TCC-denied-volume
    /// class) must not hang its caller forever, and once wedged, later
    /// callers for the SAME path must fail fast rather than queue behind a
    /// possibly-forever-running attempt.
    /// What: sets a short timeout, then calls `open_serialized` with a
    /// closure that blocks (via a real `std::thread::sleep`, simulating a
    /// frozen syscall) far longer than the timeout; asserts the caller is
    /// released at the timeout boundary, not after the full sleep. A second,
    /// fresh call for the same path must then fail near-instantly.
    /// Test: this IS the test.
    #[tokio::test]
    #[serial_test::serial]
    async fn wedged_opener_times_out_and_blocks_future_callers_fast() {
        unsafe { std::env::set_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS", "1") };
        let dir = tempdir().unwrap();
        let path = dir.path().join("wedge.redb");

        let start = std::time::Instant::now();
        let result: Result<()> = open_serialized(&path, || -> Result<()> {
            std::thread::sleep(std::time::Duration::from_secs(3));
            Ok(())
        })
        .await;
        assert!(
            result.is_err(),
            "a wedged opener must time out with Err, not hang forever"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "the caller must be released at the ~1s timeout boundary, not wait out the \
             full 3s blocking sleep: elapsed {:?}",
            start.elapsed()
        );

        let start2 = std::time::Instant::now();
        let result2: Result<()> = open_serialized(&path, || -> Result<()> { Ok(()) }).await;
        assert!(
            result2.is_err(),
            "a path marked wedged must keep refusing new openers"
        );
        assert!(
            start2.elapsed() < std::time::Duration::from_millis(500),
            "a wedged path must fail new callers FAST, not make them wait out another \
             full timeout: elapsed {:?}",
            start2.elapsed()
        );

        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
    }

    /// Why (issue #3659 review round 2, CRITICAL): the wedge latch must NOT
    /// be permanent. An earlier version of this fix set `wedged` on a single
    /// caller timeout and never cleared it anywhere — a transient stall that
    /// eventually resolves (a slow disk, not a genuinely dead TCC-denied
    /// volume) would then permanently deny that index for the daemon's
    /// entire remaining lifetime, an opposite-polarity bug of the same
    /// severity as the panic this module exists to fix.
    /// What: an opener sleeps LONGER than the caller's timeout but then
    /// completes `Ok`. Asserts the FIRST caller gets a timely `Err` (it gave
    /// up waiting), then — after giving the background attempt enough real
    /// wall-clock time to actually finish — asserts a NEXT, fresh caller for
    /// the SAME path succeeds, with NO daemon restart involved. This is the
    /// exact scenario the round-2 review proved was broken.
    /// Test: this IS the test.
    #[tokio::test]
    #[serial_test::serial]
    async fn wedge_clears_once_the_slow_opener_finishes_ok() {
        unsafe { std::env::set_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS", "1") };
        let dir = tempdir().unwrap();
        let path = dir.path().join("slow-then-ok.redb");

        let p_open = path.clone();
        let start = std::time::Instant::now();
        let first: Result<()> = open_serialized(&path, move || -> Result<()> {
            std::thread::sleep(std::time::Duration::from_millis(1_500));
            // Touch the path so the eventual completion is observable, but
            // return a plain `Ok(())` rather than a real `CorpusStore` — this
            // test is about the LATCH lifecycle, not redb's own locking.
            let _ = &p_open;
            Ok(())
        })
        .await;
        assert!(
            first.is_err(),
            "the first caller must time out (Err) rather than wait out the full sleep"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "the first caller must be released at the ~1s timeout boundary: elapsed {:?}",
            start.elapsed()
        );

        // Give the background attempt enough real wall-clock time to finish
        // (it sleeps 1.5s total; the first caller gave up at ~1s, so ~1s
        // more is more than enough margin) and clear the latch itself.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        let start2 = std::time::Instant::now();
        let second: Result<()> = open_serialized(&path, || -> Result<()> { Ok(()) }).await;
        assert!(
            second.is_ok(),
            "a NEXT caller must succeed once the slow opener has actually finished — \
             the latch must not deny the path forever after one timeout: {second:?}"
        );
        assert!(
            start2.elapsed() < std::time::Duration::from_millis(500),
            "once cleared, a fresh caller must proceed immediately, not wait out another \
             timeout: elapsed {:?}",
            start2.elapsed()
        );

        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
    }

    /// Why (issue #3659 review round 2): the same latch-clearing behavior
    /// must hold when the slow opener eventually finishes with an `Err`
    /// (e.g. a genuine but transient I/O error), not just on `Ok` — a NEXT
    /// caller must get a FRESH attempt, not a stale fail-fast-forever state.
    /// What: an opener sleeps longer than the timeout and then returns
    /// `Err`; asserts the first caller times out, then a next caller (with a
    /// plain succeeding `open_fn`) succeeds once the slow one has finished.
    /// Test: this IS the test.
    #[tokio::test]
    #[serial_test::serial]
    async fn wedge_clears_once_the_slow_opener_finishes_err() {
        unsafe { std::env::set_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS", "1") };
        let dir = tempdir().unwrap();
        let path = dir.path().join("slow-then-err.redb");

        let first: Result<()> = open_serialized(&path, || -> Result<()> {
            std::thread::sleep(std::time::Duration::from_millis(1_500));
            Err(anyhow!(
                "simulated transient I/O error that eventually surfaces"
            ))
        })
        .await;
        assert!(first.is_err(), "the first caller must time out");

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        let start2 = std::time::Instant::now();
        let second: Result<()> = open_serialized(&path, || -> Result<()> { Ok(()) }).await;
        assert!(
            second.is_ok(),
            "a NEXT caller must get a FRESH attempt once the slow opener's eventual Err \
             clears the latch, not remain fail-fast-forever: {second:?}"
        );
        assert!(
            start2.elapsed() < std::time::Duration::from_millis(500),
            "once cleared, a fresh caller must proceed immediately: elapsed {:?}",
            start2.elapsed()
        );

        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
    }

    /// Why: pins the env-var parsing contract for `corpus_open_timeout`
    /// (mirroring `warm_boot::warmboot_index_timeout_parses_env_var`).
    /// What: sets the env var to a valid positive integer; asserts it is
    /// honored.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::serial]
    async fn corpus_open_timeout_reads_env() {
        unsafe { std::env::set_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS", "7") };
        assert_eq!(corpus_open_timeout(), Duration::from_secs(7));
        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
    }

    /// Why: an unset/invalid/zero env var must fall back to the 30s default
    /// rather than panicking or producing a zero-duration timeout.
    /// What: removes the env var and asserts the default; sets it to `"0"`
    /// and asserts the default still applies.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::serial]
    async fn corpus_open_timeout_defaults_without_env() {
        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
        assert_eq!(corpus_open_timeout(), Duration::from_secs(30));
        unsafe { std::env::set_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS", "0") };
        assert_eq!(corpus_open_timeout(), Duration::from_secs(30));
        unsafe { std::env::remove_var("TRUSTY_CORPUS_OPEN_TIMEOUT_SECS") };
    }
}
