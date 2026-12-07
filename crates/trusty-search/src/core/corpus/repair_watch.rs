//! Tells the per-path open gate that a corpus open is running redb's repair
//! (#12819).
//!
//! Why: a stop that cannot close a corpus leaves it for redb's repair on the
//! next open, and that repair walks the whole file three times. On a 4.29 GB
//! corpus under startup load it ran far past the 30 s open timeout, so the
//! open was reported wedged and the index refused for as long as the repair
//! ran. A repair is progress the daemon started, not a hung volume, so the
//! gate must be able to tell the two apart.
//! What: [`run_watched`] makes a [`RepairFlags`] pair current on the blocking
//! thread for the duration of one open; [`repair_callback`] captures it, and
//! redb calls the callback when (and only when) the open starts a repair. The
//! gate in `open_guard` owns both flags and clears the gate flag when the
//! attempt ends. #12884: redb flushes the header before it calls the
//! callback, so [`repair_callback`] also reads the header first and sets
//! `pending` when the file was not closed cleanly; a timeout in that stretch
//! then says a repair is pending.
//! Test: `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`,
//! `slow_open_of_a_clean_corpus_still_times_out`,
//! `an_opener_queued_before_a_repair_is_released_at_its_own_timeout`,
//! `a_slow_pre_repair_flush_times_out_as_repair_pending`,
//! `unclean_header_is_read_as_repair_pending`.

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

thread_local! {
    static CURRENT: RefCell<Option<RepairFlags>> = const { RefCell::new(None) };
}

/// The flags one gated open's repair sets (#12819, #12884).
///
/// Why: only the attempt that is itself repairing may wait past the open
/// timeout, while every new opener of the file must be refused during it.
/// What: `attempt` belongs to one `open_serialized` call; `gate` is the
/// per-path flag that refuses new openers. The callback sets both. `pending`
/// belongs to the attempt too and is set before redb runs, from the header.
/// Test: `an_opener_queued_before_a_repair_is_released_at_its_own_timeout`,
/// `a_slow_pre_repair_flush_times_out_as_repair_pending`.
#[derive(Clone)]
pub(crate) struct RepairFlags {
    pub(crate) attempt: Arc<AtomicBool>,
    pub(crate) gate: Arc<AtomicBool>,
    // #12884: the header says redb may repair; the callback has not fired yet.
    pub(crate) pending: Arc<AtomicBool>,
}

/// Restores the previous flags when the watched call ends, even on unwind.
struct Restore(Option<RepairFlags>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Run `f` with `flags` as the repair flags for any corpus it opens.
pub(crate) fn run_watched<R>(flags: RepairFlags, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|current| current.borrow_mut().replace(flags));
    let _restore = Restore(previous);
    f()
}

/// The redb repair callback for an open of `path` on this thread.
///
/// Why: redb runs the repair inside `Database::create`, on the calling thread,
/// and reports it only through this callback.
/// What: inside a gated open, first sets `pending` when the file's header
/// says it was not closed cleanly (#12884). The callback sets both flags
/// [`run_watched`] made current (none outside a gated open) and logs once per
/// open that the corpus is being repaired. Never aborts the repair.
/// Test: `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`,
/// `a_slow_pre_repair_flush_times_out_as_repair_pending`.
pub(crate) fn repair_callback(path: &Path) -> impl Fn(&mut redb::RepairSession) + 'static {
    let flags = CURRENT.with(|current| current.borrow().clone());
    // #12884: redb rewrites and flushes the header before the callback runs;
    // that flush can outlast the open timeout, so record the pending repair now.
    if let Some(flags) = &flags {
        if header_requires_recovery(path) {
            flags.pending.store(true, Ordering::Release);
        }
    }
    let path = path.display().to_string();
    move |session: &mut redb::RepairSession| {
        let first = flags.as_ref().is_none_or(|flags| {
            flags.gate.store(true, Ordering::Release);
            !flags.attempt.swap(true, Ordering::AcqRel)
        });
        if first {
            tracing::warn!(
                path = %path,
                "corpus: repairing after an unclean shutdown — opens of this file wait for \
                 the repair instead of timing out (#12819)"
            );
        }
        tracing::debug!(path = %path, progress = session.progress(), "corpus repair progress");
    }
}

/// redb's file magic, and the god-byte bit it keeps set while a handle has the
/// file open (redb 4.x `tree_store::page_store::header`).
const REDB_MAGIC: [u8; 9] = [b'r', b'e', b'd', b'b', 0x1A, 0x0A, 0xA9, 0x0D, 0x0A];
const RECOVERY_REQUIRED_BIT: u8 = 2;

/// Whether `path`'s redb header says the file was not closed cleanly (#12884).
///
/// Why: the timeout message must tell a repair that has not started yet from
/// a hung open, and redb reports a repair only after its header flush.
/// What: reads the magic and the god byte. `true` means redb will check the
/// file and may repair it; a file that two-phase commit left consistent is
/// opened without one. A short or unreadable header reads `false`: it only
/// chooses the timeout wording, never whether the open runs or is waited for.
/// Test: `unclean_header_is_read_as_repair_pending`.
pub(crate) fn header_requires_recovery(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; REDB_MAGIC.len() + 1];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    if let Err(e) = read {
        tracing::debug!(path = %path.display(), error = %e, "corpus header unreadable (#12884)");
        return false;
    }
    header[..REDB_MAGIC.len()] == REDB_MAGIC
        && header[REDB_MAGIC.len()] & RECOVERY_REQUIRED_BIT != 0
}
