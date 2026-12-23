//! The once-guard key index beside the savings ledger (#13629).
//!
//! Why: [`super::record_once`] runs once per document read, under the ledger
//! lock. The ledger holds every technique and grows without bound, so parsing
//! it there on every write makes each read pay for the whole history.
//! What: one line per recorded summarizer measurement, `read <read_id>` or
//! `build <doc_version>`, in [`INDEX_FILE`] beside the ledger. It is read and
//! appended only under the ledger's lock, so it is the authority for the
//! once-guards: a write reads this file and never the ledger. A missing index
//! is rebuilt from the ledger's summarizer rows once, then kept.
//! Test: `a_write_consults_the_key_index_not_the_ledger`,
//! `a_missing_key_index_is_rebuilt_from_the_ledger_once`,
//! `large_ledger_write_reads_only_the_key_index`.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{SummarizerKind, SummarizerRow, SummarizerRowError, opaque, summarizer_rows};

/// File name of the key index, in the ledger's directory.
pub const INDEX_FILE: &str = "savings.summarizer-keys";

/// The key index beside `ledger`.
pub fn index_path(ledger: &Path) -> PathBuf {
    ledger.with_file_name(INDEX_FILE)
}

/// The once-guard key of `row`: a read by `read_id`, a build by `doc_version`.
///
/// Why: a key with a space or newline would corrupt the line-per-key index.
/// What: refuses an id that is not opaque; ids then hold no whitespace.
/// Test: `record_once_refuses_a_key_it_cannot_index`.
pub(super) fn key_of(row: &SummarizerRow) -> Result<String, SummarizerRowError> {
    match row.kind {
        SummarizerKind::Read => {
            opaque("read_id", &row.read_id)?;
            Ok(format!("read {}", row.read_id))
        }
        SummarizerKind::Build => {
            opaque("doc_version", &row.doc_version)?;
            Ok(format!("build {}", row.doc_version))
        }
    }
}

/// The recorded keys, or `None` when they could not be read.
///
/// Why: an unanswered guard must write nothing (fail closed), the same rule
/// as `append_row_once`.
/// What: reads the index. When it is missing, rebuilds it once from the
/// ledger's summarizer rows (temp file and rename) and returns that. A read
/// error other than `NotFound`, on either file, logs a warning and returns
/// `None`; a failed rebuild write is an `Err`.
/// Test: `record_once_skips_an_unreadable_key_index`,
/// `a_missing_key_index_is_rebuilt_from_the_ledger_once`.
pub(super) fn load(ledger: &Path, index: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(index) {
        Ok(text) => return Ok(Some(text)),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            tracing::warn!(index = %index.display(), %source,
                "could not read the summarizer key index; writing no summarizer row");
            return Ok(None);
        }
    }
    let text = match std::fs::read_to_string(ledger) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            tracing::warn!(ledger = %ledger.display(), %source,
                "could not read the savings ledger to rebuild the summarizer key index; \
                 writing no summarizer row");
            return Ok(None);
        }
    };
    let mut keys = String::new();
    for key in summarizer_rows(&text).filter_map(|row| key_of(&row).ok()) {
        keys.push_str(&key);
        keys.push('\n');
    }
    let tmp = index.with_file_name(format!("{INDEX_FILE}.tmp"));
    std::fs::write(&tmp, &keys)?;
    std::fs::rename(&tmp, index)?;
    Ok(Some(keys))
}

/// Whether `keys` (index text) holds `key`.
pub(super) fn contains(keys: &str, key: &str) -> bool {
    keys.lines().any(|line| line == key)
}

/// Append `key` to the index in one write.
pub(super) fn append(index: &Path, key: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(index)?;
    file.write_all(format!("{key}\n").as_bytes())
}
