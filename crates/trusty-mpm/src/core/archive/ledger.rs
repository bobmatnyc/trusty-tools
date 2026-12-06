//! Write side of the archive ledger (#12739).
//!
//! Why: trusty-memory deletes an old prompt-log file only when this ledger
//! holds a line naming it with the sha256 of its bytes. The line is therefore
//! the proof of upload, and it must be written only after the destination
//! confirmed the put.
//! What: [`LedgerLine`] is one record; [`append`] writes it as one JSON line
//! and syncs it to disk. The reader is
//! `trusty_memory::prompt_log::archive_ledger`, which reads `file` and
//! `sha256`.
//! Test: `ledger_line_is_written_only_after_a_confirmed_put`,
//! `failed_put_writes_no_ledger_line` (`run_tests.rs`).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// One confirmed upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerLine {
    /// The source file name, no directory.
    pub file: String,
    /// Lowercase hex sha256 of the source file's bytes as read for upload.
    pub sha256: String,
    /// Full object key in the bucket, URI prefix included.
    pub key: String,
    /// When the put was confirmed, RFC 3339.
    pub uploaded_at: String,
    /// The source file's absolute path.
    pub source: String,
}

/// Append `line` to the ledger at `path`, creating it and its directory.
///
/// # Errors
/// Any IO error from creating, opening, writing or syncing the file.
pub fn append(path: &Path, line: &LedgerLine) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
    text.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_data()
}
