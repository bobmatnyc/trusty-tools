//! Native contact tables with importance tiers, first slice (#13436).
//!
//! Why: the owner wants the assistant to know which people matter, kept apart
//! for work and personal mail, with a readable reason for every tier, and a
//! file the owner can move in and out. Slice 1 builds from Gmail fixtures;
//! live Gmail, Tier 3 labels, CSV and inbox triage come later.
//! What: [`fixture`] reads Gmail message fixtures; [`record`] is the
//! versioned line format and its forward-compatibility rule; [`fold`] builds
//! the work and personal tables and classifies Tier 1 (the owner replied to
//! the contact's mail; sent mail with no reply on record is Tier 1
//! `provisional`, not confirmed) and Tier 2 (a configurable count of messages in a window,
//! `proposed`); [`store`] keeps `<home>/stores/contacts.jsonl`; [`transfer`]
//! is the versioned JSON export and the import preview and apply; [`cli`] is
//! `ta contacts …`. Access is owner-only: the CLI is the only entry, it has
//! no `--as`, and no ask tool reads this store, so no other origin reaches
//! it.
//! Test: `tests` — the whole module; `tests/contacts_cli.rs` drives the binary.

pub mod cli;
pub mod fixture;
pub mod fold;
pub mod record;
pub mod store;
pub mod transfer;

#[cfg(test)]
mod tests;

use thiserror::Error;

pub use fold::{Basis, ContactFold, ContactView, Membership, Settings};
pub use record::{ContactRecord, Direction, Table, TierOverride};
pub use store::{ContactStore, IngestReport};
pub use transfer::{ExportDoc, ImportPlan};

/// Exit status of a refused `ta contacts` request (bad flag or value, a bad
/// fixture or import file, an import with problems).
/// Test: `an_import_with_problems_exits_2_and_writes_nothing` (`tests/contacts_cli.rs`).
pub const EXIT_REFUSED: u8 = 2;

/// Why a contact operation failed.
///
/// Why: the CLI tells a refused request (exit 2) from a store failure
/// (exit 1), so a caller never reads a failed write as success.
/// What: [`Self::is_refusal`] is false only for [`Self::Store`].
/// Test: `an_import_with_problems_exits_2_and_writes_nothing` (`tests/contacts_cli.rs`).
#[derive(Debug, Error)]
pub enum ContactError {
    /// The command line was malformed.
    #[error("{0}\n\n{usage}", usage = cli::CONTACTS_USAGE_SHORT)]
    Usage(String),
    /// A value, fixture or import file was refused.
    #[error("{0}")]
    Invalid(String),
    /// The assistant id names no instance home; the text names the path.
    #[error("{0}")]
    UnknownAssistant(String),
    /// The store could not be opened, locked, read or written.
    #[error("contact store: {0}")]
    Store(#[from] crate::handoff::HandoffError),
}

impl ContactError {
    /// Whether the request itself was refused (exit [`EXIT_REFUSED`]).
    /// Test: `an_import_with_problems_exits_2_and_writes_nothing` (`tests/contacts_cli.rs`).
    pub fn is_refusal(&self) -> bool {
        !matches!(self, Self::Store(_))
    }
}
