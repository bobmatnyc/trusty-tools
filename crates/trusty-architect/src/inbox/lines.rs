//! The lines of an inbox record, one at a time (#14795, pooling design step 1).
//!
//! Why: the MCP server lives as long as its session and reads JSONL records
//! that only grow (`mcp-replies.jsonl`, `codex-threads.jsonl`) on every poll
//! of `architect_get_reply`. Reading a whole record, decoding it and splitting
//! it into owned lines held about four copies of it at once, and the
//! allocator kept that peak as the process's footprint.
//! What: [`scan_text_lines`] hands each line of a file to a callback, split as
//! [`super::cursor::text_lines`] splits the whole text (`\r\n`, `\r` and `\n`
//! end a line; the text after the last end is a line too, empty or not;
//! invalid UTF-8 reads as U+FFFD). It holds one line and one read buffer.
//! Test: `streamed_lines_split_as_text_lines_does`,
//! `a_break_stops_the_scan_with_its_value`, and the heap bound in
//! `get_reply_holds_no_copy_of_its_records`.

use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::ops::ControlFlow;
use std::path::Path;

/// Bytes read from the file at a time.
const CHUNK: usize = 64 * 1024;
/// The most line capacity kept between lines; a longer line's buffer is freed.
pub(crate) const KEEP: usize = 64 * 1024;

/// Why: see the module doc.
/// What: opens `path` and streams its lines to `f` until `f` breaks or the
/// file ends. `Ok(Some(b))` is the break value, `Ok(None)` a file read to the end.
/// Test: `streamed_lines_split_as_text_lines_does`, `a_break_stops_the_scan_with_its_value`.
///
/// # Errors
/// The open or read error, as `std::fs::read` would have returned it; lines
/// before a read error have already been handed to `f`.
pub(crate) fn scan_text_lines<B>(
    path: &Path,
    f: impl FnMut(&str) -> ControlFlow<B>,
) -> std::io::Result<Option<B>> {
    scan_reader(&mut BufReader::with_capacity(CHUNK, File::open(path)?), f)
}

/// [`scan_text_lines`] over any reader; the tests drive it with tiny buffers.
pub(crate) fn scan_reader<B>(
    r: &mut impl BufRead,
    mut f: impl FnMut(&str) -> ControlFlow<B>,
) -> std::io::Result<Option<B>> {
    let mut line: Vec<u8> = Vec::new();
    // A `\r` ended the last line, so a `\n` right after it ends nothing.
    let mut skip_lf = false;
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(match f(&String::from_utf8_lossy(&line)) {
                ControlFlow::Break(b) => Some(b),
                ControlFlow::Continue(()) => None,
            });
        }
        let start = usize::from(std::mem::take(&mut skip_lf) && chunk[0] == b'\n');
        let Some(at) = chunk[start..]
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
        else {
            line.extend_from_slice(&chunk[start..]);
            let used = chunk.len();
            r.consume(used);
            continue;
        };
        let end = start + at;
        line.extend_from_slice(&chunk[start..end]);
        skip_lf = chunk[end] == b'\r';
        r.consume(end + 1);
        // ASCII line ends never sit inside a UTF-8 sequence, so decoding one
        // line at a time gives what decoding the whole text gives.
        if let ControlFlow::Break(b) = f(&String::from_utf8_lossy(&line)) {
            return Ok(Some(b));
        }
        line.clear();
        if line.capacity() > KEEP {
            line = Vec::new();
        }
    }
}
