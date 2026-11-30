//! Single-flight re-probe of a root its warm-boot volume probe skipped
//! (#12365).
//!
//! Why: a probe-skipped index is parked cold so a later request can load it.
//! Loading it straight away on a volume that still hangs would cost one leaked
//! blocking thread per request and, on the restore timeout, mark the entry
//! failed for the daemon's lifetime. Re-probing first answers that request with
//! a retryable 503 instead.
//! What: [`root_answers`] runs `std::fs::metadata` on a bare OS thread under the
//! warm-boot probe deadline. While an earlier probe of the same root has not
//! returned, it spawns nothing and answers `false`, so a hung volume holds at
//! most one probe thread per root however many requests arrive.
//! Test: `probe_skipped_index_waits_for_its_volume_then_loads`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::service::persistence::PersistedIndex;

/// Roots with a probe thread still outstanding.
static IN_FLIGHT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Whether `root` answers a `stat` within the warm-boot volume-probe deadline.
///
/// Why: see the module doc — a request must not hang on, or permanently fail,
/// an index whose volume is still stalled.
/// What: `false` at once when a probe of `root` is still outstanding;
/// otherwise spawns one detached probe thread and waits up to
/// `TRUSTY_WARMBOOT_VOLUME_PROBE_SECS` (default 5 s) without blocking an async
/// worker. Any answer from the kernel, an error included, counts as answering,
/// as in the boot probe. The thread clears its root on return.
/// Test: `probe_skipped_index_waits_for_its_volume_then_loads`.
pub(crate) async fn root_answers(root: &Path) -> bool {
    {
        let mut guard = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
        let set = guard.get_or_insert_with(HashSet::new);
        if !set.insert(root.to_path_buf()) {
            return false;
        }
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let owned = root.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("ts-reprobe".into())
        .spawn(move || {
            super::stall_probe::wait_while_stalled(&owned);
            let _ = std::fs::metadata(&owned);
            clear_in_flight(&owned);
            // The receiver may have timed out and gone; nothing to report then.
            let _ = tx.send(());
        });
    if let Err(e) = spawned {
        tracing::warn!(root = %root.display(), "lazy-load: could not spawn re-probe: {e}");
        clear_in_flight(root);
        return false;
    }
    let answered = matches!(
        tokio::time::timeout(super::probe::volume_probe_timeout(), rx).await,
        Ok(Ok(()))
    );
    if !answered {
        tracing::warn!(
            root = %root.display(),
            "lazy-load: volume probe for a probe-skipped index still stalls — \
             answering 503 and leaving it parked (#12365)"
        );
    }
    answered
}

/// Forget the outstanding probe of `root`.
fn clear_in_flight(root: &Path) {
    if let Some(set) = IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        set.remove(root);
    }
}

/// Scan one skipped `roots.toml` root for colocated indexes, bounded (#12365).
///
/// Why: a root the boot discovery scan skipped has no known index ids, so the
/// only way back is to scan it once its volume answers.
/// What: runs the boot's per-root scan on the blocking pool under the
/// warm-boot per-index deadline. `None` on timeout or a panicked scan (the
/// caller keeps the root for the next pass); otherwise one colocated entry per
/// discovered index.
/// Test: `stalled_colocated_root_is_counted_then_rescanned`.
pub(crate) async fn rescan_root(root: &Path) -> Option<Vec<PersistedIndex>> {
    let owned = root.to_path_buf();
    let scan = tokio::task::spawn_blocking(move || super::scan::scan_one_root(&owned));
    match tokio::time::timeout(super::warmboot_index_timeout(), scan).await {
        Ok(Ok(found)) => Some(
            found
                .into_iter()
                .map(|d| PersistedIndex {
                    id: d.id,
                    root_path: d.root_path,
                    colocated: true,
                    ..Default::default()
                })
                .collect(),
        ),
        _ => {
            tracing::warn!(
                root = %root.display(),
                "skipped-root rescan did not finish — kept for the next pass (#12365)"
            );
            None
        }
    }
}
