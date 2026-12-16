//! The `page_capture_network` output file (#13580).
//!
//! Why: a capture holds a signed-in page's traffic, so its file must be
//! owner-only from the first byte, must never replace a file that already
//! exists, and must not survive a failed capture half-written.
//! What: [`resolve`] picks the path, `out_path` or
//! `~/.trusty-tools/trusty-browser/captures/<trace_id>.jsonl`, creating the
//! default directory 0700 and refusing a directory open to others or a path
//! through a symlink a non-root user owns. [`Sink::create`] opens the file
//! `O_CREAT | O_EXCL | O_NOFOLLOW` with mode 0600; [`Sink::push`] appends one
//! JSON line inside [`MAX_FILE_BYTES`] and [`MAX_ENTRIES`]; a [`Sink`] dropped
//! before [`Sink::finish`] removes its file.
//! Test: `the_capture_file_is_private_and_never_overwrites`,
//! `the_default_path_is_under_a_private_captures_directory`,
//! `a_write_error_removes_the_partial_file` in `src/pages_netcap_tests.rs`.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use crate::pyjson::Json;
use crate::refusal::Refusal;

/// Largest capture file, in bytes.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Most entries one file holds.
pub const MAX_ENTRIES: usize = 2000;
/// The refusal of a capture whose file could not be written; no file is left.
pub const CAPTURE_WRITE_FAILED: &str = "CaptureWriteFailed";
/// The default directory under the home directory.
const CAPTURES: &str = ".trusty-tools/trusty-browser/captures";

fn bad_path() -> Refusal {
    Refusal::new("InvalidRequest").with("field", "out_path")
}

fn write_failed() -> Refusal {
    Refusal::new(CAPTURE_WRITE_FAILED)
}

/// Refuse a directory others can open, or one another user owns.
fn private_dir(dir: &Path) -> Result<(), Refusal> {
    let meta = fs::symlink_metadata(dir).map_err(|_| bad_path())?;
    // SAFETY: getuid takes no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != uid {
        return Err(bad_path());
    }
    Ok(())
}

/// Refuse a path any of whose existing ancestors is a symlink a non-root user owns.
///
/// Why: a symlink the user (or an attacker writing as the user) placed can
/// redirect the capture; the system's own root-owned links (`/var`, `/tmp` on
/// macOS) cannot. What: walks the components with `symlink_metadata`.
fn no_user_symlink(path: &Path) -> Result<(), Refusal> {
    let mut at = PathBuf::new();
    for part in path.components() {
        if matches!(part, Component::ParentDir | Component::CurDir) {
            return Err(bad_path());
        }
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() && meta.uid() != 0 => {
                return Err(bad_path());
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

/// The capture file's path for `out_path`, else the default under `home`.
///
/// Why: the default lives in one private directory; an explicit path must be
/// as private (#13580). What: `out_path` must be absolute and end `.jsonl`
/// (checked again here; `validate` checked it first), pass
/// [`no_user_symlink`], and sit in a [`private_dir`]. Without it the path is
/// `<home>/.trusty-tools/trusty-browser/captures/<trace>.jsonl`, `home` being
/// `$HOME` when `None`; missing directories are created 0700. The file itself
/// is not created here.
/// Test: `the_capture_file_is_private_and_never_overwrites`,
/// `the_default_path_is_under_a_private_captures_directory`.
pub fn resolve(
    out_path: Option<&str>,
    trace: &str,
    home: Option<&Path>,
) -> Result<PathBuf, Refusal> {
    let path = match out_path {
        Some(p) => {
            let path = PathBuf::from(p);
            if !path.is_absolute() || path.extension().is_none_or(|e| e != "jsonl") {
                return Err(bad_path());
            }
            path
        }
        None => {
            let home = match home {
                Some(h) => h.to_path_buf(),
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .ok_or_else(write_failed)?,
            };
            let dir = home.join(CAPTURES);
            no_user_symlink(&dir)?;
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .map_err(|_| write_failed())?;
            dir.join(format!("{trace}.jsonl"))
        }
    };
    no_user_symlink(&path)?;
    private_dir(path.parent().ok_or_else(bad_path)?)?;
    Ok(path)
}

/// An open capture file: removed on drop unless [`Sink::finish`] ran.
pub struct Sink {
    path: PathBuf,
    writer: Option<Box<dyn Write + Send>>,
    bytes: u64,
    entries: usize,
    full: bool,
}

impl Sink {
    /// Create `path` owner-only (0600), never over an existing file or a symlink.
    ///
    /// Test: `the_capture_file_is_private_and_never_overwrites`.
    pub fn create(path: &Path) -> Result<Sink, Refusal> {
        // #13580: the mode is set at creation, never by a chmod after the write.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| bad_path())?;
        Ok(Sink {
            path: path.to_path_buf(),
            writer: Some(Box::new(BufWriter::new(file))),
            bytes: 0,
            entries: 0,
            full: false,
        })
    }

    /// Swap the writer, so a test can make the disk fail.
    #[cfg(test)]
    pub(crate) fn replace_writer(&mut self, writer: Box<dyn Write + Send>) {
        self.writer = Some(writer);
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append `line` as one JSON line; `Ok(false)` once a cap stopped the file.
    ///
    /// Why: a cap ends the file cleanly and is reported as truncation, while a
    /// write error ends the capture (#13580). What: refuses with
    /// [`CAPTURE_WRITE_FAILED`] on any serialization or I/O error.
    /// Test: `a_write_error_removes_the_partial_file`.
    pub fn push(&mut self, line: &Json) -> Result<bool, Refusal> {
        if self.full {
            return Ok(false);
        }
        let mut text = line.dumps(false).map_err(|_| write_failed())?;
        text.push('\n');
        let size = text.len() as u64;
        if self.entries >= MAX_ENTRIES || self.bytes + size > MAX_FILE_BYTES {
            self.full = true;
            return Ok(false);
        }
        let writer = self.writer.as_mut().ok_or_else(write_failed)?;
        writer
            .write_all(text.as_bytes())
            .map_err(|_| write_failed())?;
        self.bytes += size;
        self.entries += 1;
        Ok(true)
    }

    /// Flush and keep the file; returns its bytes, its entries and whether a cap cut it.
    pub fn finish(mut self) -> Result<(u64, usize, bool), Refusal> {
        let mut writer = self.writer.take().ok_or_else(write_failed)?;
        if writer.flush().is_err() {
            drop(writer);
            let _ = fs::remove_file(&self.path);
            return Err(write_failed());
        }
        drop(writer);
        let done = (self.bytes, self.entries, self.full);
        // The file is kept: the drop below finds no writer and removes nothing.
        self.path = PathBuf::new();
        Ok(done)
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // #13580: fail closed; a capture that did not finish leaves no file.
        if self.writer.take().is_some() && !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}
