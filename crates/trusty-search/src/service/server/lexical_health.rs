//! Which word index is in use, for index status and `search.health` (#14194).
//!
//! Why: during the Tantivy trial an operator must see which engine answers and
//! whether its files are being opened, rebuilt or have failed.
//! What: [`LexicalHealth`] for the whole daemon, [`add_status_fields`] for one
//! index. With `memory` only `lexical_engine` is present.
//! Test: `tests_14194`.

use serde::Serialize;

use crate::core::indexer::CodeIndexer;
use crate::core::registry::IndexRegistry;

/// The `lexical_*` keys of `search.health`.
#[derive(Serialize)]
pub(super) struct LexicalHealth {
    /// `memory` or `tantivy`: the engine the daemon's setting names.
    lexical_engine: &'static str,
    /// The worst word-index state over the loaded indexes, leaving out one
    /// that is locked for writing now. Absent with `memory` and while no index
    /// is loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    lexical_state: Option<&'static str>,
}

impl LexicalHealth {
    pub(super) fn of(registry: &IndexRegistry) -> Self {
        let handles = registry.list_handles();
        let states = handles.iter().filter_map(|handle| {
            let indexer = handle.indexer.try_read().ok()?;
            Some(indexer.lexical_lane()?.state())
        });
        Self {
            lexical_engine: crate::core::lexical::word_engine().as_str(),
            lexical_state: states.max().map(|s| s.as_str()),
        }
    }
}

/// Add the `lexical_*` keys to the status `body` of one index.
pub(super) fn add_status_fields(indexer: &CodeIndexer, body: &mut serde_json::Value) {
    body["lexical_engine"] = indexer.word_engine().as_str().into();
    if let Some(l) = indexer.lexical_status() {
        body["lexical_state"] = l.state.as_str().into();
        body["lexical_chunks"] = l.chunks.into();
        body["lexical_pending"] = l.pending.into();
        body["lexical_rebuild_reason"] = l.rebuild_reason.into();
        body["lexical_last_error"] = l.last_error.into();
    }
}
