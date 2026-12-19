//! The file a micro agent writes to drop old turns (#13775).
//!
//! Why: the agent's only tool is a shell, so a file is the one way it can ask
//! the harness for something.
//! What: the first line of `$TMPDIR/drop` holds turn numbers and ranges, such
//! as `3 5-7`; the rest is an optional note. [`DropFile::take`] reads the file
//! once and removes it. Whatever the shell left there is hostile input: only a
//! plain file of at most [`MAX_BYTES`] bytes of UTF-8 is read, and no text of it
//! reaches a refusal.
//! Test: `task::micro_tests::context::a_bad_drop_request_changes_nothing`,
//! `tests::a_replaced_temp_directory_is_not_followed`.

use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

const FILE_NAME: &CStr = c"drop";
const MAX_BYTES: u64 = 4096;

/// What the agent asked for: inclusive ranges of turn numbers, and its note.
pub(super) struct DropRequest {
    pub(super) turns: Vec<(usize, usize)>,
    pub(super) note: Option<String>,
}

/// The drop file of one run, named by its open directory.
///
/// Why: a command may replace the temp directory with a link. The harness is
/// not sandboxed, so following that link would let a command read and remove a
/// file outside the sandbox.
pub(crate) struct DropFile {
    dir: File,
}

impl DropFile {
    /// Opens the run's temp directory, which must happen before any command.
    pub(crate) fn open(temp_dir: &Path) -> io::Result<Self> {
        let dir = File::open(temp_dir)?;
        Ok(Self { dir })
    }

    /// The request the agent left, if any, or why it cannot be read.
    ///
    /// What: the file is removed before its request counts, so one request never
    /// applies twice; a file that cannot be removed is refused.
    pub(super) fn take(&self) -> Option<Result<DropRequest, String>> {
        let text = match self.open_request() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => Err("it must be a plain file".to_string()),
            Ok(file) => read(file),
        };
        // SAFETY: the name is a NUL-terminated constant and `dir` stays open.
        // `unlinkat` removes a link itself, never its target.
        let removed = unsafe { libc::unlinkat(self.dir.as_raw_fd(), FILE_NAME.as_ptr(), 0) };
        if removed != 0 {
            return Some(Err("the file cannot be removed".to_string()));
        }
        Some(text.and_then(|text| parse(&text)))
    }

    /// Opens the file without following a link or waiting for a pipe's writer.
    fn open_request(&self) -> io::Result<File> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: the name is a NUL-terminated constant and `dir` stays open.
        let fd = unsafe { libc::openat(self.dir.as_raw_fd(), FILE_NAME.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and nothing else owns it.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn read(file: File) -> Result<String, String> {
    let plain = file.metadata().is_ok_and(|meta| meta.is_file());
    let mut bytes = Vec::new();
    // One byte over the limit, so a file that grows while it is read is seen.
    if !plain || file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() {
        return Err("it must be a plain file".to_string());
    }
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("the file is larger than {MAX_BYTES} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "the file is not UTF-8 text".to_string())
}

fn parse(text: &str) -> Result<DropRequest, String> {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let turns: Option<Vec<_>> = first.split_whitespace().map(range).collect();
    let turns = turns
        .filter(|turns| !turns.is_empty())
        .ok_or("the first line must hold turn numbers, such as 3 5-7")?;
    let note = Some(rest.trim())
        .filter(|note| !note.is_empty())
        .map(str::to_string);
    Ok(DropRequest { turns, note })
}

/// `7` or `5-7`, counted from 1.
fn range(token: &str) -> Option<(usize, usize)> {
    let (first, last) = token.split_once('-').unwrap_or((token, token));
    let (first, last): (usize, usize) = (first.parse().ok()?, last.parse().ok()?);
    (1..=last).contains(&first).then_some((first, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link put in place of the temp directory does not lead the harness to a
    /// file elsewhere, neither to read it nor to remove it. The sandbox already
    /// stops a command from doing this, so the test does it from outside.
    #[test]
    fn a_replaced_temp_directory_is_not_followed() {
        let base = tempfile::tempdir().expect("temp dir");
        let at = |name: &str| base.path().join(name);
        for name in ["temp", "outside"] {
            std::fs::create_dir(at(name)).expect("create a directory");
        }
        std::fs::write(at("outside/drop"), "1\n").expect("write a file outside");
        let file = DropFile::open(&at("temp")).expect("open the temp directory");

        std::fs::rename(at("temp"), at("moved")).expect("move the temp directory");
        std::os::unix::fs::symlink(at("outside"), at("temp")).expect("link in its place");
        let through_path = std::fs::read_to_string(at("temp/drop"));
        let through_path = through_path.expect("the path leads outside");
        assert_eq!(through_path, "1\n", "the swap did not happen");

        assert!(file.take().is_none(), "the file outside was read");
        assert!(at("outside/drop").exists(), "the file outside was removed");

        // Control: the directory that was opened is still the one that is read.
        std::fs::write(at("moved/drop"), "3 5-7\n").expect("write a request");
        let request = file.take().expect("a request").expect("a valid request");
        assert_eq!(request.turns, [(3, 3), (5, 7)]);
        assert!(!at("moved/drop").exists(), "the request was not removed");
    }
}
