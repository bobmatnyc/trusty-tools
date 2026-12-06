//! Tells the per-path open gate that a corpus open is running redb's repair
//! (#12819).
//!
//! Why: a stop that cannot close a corpus leaves it for redb's repair on the
//! next open, and that repair walks the whole file three times. On a 4.29 GB
//! corpus under startup load it ran far past the 30 s open timeout, so the
//! open was reported wedged and the index refused for as long as the repair
//! ran. A repair is progress the daemon started, not a hung volume, so the
//! gate must be able to tell the two apart.
//! What: [`run_watched`] makes a flag current on the blocking thread for the
//! duration of one open; [`repair_callback`] captures that flag, and redb calls
//! the callback when (and only when) the open starts a repair. The gate in
//! `open_guard` owns the flag and clears it when the attempt ends.
//! Test: `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`,
//! `slow_open_of_a_clean_corpus_still_times_out`.

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

thread_local! {
    static CURRENT: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Restores the previous flag when the watched call ends, even on unwind.
struct Restore(Option<Arc<AtomicBool>>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Run `f` with `flag` as the repair flag for any corpus it opens.
pub(crate) fn run_watched<R>(flag: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|current| current.borrow_mut().replace(flag));
    let _restore = Restore(previous);
    f()
}

/// The redb repair callback for an open of `path` on this thread.
///
/// Why: redb runs the repair inside `Database::create`, on the calling thread,
/// and reports it only through this callback.
/// What: sets the flag [`run_watched`] made current (none outside a gated
/// open) and logs once per open that the corpus is being repaired. Never
/// aborts the repair.
/// Test: `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`.
pub(crate) fn repair_callback(path: &Path) -> impl Fn(&mut redb::RepairSession) + 'static {
    let flag = CURRENT.with(|current| current.borrow().clone());
    let path = path.display().to_string();
    move |session: &mut redb::RepairSession| {
        let first = flag
            .as_ref()
            .is_none_or(|flag| !flag.swap(true, Ordering::AcqRel));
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
