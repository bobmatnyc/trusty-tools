//! The lazy-load path's pre-restore check for a corpus whose open is still
//! running (#12819).
//!
//! Why: kept out of `index_resolve` so that file carries only the call site.
//! What: [`corpus_open_refused`], called by `resolve_or_load_index` before it
//! runs a restore.
//! Test: `refused_reopen_starts_no_restore_and_serves_once_the_open_returns`,
//! `repairing_open_registers_the_index_once_it_finishes`.

use crate::core::registry::IndexId;

use super::state::SearchAppState;

/// `Some(retry_after_secs)` when the cold index's corpus open would be refused
/// now (#12819).
///
/// Why: each refused query used to run the whole restore before the open
/// refused it, and log three lines doing so.
/// What: resolves the entry's redb path and asks `open_refused`; logs the
/// refusal at WARN once per index per minute, at DEBUG otherwise.
/// Test: `refused_reopen_starts_no_restore_and_serves_once_the_open_returns`.
pub(super) async fn corpus_open_refused(state: &SearchAppState, index_id: &IndexId) -> Option<u64> {
    let entry = state.cold_store.get_persisted(index_id)?;
    let redb = crate::service::persistence::corpus_redb_path_for_entry(&entry).ok()?;
    if !crate::core::corpus::open_refused(&redb).await {
        return None;
    }
    if crate::core::corpus::refusal_log::first_in_window(&index_id.0) {
        tracing::warn!(
            index_id = %index_id.0,
            path = %redb.display(),
            "lazy-load: an earlier open of this corpus is still running (a slow open or a \
             repair after an unclean shutdown) — answering index_loading until it returns; \
             logged once a minute (#12819)"
        );
    } else {
        tracing::debug!(index_id = %index_id.0, "lazy-load: corpus open still refused (#12819)");
    }
    Some(crate::service::lazy_loader::cold_reload_timeout().as_secs())
}
