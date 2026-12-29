//! The word index of a code index as Tantivy files (#14194, trial).
//!
//! Why: the in-memory BM25 index holds every word of every chunk in memory and
//! is rebuilt after each restart and idle eviction. Tantivy files are opened
//! instead, and the operating system pages them.
//! What: [`word_engine`] reads the daemon's one setting. With `memory`, the
//! default, nothing in this module runs and no file is made. With `tantivy`
//! each index has a [`LexicalLane`]: it follows redb through the change number
//! in `core::corpus::change_stamp`, and opens, rebuilds and flushes the files.
//! redb stays the source of truth; a mismatch or damage ends in a rebuild.
//! After another version of trusty-search has run on the same data, delete
//! `indexes/*/lexical`: an older version edits redb without moving the change
//! number, so files with older words would open.
//! Limits of the trial: unflushed changes are not replayed after a kill, the
//! index is rebuilt; batches always pass through memory; there is no `compare`.
//! Test: `core::lexical::tests`, `core::indexer::tests_word_engine`.

use std::collections::BTreeMap;

mod filter;
mod hidden;
mod index;
mod lane;
mod lane_flush;
mod lane_open;
mod owner;
mod schema;
mod snapshot;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_lane;

pub use filter::WordFilter;
#[cfg(test)]
pub(crate) use lane::TANTIVY_IDS;
pub use lane::{LaneState, LaneStatus, LexicalLane, WordAnswer};
#[cfg(test)]
pub(crate) use lane_open::hold_rebuilds;
pub(crate) use owner::retire as retire_word_index;

/// Changed chunk id -> new document text, or `None` when it was deleted.
pub(crate) type Changes = BTreeMap<String, Option<String>>;

/// Selects the word engine of the daemon: `memory` (default) or `tantivy`.
pub const WORD_ENGINE_ENV: &str = "TRUSTY_LEXICAL_ENGINE";

/// Which word index serves search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WordEngine {
    /// The in-memory BM25 index.
    #[default]
    Memory,
    /// Tantivy files in the daemon's data directory.
    Tantivy,
}

impl WordEngine {
    /// The spelling used by the setting and by status.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Tantivy => "tantivy",
        }
    }

    /// `None` for a spelling this build does not know.
    fn parse(value: &str) -> Option<Self> {
        [Self::Memory, Self::Tantivy]
            .into_iter()
            .find(|e| value.trim().eq_ignore_ascii_case(e.as_str()))
    }
}

/// The engine `value` names; unset or blank means `memory`.
fn engine_named(value: Option<&str>) -> Result<WordEngine, String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(WordEngine::Memory),
        Some(v) => WordEngine::parse(v).ok_or_else(|| {
            format!("{WORD_ENGINE_ENV}={v:?} is not a word engine; use `memory` or `tantivy`")
        }),
    }
}

/// The engine [`WORD_ENGINE_ENV`] asks for, or why it cannot be read. The
/// daemon calls this at start and refuses to run on an error.
pub fn configured_word_engine() -> Result<WordEngine, String> {
    match std::env::var(WORD_ENGINE_ENV) {
        Ok(v) => engine_named(Some(&v)),
        Err(std::env::VarError::NotPresent) => engine_named(None),
        Err(e) => Err(format!("{WORD_ENGINE_ENV}: {e}")),
    }
}

/// [`configured_word_engine`] for a process that is past its start check: an
/// unknown value is logged and means `memory`.
pub fn word_engine() -> WordEngine {
    configured_word_engine().unwrap_or_else(|e| {
        tracing::warn!("{e}; using memory");
        WordEngine::Memory
    })
}
