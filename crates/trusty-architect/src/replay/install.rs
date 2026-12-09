//! Installs a fake stub with no write fd to it ever open in this process (#12153).
//!
//! Why: `execve` fails with ETXTBSY while any process holds a write fd to the
//! file. A file this process writes has such an fd open, and a thread that
//! forks in that window hands its child a copy that lives until the child
//! execs. `O_CLOEXEC`, fsync, close and rename(2) do not help: the child's
//! copy outlives this process's close, and rename keeps the same inode.
//! What: [`install_executable`] stages the bytes in a sibling dot-file, has a
//! `/bin/cp` child copy them onto the final path, then sets mode 0755. The
//! only write fd to the final file lives in the `cp` child, which has exited
//! before this returns. Any failure removes the staged and the final file and
//! returns [`ReplayError::Io`] with `what` = [`INSTALL_STEP`].
//! Test: `fake_dir_stubs_exec_while_a_sibling_thread_forks`,
//! `fake_dir_stubs_keep_their_bytes_and_mode_0755`,
//! `a_missing_or_failing_cp_is_an_install_error_with_no_stub_left`.

use std::path::Path;
use std::process::Command;

use super::ReplayError;

/// The copier that installs each stub; `trusty-architect-replay` needs it.
const CP: &str = "/bin/cp";

/// The `what` of the [`ReplayError::Io`] an install failure returns.
pub(super) const INSTALL_STEP: &str = "install fake stub";

/// Writes `contents` to `path` as a mode-0755 executable via [`CP`].
pub(super) fn install_executable(path: &Path, contents: &[u8]) -> Result<(), ReplayError> {
    install_with(Path::new(CP), path, contents)
}

/// [`install_executable`] with the copier named; the seam the error-arm test
/// uses. On error neither the staged file nor `path` is left behind.
pub(super) fn install_with(cp: &Path, path: &Path, contents: &[u8]) -> Result<(), ReplayError> {
    let fail = |source: std::io::Error| ReplayError::Io {
        what: INSTALL_STEP.into(),
        source,
    };
    let name = path.file_name().ok_or_else(|| {
        fail(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "stub path has no file name",
        ))
    })?;
    let mut staged_name = std::ffi::OsString::from(".");
    staged_name.push(name);
    staged_name.push(".stage");
    let staged = path.with_file_name(staged_name);
    let result = copy_in(cp, &staged, path, contents).map_err(fail);
    let _ = std::fs::remove_file(&staged);
    if result.is_err() {
        // No partial or non-executable stub may stay at the final path.
        let _ = std::fs::remove_file(path);
    }
    result
}

fn copy_in(cp: &Path, staged: &Path, path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // The staged file is never exec'd, so a forked copy of its fd is harmless.
    std::fs::write(staged, contents)?;
    let status = Command::new(cp).arg(staged).arg(path).status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "{} exited with {status}",
            cp.display()
        )));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}
