//! Transcript line framing, whole-file and incremental (#12277).
//!
//! Why: a transcript is appended to while it is read, so a reader must never
//! parse a line still being written, must survive a replaced or truncated
//! file, and may start inside a large file. chat_activity.py's `Tail` does
//! all three; task_tokens.py and token_watch.py do the same with other caps.
//! What: [`parse_chunk`] takes bytes up to the last `\n`, optionally drops a
//! cut first line, and parses each line; [`Tail::refresh`] keeps the read
//! offset, rereads nothing when inode, size and mtime are unchanged, and on a
//! first read, a new inode or a shrunk file restarts at `size - max_initial`
//! with the cut first line dropped. [`read_file`] reads a whole file once.
//! Test: `transcript_tail_matches_python_goldens`,
//! `transcript_records_match_python_goldens`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::Record;

/// A transcript that cannot be read.
#[derive(Debug, thiserror::Error)]
#[error("{path}: cannot read the transcript: {source}")]
pub struct TranscriptError {
    /// The file.
    pub path: PathBuf,
    /// The cause.
    #[source]
    pub source: std::io::Error,
}

/// The records of one read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chunk {
    /// Lines that parsed as JSON objects, in file order.
    pub records: Vec<Record>,
    /// Bytes through the last `\n`; the rest is a line still being written.
    pub consumed: u64,
    /// Non-blank complete lines looked at (token_watch.py `lines`).
    pub lines: usize,
    /// Lines that were not JSON (token_watch.py `errors`).
    pub bad: usize,
}

/// Frames `data`, which starts at file offset `base`.
///
/// `drop_first`: the read began inside a line, so the first complete line is
/// a fragment and is skipped (chat_activity.py, token_watch.py).
pub fn parse_chunk(data: &[u8], base: u64, drop_first: bool) -> Chunk {
    let end = data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let mut pos = 0;
    if drop_first && end > 0 {
        pos = data.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
    }
    let mut chunk = Chunk {
        consumed: end as u64,
        ..Chunk::default()
    };
    for line in data[pos..end].split(|&b| b == b'\n') {
        let offset = base + pos as u64;
        pos += line.len() + 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        chunk.lines += 1;
        match serde_json::from_slice::<Value>(line) {
            Ok(Value::Object(value)) => chunk.records.push(Record { offset, value }),
            Ok(_) => {}
            Err(_) => chunk.bad += 1,
        }
    }
    chunk
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> TranscriptError + '_ {
    move |source| TranscriptError {
        path: path.to_path_buf(),
        source,
    }
}

/// Reads the whole file at `path` once.
///
/// # Errors
/// [`TranscriptError`] when the file cannot be read.
pub fn read_file(path: &Path) -> Result<Chunk, TranscriptError> {
    let data = std::fs::read(path).map_err(io_err(path))?;
    Ok(parse_chunk(&data, 0, false))
}

/// One transcript read incrementally (chat_activity.py `Tail.refresh`).
#[derive(Debug, Clone)]
pub struct Tail {
    path: PathBuf,
    max_initial: u64,
    offset: u64,
    key: Option<(u64, u64, i64, i64)>,
    cut: bool,
}

impl Tail {
    /// A tail that, on first sight, reads at most the last `max_initial`
    /// bytes (`u64::MAX`: the whole file).
    pub fn new(path: impl Into<PathBuf>, max_initial: u64) -> Self {
        Self {
            path: path.into(),
            max_initial,
            offset: 0,
            key: None,
            cut: false,
        }
    }

    /// The next byte to read.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Starts again at `size - max_initial`, the first line cut when inside.
    fn restart(&mut self, size: u64) {
        self.offset = size.saturating_sub(self.max_initial);
        self.cut = self.offset > 0;
    }

    /// Reads what was appended since the last call.
    ///
    /// Returns `Ok(None)` when inode, size and mtime are unchanged, and
    /// `Ok(Some((restarted, chunk)))` otherwise; `restarted` is true when the
    /// read began afresh (first read, new inode, shrunk file).
    ///
    /// # Errors
    /// [`TranscriptError`] when the file cannot be stat'ed or read; the
    /// offset is left as it was.
    pub fn refresh(&mut self) -> Result<Option<(bool, Chunk)>, TranscriptError> {
        let meta = std::fs::metadata(&self.path).map_err(io_err(&self.path))?;
        let key = (meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec());
        if Some(key) == self.key {
            return Ok(None);
        }
        let restarted = match self.key {
            None => true,
            Some((ino, ..)) => ino != key.0 || key.1 < self.offset,
        };
        let (offset, cut) = (self.offset, self.cut);
        if restarted {
            self.restart(key.1);
        }
        let mut data = Vec::new();
        let read = File::open(&self.path).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.offset))?;
            f.take(key.1 - self.offset).read_to_end(&mut data)
        });
        if let Err(e) = read {
            (self.offset, self.cut) = (offset, cut);
            return Err(io_err(&self.path)(e));
        }
        let chunk = parse_chunk(&data, self.offset, self.cut);
        if self.cut && chunk.consumed > 0 {
            self.cut = false;
        }
        self.offset += chunk.consumed;
        self.key = Some(key);
        Ok(Some((restarted, chunk)))
    }
}
