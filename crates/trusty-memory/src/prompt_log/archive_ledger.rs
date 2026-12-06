//! Read side of the archive ledger the prompt-log prune checks (#12739).
//!
//! Why: the prompt log is archived to object storage by `tm archive run`,
//! which appends one ledger line per file only after the destination confirmed
//! the upload. The prune must delete an old file only when that line exists
//! and still describes the bytes on disk; otherwise a file that never left the
//! machine is lost.
//! What: [`ARCHIVE_LEDGER_FILENAME`] names the ledger inside the prompt-log
//! directory; [`Ledger::load`] reads it; [`Ledger::confirm`] answers for one
//! file. Every failure answers "not confirmed" — the caller keeps the file.
//! This crate only READS the ledger; it holds no network or upload code.
//! Test: `archive_ledger_tests.rs` and `writer_prune_tests.rs`.
//!
//! # Line format (written by `tm archive run`)
//!
//! One JSON object per line. This module reads two fields: `file` (the file
//! name, no directory) and `sha256` (lowercase hex of the file's bytes as they
//! were when uploaded). Other fields (`key`, `uploaded_at`, `source`) are
//! ignored here.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Ledger file name inside the prompt-log directory.
pub const ARCHIVE_LEDGER_FILENAME: &str = ".archive-ledger.jsonl";

/// The two fields of a ledger line this crate reads.
#[derive(Deserialize)]
struct LedgerLine {
    file: String,
    sha256: String,
}

/// The ledger as loaded, or why it could not be.
///
/// Why: "no ledger", "unreadable ledger" and "no line for this file" all mean
/// keep the file, but the warning should say which.
/// What: `Loaded` maps a file name to every sha256 recorded for it, plus a
/// count of lines that did not parse; `Unavailable` carries the reason.
/// Test: `missing_ledger_is_unavailable`, `malformed_lines_confirm_nothing`.
#[derive(Debug)]
pub(super) enum Ledger {
    /// Parsed lines, keyed by file name.
    Loaded {
        /// File name → recorded sha256 values.
        lines: HashMap<String, HashSet<String>>,
        /// Lines that were not a valid ledger record.
        malformed: usize,
    },
    /// The ledger could not be read at all.
    Unavailable(String),
}

/// Why one file may not be deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The ledger is missing or unreadable.
    NoLedger(String),
    /// The ledger has no line for this file.
    NoLine,
    /// Lines exist, but none matches the file's current sha256.
    ShaMismatch,
    /// The file itself could not be hashed.
    Unhashable(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoLedger(reason) => write!(f, "archive ledger unavailable ({reason})"),
            Self::NoLine => f.write_str("no archive ledger line"),
            Self::ShaMismatch => f.write_str("archive ledger sha256 does not match the file"),
            Self::Unhashable(reason) => write!(f, "file could not be hashed ({reason})"),
        }
    }
}

impl Ledger {
    /// Read the ledger at `path`.
    ///
    /// What: a missing or unreadable file is [`Ledger::Unavailable`]; each
    /// line that is not a JSON object with string `file` and `sha256` is
    /// counted as malformed and confirms nothing.
    /// Test: `missing_ledger_is_unavailable`, `malformed_lines_confirm_nothing`.
    pub(super) fn load(path: &Path) -> Self {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) => return Self::Unavailable(format!("{}: {e}", path.display())),
        };
        let mut lines: HashMap<String, HashSet<String>> = HashMap::new();
        let mut malformed = 0usize;
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<LedgerLine>(line) {
                Ok(rec) if !rec.file.is_empty() && !rec.sha256.is_empty() => {
                    lines
                        .entry(rec.file)
                        .or_default()
                        .insert(rec.sha256.to_ascii_lowercase());
                }
                _ => malformed += 1,
            }
        }
        Self::Loaded { lines, malformed }
    }

    /// Lines that did not parse, for the prune warning.
    pub(super) fn malformed(&self) -> usize {
        match self {
            Self::Loaded { malformed, .. } => *malformed,
            Self::Unavailable(_) => 0,
        }
    }

    /// Whether the ledger confirms `path` (named `name`) was uploaded as-is.
    ///
    /// What: `Ok(())` only when a line names `name` with the sha256 of the
    /// file's current bytes. The file is hashed only when a line names it.
    /// Test: `confirm_requires_a_matching_sha`, `malformed_lines_confirm_nothing`.
    pub(super) fn confirm(&self, name: &str, path: &Path) -> Result<(), Refusal> {
        let lines = match self {
            Self::Loaded { lines, .. } => lines,
            Self::Unavailable(reason) => return Err(Refusal::NoLedger(reason.clone())),
        };
        let Some(recorded) = lines.get(name) else {
            return Err(Refusal::NoLine);
        };
        let actual = sha256_file(path).map_err(|e| Refusal::Unhashable(e.to_string()))?;
        if recorded.contains(&actual) {
            Ok(())
        } else {
            Err(Refusal::ShaMismatch)
        }
    }
}

/// Which rule the retention prune follows (#12739, owner ruling (c)).
///
/// Why: a machine that has never configured the archive must keep today's
/// age-based prune, or its prompt log grows forever. A machine that has
/// configured it must delete only what the archive confirmed uploaded.
/// What: `AgeOnly` deletes every file past retention; `ArchiveConfirmed`
/// deletes a file past retention only when [`Ledger::confirm`] accepts it.
/// Test: `age_only_policy_prunes_without_a_ledger`,
/// `prune_policy_follows_the_archive_section`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrunePolicy {
    /// No archive configured: prune by age alone.
    AgeOnly,
    /// Archive configured: prune only ledger-confirmed files.
    ArchiveConfirmed,
}

/// The prune policy the trusty-mpm config at `config_path` implies.
///
/// What: no path, or no file there, is [`PrunePolicy::AgeOnly`]; a file with
/// a non-null top-level `archive` key is [`PrunePolicy::ArchiveConfirmed`];
/// a file without one is `AgeOnly`. A file that exists but cannot be read or
/// parsed is `ArchiveConfirmed`: when the answer is unknown, keep files.
/// Test: `prune_policy_follows_the_archive_section`.
pub fn prune_policy_from(config_path: Option<&Path>) -> PrunePolicy {
    let Some(path) = config_path else {
        return PrunePolicy::AgeOnly;
    };
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PrunePolicy::AgeOnly,
        Err(_) => return PrunePolicy::ArchiveConfirmed,
    };
    match serde_yaml::from_str::<serde_yaml::Value>(&raw) {
        Ok(doc) if doc.get("archive").is_some_and(|v| !v.is_null()) => {
            PrunePolicy::ArchiveConfirmed
        }
        Ok(_) => PrunePolicy::AgeOnly,
        Err(_) => PrunePolicy::ArchiveConfirmed,
    }
}

/// Lowercase hex sha256 of a file, read in chunks.
pub(super) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
#[path = "archive_ledger_tests.rs"]
mod tests;
