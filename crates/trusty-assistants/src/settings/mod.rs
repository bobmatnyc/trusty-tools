//! `ta settings <family> <get|set>`: the configuration the native app edits
//! (#14063).
//!
//! Why: the native Mac app calls the console's project, search-index, skill,
//! sign-in and profile routes. The console has no Cargo edge on this crate
//! (ruling Df0), so it runs `ta settings …` as a subprocess, as it does for
//! `ta plan`, and serves the one JSON object the verb prints.
//! What: one file per family: [`project`], [`profile`], [`indexes`],
//! [`skills`], [`sign_ins`] and [`memory`] (#14068), [`projects`] for the
//! owner-made project list (#14069), and [`channels`] (#14066); [`cli`] parses the command line. A refused
//! request is a [`SettingsError`] whose message starts with its
//! [`SettingsError::kind`], and exits [`EXIT_REFUSED`]; the console maps the
//! kind to a status. A failure that a retry may fix exits 1. No error path
//! answers a default or an empty result.
//! Test: `tests` — the whole module; `tests/assistants_config.rs` in
//! trusty-console drives the routes over a fake `ta`.

// #14066: one assistant's channel bindings, read and saved.
pub mod channels;
pub mod cli;
pub mod indexes;
// #14068: the drawers of the assistant's own palace, read only.
pub mod memory;
pub mod profile;
pub mod project;
// #14069: the owner-made project list.
pub mod projects;
pub mod sign_ins;
pub mod skills;

#[cfg(test)]
mod tests;

use std::path::Path;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::assistants::{AssistantHome, AssistantInstanceId};

/// Exit status of a refused `ta settings` request; the same value as
/// `crate::plan::EXIT_REFUSED`, which the console's `run_ta` reads.
/// Test: `tests::every_refusal_kind_leads_its_message`.
pub const EXIT_REFUSED: u8 = 2;

/// Why a `ta settings` request produced no result.
///
/// Why: the console must tell a stale revision (`409`) from an unknown
/// instance (`404`) from a bad value (`400`), and all of them from a failure
/// a retry may fix. The exit status carries only refused or failed, so the
/// message carries the kind.
/// What: every variant but [`Self::Failed`] is a refusal; its message is
/// `<kind>: <reason>`, kind from [`Self::kind`].
/// Test: `tests::every_refusal_kind_leads_its_message`.
#[derive(Debug, Error)]
pub enum SettingsError {
    /// The command line was malformed.
    #[error("invalid: {0}\n\n{usage}", usage = cli::SETTINGS_USAGE_SHORT)]
    Usage(String),
    /// A value the request carries is not usable.
    #[error("invalid: {0}")]
    Invalid(String),
    /// The instance or the profile does not exist.
    #[error("not_found: {0}")]
    NotFound(String),
    /// The backing file changed since the client read its revision.
    #[error("stale_revision: the {0} changed since it was read; reload it and try again")]
    StaleRevision(&'static str),
    /// Another instance claims the project directory.
    #[error("claimed: {0}")]
    Claimed(String),
    /// #14069: the root or the assistant is already in the project.
    #[error("duplicate: {0}")]
    Duplicate(String),
    /// A service the read needs (trusty-search) did not answer.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// #14068: the assistant's memory palace does not exist.
    #[error("palace_missing: {0}")]
    PalaceMissing(&'static str),
    /// #14068: the palace is, or may be, another reader's; nothing was read.
    #[error("palace_refused: {0}")]
    PalaceRefused(&'static str),
    /// #14068: the named service did not answer in time.
    #[error("timeout: {0} did not answer in time")]
    Timeout(&'static str),
    /// A file or a store could not be read or written; exit 1.
    #[error("{0}")]
    Failed(String),
}

impl SettingsError {
    /// The refusal kind that leads the message, or `None` for [`Self::Failed`].
    /// Test: `tests::every_refusal_kind_leads_its_message`.
    pub fn kind(&self) -> Option<&'static str> {
        match self {
            Self::Usage(_) | Self::Invalid(_) => Some("invalid"),
            Self::NotFound(_) => Some("not_found"),
            Self::StaleRevision(_) => Some("stale_revision"),
            Self::Claimed(_) => Some("claimed"),
            Self::Duplicate(_) => Some("duplicate"),
            Self::Unavailable(_) => Some("unavailable"),
            Self::PalaceMissing(_) => Some("palace_missing"),
            Self::PalaceRefused(_) => Some("palace_refused"),
            Self::Timeout(_) => Some("timeout"),
            Self::Failed(_) => None,
        }
    }

    /// Whether the request itself was refused (exit [`EXIT_REFUSED`]).
    pub fn is_refusal(&self) -> bool {
        self.kind().is_some()
    }
}

/// The revision of a backing file: the SHA-256 of its content, hex.
///
/// Why: the scheme `operations::agent_channels` uses, so a client compares
/// one opaque string; an absent file is the revision of the empty text.
/// Test: `tests::the_revision_is_the_sha256_of_the_content`.
pub fn revision_of(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.as_bytes()))
}

/// The text of `path`, or `None` when it does not exist.
///
/// # Errors
///
/// [`SettingsError::Failed`] for any other read failure, never `None`.
pub(crate) fn read_optional(path: &Path) -> Result<Option<String>, SettingsError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SettingsError::Failed(format!(
            "`{}` could not be read ({e})",
            path.display()
        ))),
    }
}

/// The home of instance `raw` under `root`, which must exist.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for an id that is not an instance id,
/// [`SettingsError::NotFound`] when `root` holds no such home.
/// Test: `tests::an_unknown_instance_is_not_found`.
pub fn instance_home(root: &Path, raw: &str) -> Result<AssistantHome, SettingsError> {
    let id = AssistantInstanceId::new(raw).map_err(|e| SettingsError::Invalid(e.to_string()))?;
    let home = AssistantHome::under(root, id);
    if !home.exists() {
        return Err(SettingsError::NotFound(format!(
            "there is no assistant instance `{raw}`"
        )));
    }
    Ok(home)
}
