//! `pm_intake.py`'s read-back append and `receipt <id>` verb (#12320, bundled #10723).
//!
//! Why: the old `notify` printed `queued` from the write call alone, so a PM
//! could not tell a queued message from a lost one; the bundled copy reads the
//! line back and offers `receipt` to check for the Architect's ack.
//! What: [`append_read_back`] is `append_read_back(path, line)`: the inbox is
//! created the way `os.makedirs(exist_ok=True)` does it, one `O_APPEND` write,
//! then the written bytes are read back; any failure is the Python
//! `"<Class>: <str(e)>"` text. [`receipt`] answers 0 `acked <id>: <outcome>`
//! once `pm-acks.jsonl` holds the id (the last row wins), 3 while it does not,
//! 2 for an id not in the queue.
//! Test: `inbox_cursor_matches_python_goldens` (the `receipt` and blocked
//! `pm-notify` ops in tests/fixtures/inbox/golden.json).

use std::fs::{self, File};
use std::io::{self, ErrorKind, Seek, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::cursor::{Inbox, text_lines};
use crate::profiles::odict::{as_str, get};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{py_str, truthy};

/// The Python exception class `OSError(errno)` maps to.
fn class(e: &io::Error) -> &'static str {
    match e.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::AlreadyExists => "FileExistsError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::Interrupted => "InterruptedError",
        ErrorKind::WouldBlock => "BlockingIOError",
        ErrorKind::BrokenPipe => "BrokenPipeError",
        ErrorKind::TimedOut => "TimeoutError",
        _ => "OSError",
    }
}

/// Python's `f"{type(e).__name__}: {e}"` for an OS error, with the file name the call carried.
// #12300: shared with the MCP bridge's `_append`.
pub(crate) fn py_os_error(e: &io::Error, filename: Option<&Path>) -> String {
    let Some(errno) = e.raw_os_error() else {
        return format!("OSError: {e}");
    };
    let full = e.to_string();
    let suffix = format!(" (os error {errno})");
    let strerror = full.strip_suffix(&suffix).unwrap_or(&full);
    let base = format!("{}: [Errno {errno}] {strerror}", class(e));
    match filename {
        Some(p) => format!("{base}: {}", py_repr(&p.to_string_lossy())),
        None => base,
    }
}

/// `os.makedirs(name, exist_ok=True)`: the error and the path whose `mkdir` failed.
pub(crate) fn makedirs(name: &Path) -> Result<(), (io::Error, PathBuf)> {
    if let Some(head) = name.parent().filter(|h| !h.as_os_str().is_empty())
        && name.file_name().is_some()
        && !head.exists()
    {
        match makedirs(head) {
            Err((e, _)) if e.kind() == ErrorKind::AlreadyExists => {}
            other => other?,
        }
    }
    match fs::create_dir(name) {
        Err(e) if !name.is_dir() => Err((e, name.to_path_buf())),
        _ => Ok(()),
    }
}

/// Why: `append_read_back(path, line)`; a pass proves the local record, nothing more.
/// What: as the module doc says; `Err` holds the text after `append failed `.
/// Test: the blocked `pm-notify` op of `inbox_cursor_matches_python_goldens`.
///
/// # Errors
/// The Python-style error text of the step that failed, or a read-back mismatch.
pub fn append_read_back(path: &Path, line: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        makedirs(dir).map_err(|(e, at)| py_os_error(&e, Some(&at)))?;
    }
    let mut f = File::options()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o644)
        .open(path)
        .map_err(|e| py_os_error(&e, Some(path)))?;
    // One O_APPEND write: concurrent PMs do not interleave.
    let n = f.write(line).map_err(|e| py_os_error(&e, None))?;
    let mismatch = || {
        format!(
            "OSError: read-back mismatch after {n} of {} bytes",
            line.len()
        )
    };
    if n != line.len() {
        return Err(mismatch());
    }
    let end = f.stream_position().map_err(|e| py_os_error(&e, None))?;
    let mut back = vec![0u8; line.len()];
    match f.read_exact_at(&mut back, end.saturating_sub(line.len() as u64)) {
        Ok(()) if back == line => Ok(()),
        Ok(()) => Err(mismatch()),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Err(mismatch()),
        Err(e) => Err(py_os_error(&e, None)),
    }
}

/// Why: `receipt(mid)`; a PM checks whether the Architect acked its message.
/// What: `(exit, line)` as the module doc says; exit 2's line goes to stderr.
/// Test: the `receipt` ops of `inbox_cursor_matches_python_goldens`.
pub fn receipt(inbox: &Inbox, mid: &str) -> (i32, String) {
    if !inbox.messages().iter().any(|m| m.id == mid) {
        return (2, format!("pm_intake: unknown message id: {mid}"));
    }
    let mut outcome = None;
    if let Ok(bytes) = fs::read(inbox.path("pm-acks.jsonl")) {
        for raw in text_lines(&bytes) {
            let Ok(row @ PyValue::Dict(_)) = loads(&raw) else {
                continue;
            };
            if as_str(get(&row, "id")) == Some(mid) {
                outcome = Some(
                    get(&row, "outcome")
                        .filter(|v| truthy(v))
                        .map_or_else(String::new, py_str),
                );
            }
        }
    }
    match outcome {
        None => (
            3,
            format!("queued-local {mid}: delivery unconfirmed (not yet acked by the Architect)"),
        ),
        Some(o) => (0, format!("acked {mid}: {o}")),
    }
}
