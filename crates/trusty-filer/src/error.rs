//! The errors of plan, apply and undo.

use std::path::{Path, PathBuf};

/// Why a call did nothing.
///
/// Why: every variant means that no file was moved. A failure after the first
/// move is not an error; it is part of the returned receipt.
/// What: one variant per cause, each with the path or rule it is about.
/// Test: `apply_refuses_a_stale_plan_whole`, `plan_refuses_a_source_that_escapes_by_symlink`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FilerError {
    /// A path, after symlinks are resolved, is not in a granted folder.
    #[error("{} is outside the granted folders", path.display())]
    OutsideScope {
        /// The path as resolved.
        path: PathBuf,
    },
    /// A rule cannot be used.
    #[error("rule {index}: {reason}")]
    Rule {
        /// Position in the rule list, from 1.
        index: usize,
        /// What is wrong with it.
        reason: String,
    },
    /// A path is protected, or its volume or cloud state does not allow a move.
    #[error("{} refused: {reason}", path.display())]
    Refused {
        /// The refused path.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// A source is gone or changed since the plan was made.
    #[error("the plan is stale: {} {reason}", path.display())]
    Stale {
        /// The source.
        path: PathBuf,
        /// What changed.
        reason: String,
    },
    /// A destination exists, or exists under an equal name.
    #[error("{} is taken by {}", path.display(), by.display())]
    Taken {
        /// The wanted path.
        path: PathBuf,
        /// The entry that has the name.
        by: PathBuf,
    },
    /// The receipt file cannot be written at this place.
    #[error("receipt location {}: {reason}", path.display())]
    ReceiptLocation {
        /// The given location.
        path: PathBuf,
        /// Why not.
        reason: String,
    },
    /// The receipt file cannot be understood.
    #[error("receipt {} is damaged: {reason}", path.display())]
    ReceiptDamaged {
        /// The receipt file.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// A plan or receipt has a format version this library does not know.
    #[error("unknown format version {found}, expected {expected}")]
    Format {
        /// The version in the data.
        found: u32,
        /// The version this library writes.
        expected: u32,
    },
    /// An operating system call failed.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path it was about.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
}

impl FilerError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    /// Whether the cause is that nothing is at the path.
    pub(crate) fn is_not_found(&self) -> bool {
        matches!(self, Self::Io { source, .. } if is_not_found(source))
    }

    pub(crate) fn refused(path: &Path, reason: impl Into<String>) -> Self {
        Self::Refused {
            path: path.to_path_buf(),
            reason: reason.into(),
        }
    }

    pub(crate) fn stale(path: &Path, reason: impl Into<String>) -> Self {
        Self::Stale {
            path: path.to_path_buf(),
            reason: reason.into(),
        }
    }
}

/// Whether an error says that nothing is at the path.
pub(crate) fn is_not_found(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory)
}
