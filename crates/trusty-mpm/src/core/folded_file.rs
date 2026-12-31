//! Fold an append-only file once and read only what was added since (#11038).
//!
//! Why: the savings trend is refreshed often and the ledger behind it is
//! megabytes long and still growing, so a refresh must not read it whole.
//! What: [`FoldedFile`] keeps the state its lines fold to, the position after
//! the last complete line, and a copy of the bytes before that position. A
//! file that only grew, with those bytes unchanged, is read from the position
//! on; any other change folds the file again from its first byte. Everything
//! is in memory, so nothing is written and two processes share nothing.
//! Limit: a writer that edits old bytes in place and also appends, and leaves
//! the compared bytes alone, is not noticed. No writer of these ledgers does:
//! they append, and the repair writes a new file.
//! Test: `folded_file_tests.rs`.

use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

/// How many bytes before the read position a refresh compares, at least when
/// the file is that long; never more than twice as many.
pub const CHECK_BYTES: usize = 4096;

/// A state built line by line.
pub trait LineFold: Default + Clone {
    /// Add one line, with or without its line end.
    fn line(&mut self, line: &str);
}

/// What one [`FoldedFile::refresh`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Refresh {
    /// Bytes read from the file, the comparison included.
    pub bytes_read: u64,
    /// The old state was dropped: the file shrank, was replaced or rewritten.
    pub rebuilt: bool,
}

/// Which file was read, and how it stood then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// Device and inode; both 0 where the platform has none.
    file: (u64, u64),
    len: u64,
    /// Last change, seconds and nanoseconds.
    changed: (i64, i64),
}

impl Seen {
    #[cfg(unix)]
    fn of(meta: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            file: (meta.dev(), meta.ino()),
            len: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    #[cfg(not(unix))]
    fn of(meta: &Metadata) -> Self {
        let changed = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or((0, 0), |d| {
                (
                    i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                    i64::from(d.subsec_nanos()),
                )
            });
        Self {
            file: (0, 0),
            len: meta.len(),
            changed,
        }
    }
}

/// One file and the state its lines fold to.
#[derive(Debug, Default)]
pub struct FoldedFile<F> {
    seen: Option<Seen>,
    /// Position after the last complete line.
    offset: u64,
    /// The bytes just before `offset`.
    before: Vec<u8>,
    /// The complete lines.
    complete: F,
    /// `complete` plus a last line whose newline is not written yet. It is
    /// read again next time, so it never counts twice.
    with_tail: Option<F>,
}

impl<F: LineFold> FoldedFile<F> {
    /// The folded state as of the last refresh.
    pub fn view(&self) -> &F {
        self.with_tail.as_ref().unwrap_or(&self.complete)
    }

    /// Bring the state up to date with `path`.
    ///
    /// What: a missing file is an empty one. An error drops the state, so old
    /// figures are never shown for a file that cannot be read.
    /// Test: `a_refresh_reads_only_what_was_appended`,
    /// `a_line_without_its_newline_counts_once`,
    /// `a_file_that_is_not_the_same_prefix_is_rebuilt`,
    /// `an_unreadable_file_is_an_error_and_forgets_the_old_lines`.
    pub fn refresh(&mut self, path: &Path) -> std::io::Result<Refresh> {
        let result = self.read_changes(path);
        if result.is_err() {
            *self = Self::default();
        }
        result
    }

    fn read_changes(&mut self, path: &Path) -> std::io::Result<Refresh> {
        let mut refresh = Refresh::default();
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                refresh.rebuilt = self.seen.is_some();
                *self = Self::default();
                return Ok(refresh);
            }
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let now = Seen::of(&meta);
        if self.seen == Some(now) {
            return Ok(refresh);
        }
        let grew = self
            .seen
            .is_some_and(|old| old.file == now.file && old.len < now.len);
        if !(grew && self.same_bytes_before(&mut file, &mut refresh)?) {
            refresh.rebuilt = self.seen.is_some();
            *self = Self::default();
        }
        self.with_tail = None;

        file.seek(SeekFrom::Start(self.offset))?;
        // Stop at the length seen above: later bytes belong to the next refresh.
        let mut reader = BufReader::new(file.take(now.len.saturating_sub(self.offset)));
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)? as u64;
            if read == 0 {
                break;
            }
            refresh.bytes_read += read;
            let text = String::from_utf8_lossy(&line);
            if line.ends_with(b"\n") {
                self.complete.line(&text);
                self.offset += read;
                self.remember(&line);
            } else {
                let mut view = self.complete.clone();
                view.line(&text);
                self.with_tail = Some(view);
            }
        }
        self.seen = Some(now);
        Ok(refresh)
    }

    /// Whether the bytes before the position are the ones read last time.
    fn same_bytes_before(&self, file: &mut File, refresh: &mut Refresh) -> std::io::Result<bool> {
        let length = self.before.len() as u64;
        file.seek(SeekFrom::Start(self.offset.saturating_sub(length)))?;
        let mut bytes = Vec::with_capacity(self.before.len());
        file.take(length).read_to_end(&mut bytes)?;
        refresh.bytes_read += bytes.len() as u64;
        Ok(bytes == self.before)
    }

    /// Keep the last [`CHECK_BYTES`] to twice that many bytes.
    fn remember(&mut self, line: &[u8]) {
        self.before.extend_from_slice(line);
        if self.before.len() > 2 * CHECK_BYTES {
            self.before.drain(..self.before.len() - CHECK_BYTES);
        }
    }
}

#[cfg(test)]
#[path = "folded_file_tests.rs"]
mod tests;
