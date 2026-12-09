//! Test seam: hang the volume probe for chosen roots (#12365).
//!
//! Why: a probe stall cannot be produced on demand — `std::fs::metadata` on a
//! local tempdir always answers. The #12365 regression tests need the probe to
//! hang for one root, then answer again, to prove a probe-skipped index comes
//! back without a restart.
//! What: `StallProbe::stalling(prefix)` arms a process-global stall; every probe
//! thread whose target is under `prefix` waits until the guard drops. Disarmed,
//! which is every non-test build, `wait_while_stalled` is one `Relaxed` load.
//! Test: `probe_stalled_entry_is_parked_cold_not_dropped`,
//! `probe_skipped_index_waits_for_its_volume_then_loads`.
//!
//! Not `#[cfg(test)]`: the boot test lives in the `trusty-search` BIN target,
//! which links this lib compiled without `cfg(test)` (same reason as
//! `fs_discovery::walk_probe`). Only one stall may be armed at a time, so its
//! users are `#[serial_test::serial]`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Whether a stall is armed. Read by every probe thread; the mutex is not.
static ARMED: AtomicBool = AtomicBool::new(false);
/// The stalled subtree, raw and canonical, or `None` when disarmed.
static STALLED: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

/// An armed probe stall. Releases every stalled probe thread on drop.
pub struct StallProbe;

impl StallProbe {
    /// Hang every probe of a path at or under `prefix` until this guard drops.
    pub fn stalling(prefix: &Path) -> Self {
        let canonical = prefix
            .canonicalize()
            .unwrap_or_else(|_| prefix.to_path_buf());
        *STALLED.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((prefix.to_path_buf(), canonical));
        ARMED.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for StallProbe {
    fn drop(&mut self) {
        ARMED.store(false, Ordering::SeqCst);
        *STALLED.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Whether `path` is under the armed stall.
fn is_stalled(path: &Path) -> bool {
    if !ARMED.load(Ordering::Relaxed) {
        return false;
    }
    STALLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|(raw, canonical)| path.starts_with(raw) || path.starts_with(canonical))
}

/// Block the calling probe thread while `path` is under an armed stall.
///
/// Called only from bare probe threads, never from an async worker.
pub(crate) fn wait_while_stalled(path: &Path) {
    while is_stalled(path) {
        std::thread::sleep(Duration::from_millis(10));
    }
}
