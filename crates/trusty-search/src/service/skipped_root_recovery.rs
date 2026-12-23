//! Rescan of `roots.toml` roots a warm-boot probe stall skipped (#12365).
//!
//! Why: a colocated-only index — a `.trusty-search/` under a tracked root with
//! no `indexes.toml` row — is known only through the boot discovery scan. A
//! stalled volume probe partitions its root out before that scan, so nothing
//! knows the index id and no request can name it. Without a rescan it stays
//! dark until a restart.
//! What: [`recover_skipped_roots`] runs from the timeout-recovery ticker. Per
//! held root it re-probes (one probe thread per root at most, see
//! `warm_boot::reprobe`), and once the root answers it scans it under the
//! warm-boot deadline and parks each admissible discovery cold for a lazy load
//! on first request. A root that still stalls, whose stat errors, or whose
//! scan times out or is still running, is kept for the next pass.
//! Test: `stalled_colocated_root_is_counted_then_rescanned`,
//! `skipped_root_whose_stat_errors_stays_held`.

use crate::core::registry::IndexId;
use crate::service::persistence::PersistedIndex;
use crate::service::warm_boot::canonicalize_best_effort;
use crate::service::warm_boot::reprobe::{rescan_root, root_answers};
use crate::service::SearchAppState;

/// Rescan every held skipped root that now answers; return how many cleared.
///
/// Why/What: see the module doc.
/// Test: `stalled_colocated_root_is_counted_then_rescanned`,
/// `skipped_root_whose_stat_errors_stays_held`.
pub async fn recover_skipped_roots(state: &SearchAppState) -> usize {
    let mut cleared = 0;
    for root in state.cold_store.skipped_roots() {
        if !root_answers(&root).await {
            continue;
        }
        // #12365: `None` covers a stat error too, so only a scan that ran clears.
        let Some(found) = rescan_root(&root).await else {
            continue;
        };
        let admitted: Vec<PersistedIndex> =
            found.into_iter().filter(|e| admissible(state, e)).collect();
        tracing::info!(
            root = %root.display(),
            "skipped-root rescan: volume answers — parked {} index(es) cold (#12365)",
            admitted.len()
        );
        state.cold_store.register_cold_entries(admitted);
        state.cold_store.clear_skipped_root(&root);
        cleared += 1;
    }
    cleared
}

/// Whether a rescanned discovery may be parked, by the boot's own rules.
///
/// Why: the boot scan dedups by id and root (#860, #3929) and the boot drops
/// unapproved roots (#767); a rescan must not register what the boot would
/// have refused, or open one corpus under two ids.
/// What: refuses an id already live, cold or failed; a root another live or
/// cold index owns; and a root on the denylist or not approved. An unreadable
/// allowlist admits, as at boot.
/// Test: `stalled_colocated_root_is_counted_then_rescanned`.
fn admissible(state: &SearchAppState, entry: &PersistedIndex) -> bool {
    let id = IndexId::new(entry.id.clone());
    if state.registry.get(&id).is_some()
        || state.cold_store.contains(&id)
        || state.cold_store.is_failed(&id)
    {
        return false;
    }
    let canonical = canonicalize_best_effort(&entry.root_path);
    let live = state.registry.list_handles();
    let cold = state.cold_store.snapshot();
    if crate::service::server::helpers::find_root_path_collision(&live, &cold, &canonical, None)
        .is_some()
    {
        return false;
    }
    // #13137: honours the root's own flagged `Explicit` entry only.
    if crate::allowlist::denial_for_root(&canonical, &state.allowlist_paths, true).is_some() {
        return false;
    }
    !matches!(
        crate::allowlist::sources::resolve_allow_source(&canonical, &state.allowlist_paths),
        Ok(None)
    )
}
