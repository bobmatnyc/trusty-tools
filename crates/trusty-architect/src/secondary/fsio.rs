//! The guard's file reads and writes, with Python's error text (#12286).
//!
//! Why: every write the guard makes is its audit trail or its live state; a
//! failed write must surface as the exception the script raises, never pass
//! as success.
//! What: [`read_text`] (`Path.read_text()`), [`write_text`], [`replace_text`], [`unlink`],
//! [`append_existing_within`], [`append_row`] (`_append`: `flock`, one `json.dumps(row, sort_keys=True)`
//! line, `fsync`), [`with_dir_lock`], [`with_dir_lock_within`] and [`rewrite`] (`_prune`'s locked read,
//! truncate and write). Errors are [`PyErr`]s naming the path.
//! Departure (#12286, rule 2): [`append_row`] ends a torn last line with a
//! newline before it appends, so the new row stays parseable; the script
//! glued the row onto the torn line and `_read_rows` then skipped both.
//! Test: `append_terminates_a_torn_last_line`, `append_reports_an_unwritable_log`.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::pyerr::PyErr;
use crate::pyjson_load::PyValue;

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `PyErr::os` for `e` on `path`.
pub(crate) fn os(path: &Path) -> impl Fn(std::io::Error) -> PyErr + '_ {
    move |e| PyErr::os(&e, &shown(path))
}

/// Decodes `bytes` as a text-mode read does (UTF-8, universal newlines).
pub(crate) fn decode(bytes: &[u8]) -> Result<String, PyErr> {
    let text = std::str::from_utf8(bytes).map_err(|e| PyErr::unicode(bytes, &e))?;
    Ok(crate::writers::universal_newlines(text.to_owned()))
}

/// `path.read_text()`.
pub(crate) fn read_text(path: &Path) -> Result<String, PyErr> {
    decode(&std::fs::read(path).map_err(os(path))?)
}

/// `path.write_text(text)` (no fsync, as the script).
pub(crate) fn write_text(path: &Path, text: &str) -> Result<(), PyErr> {
    std::fs::write(path, text).map_err(os(path))
}

/// Why: a reader, or a crash, must never meet half a file, and a failed write
/// must leave what was there.
/// What: writes `<path>.tmp`, then renames it over `path`; a failure removes
/// the temp file.
/// Test: `begin_leaves_no_pending_when_unwritable`,
/// `a_marked_prompt_whose_limits_cannot_be_written_is_blocked`.
///
/// # Errors
/// The `OSError` of the write or the rename.
pub(crate) fn replace_text(path: &Path, text: &str) -> Result<(), PyErr> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let put = write_text(&tmp, text).and_then(|()| std::fs::rename(&tmp, path).map_err(os(&tmp)));
    if put.is_err() {
        // The write's error is the one to report.
        let _ = std::fs::remove_file(&tmp);
    }
    put
}

/// `path.unlink(missing_ok=missing_ok)`.
pub(crate) fn unlink(path: &Path, missing_ok: bool) -> Result<(), PyErr> {
    match std::fs::remove_file(path) {
        Err(e) if missing_ok && e.kind() == ErrorKind::NotFound => Ok(()),
        other => other.map_err(os(path)),
    }
}

/// `path.exists()` (any error reads as absent).
pub(crate) fn exists(path: &Path) -> bool {
    path.exists()
}

/// `f()` while this call holds the exclusive `flock` of the directory `dir`,
/// which needs no lock file and ends with the process.
///
/// # Errors
/// The `OSError` of the open or the lock; else whatever `f` returns.
pub(crate) fn with_dir_lock<T>(
    dir: &Path,
    f: impl FnOnce() -> Result<T, PyErr>,
) -> Result<T, PyErr> {
    let file = File::open(dir).map_err(os(dir))?;
    let _lock = Locked::new(&file, dir)?;
    f()
}

/// Why: #13886: Claude Code stops a hook that waits too long, and the prompt
/// then runs, so the prompt hook must not wait without an end.
/// What: [`with_dir_lock`] that gives up after `wait`.
/// Test: `a_held_lock_never_gives_a_prompt_more_tools`.
///
/// # Errors
/// As [`with_dir_lock`]; also a `TimeoutError` when the lock is still held.
pub(crate) fn with_dir_lock_within<T>(
    dir: &Path,
    wait: Duration,
    f: impl FnOnce() -> Result<T, PyErr>,
) -> Result<T, PyErr> {
    let file = File::open(dir).map_err(os(dir))?;
    let _lock = Locked::within(&file, dir, wait)?;
    f()
}

/// An exclusive `flock` on an open file's fd, held until the guard drops.
struct Locked(std::os::fd::RawFd);

impl Locked {
    fn new(file: &File, path: &Path) -> Result<Self, PyErr> {
        let fd = file.as_raw_fd();
        // SAFETY: `fd` belongs to `file`, which outlives this guard in every caller.
        if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
            return Err(os(path)(std::io::Error::last_os_error()));
        }
        Ok(Self(fd))
    }

    /// [`Locked::new`], tried every 20 ms for at most `wait`.
    fn within(file: &File, path: &Path, wait: Duration) -> Result<Self, PyErr> {
        let (fd, from) = (file.as_raw_fd(), Instant::now());
        loop {
            // SAFETY: as in `new`.
            if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self(fd));
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != ErrorKind::WouldBlock {
                return Err(os(path)(e));
            }
            if from.elapsed() >= wait {
                let why = format!("another process holds the lock of {}", shown(path));
                return Err(PyErr::msg("TimeoutError", &why));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as in `new`; the guard is dropped before its file closes.
        unsafe { libc::flock(self.0, libc::LOCK_UN) };
    }
}

/// How a row reaches the disk: [`fsync`], or a test's fault.
pub(crate) type SyncFn = fn(&File, &Path) -> Result<(), PyErr>;

/// `os.fsync(file)`.
pub(crate) fn fsync(file: &File, path: &Path) -> Result<(), PyErr> {
    // `os.fsync` is fsync(2); Rust's `sync_all` is F_FULLFSYNC on macOS.
    // SAFETY: the fd belongs to `file`, open for this call.
    if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
        return Err(os(path)(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// `_append(path, row)`: one sorted-key JSON line under an exclusive lock.
///
/// # Errors
/// The `OSError` of the open, lock, write or fsync.
pub(crate) fn append_row(path: &Path, row: &PyValue) -> Result<(), PyErr> {
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .map_err(os(path))?;
    let lock = Locked::new(&file, path)?;
    put_line(&mut file, path, row, fsync)?;
    drop(lock);
    Ok(())
}

/// Why: #13886: the per-run row is the last step of a call, and a call that is
/// already denied must not get one.
/// What: [`append_row`] on a file that exists and is no symlink, waiting at
/// most `wait` for its lock. `go` is asked under the lock, just before the
/// write; `false` writes nothing.
/// Test: `a_missing_or_linked_run_log_denies`, `a_time_out_denies_and_leaves_no_allow_row`.
///
/// # Errors
/// As [`append_row`]; also a `TimeoutError` when the lock is still held or
/// `go` answers `false`.
pub(crate) fn append_existing_within(
    path: &Path,
    row: &PyValue,
    wait: Duration,
    sync: SyncFn,
    go: impl FnOnce() -> bool,
) -> Result<(), PyErr> {
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(os(path))?;
    let lock = Locked::within(&file, path, wait)?;
    if !go() {
        return Err(PyErr::msg("TimeoutError", "the time limit has passed"));
    }
    put_line(&mut file, path, row, sync)?;
    drop(lock);
    Ok(())
}

/// Writes `row` as one line at the end of the locked `file`, and syncs it.
fn put_line(file: &mut File, path: &Path, row: &PyValue, sync: SyncFn) -> Result<(), PyErr> {
    let mut line = crate::pyval::dumps(row, None, true);
    line.push('\n');
    // #12286: a torn last line gets its newline first (module doc).
    let len = file.seek(SeekFrom::End(0)).map_err(os(path))?;
    if len > 0 {
        file.seek(SeekFrom::End(-1)).map_err(os(path))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last).map_err(os(path))?;
        if last[0] != b'\n' {
            line.insert(0, '\n');
        }
    }
    file.write_all(line.as_bytes()).map_err(os(path))?;
    sync(file, path)
}

/// `_prune`'s body: under an exclusive lock, read the text, let `keep`
/// choose the lines, write them back (each with `\n`) and fsync.
///
/// # Errors
/// The `OSError` of any step, or a `UnicodeDecodeError` before any write.
pub(crate) fn rewrite(path: &Path, keep: impl FnOnce(&str) -> Vec<String>) -> Result<(), PyErr> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(os(path))?;
    let lock = Locked::new(&file, path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(os(path))?;
    let kept = keep(&decode(&bytes)?);
    let body: String = kept.iter().map(|k| format!("{k}\n")).collect();
    file.seek(SeekFrom::Start(0)).map_err(os(path))?;
    file.set_len(0).map_err(os(path))?;
    file.write_all(body.as_bytes()).map_err(os(path))?;
    fsync(&file, path)?;
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> PyValue {
        PyValue::Dict(vec![("a".into(), PyValue::Str("é".into()))])
    }

    #[test]
    fn append_terminates_a_torn_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("audit.jsonl");
        std::fs::write(&p, "{\"torn\": ").unwrap();
        append_row(&p, &row()).unwrap();
        append_row(&p, &row()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "{\"torn\": \n{\"a\": \"\\u00e9\"}\n{\"a\": \"\\u00e9\"}\n"
        );
    }

    #[test]
    fn append_reports_an_unwritable_log() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("missing").join("audit.jsonl");
        let e = append_row(&p, &row()).unwrap_err();
        assert_eq!(e.class, "FileNotFoundError");
        assert!(e.text.starts_with("[Errno 2] No such file or directory: '"));
    }
}
