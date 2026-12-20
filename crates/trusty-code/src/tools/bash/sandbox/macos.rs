//! macOS backend: runs the shell under `sandbox-exec` (#13775).

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

use super::{Sandbox, SandboxError};

/// An absolute path, so `PATH` cannot substitute another program.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The profile is constant text. The two paths arrive as parameters, which are
/// never parsed as profile syntax. The kernel matches them against the resolved
/// path of each write, so links and `..` do not help.
///
/// The last matching rule decides. In the order of the `deny` rules after
/// `file-write*`:
/// - Apple events, launchd jobs, `open` and the preferences daemon would have
///   an unconfined system process do the write.
/// - `subpath` covers the two directories themselves. A command that could
///   remove or rename one, or a directory above it, could leave a link in its
///   place for a later command or run to follow. What they contain, and their
///   own permissions, stay writable.
/// - A mounted file system would hide the directory below it. The system call
///   is denied, and so are the services that mount, unmount or attach a disk
///   for a client: the system mounts an attached disk image by itself.
///
/// Test: `neither_directory_can_be_removed_or_replaced`,
/// `a_directory_around_the_temp_dir_cannot_be_moved`, `nothing_can_be_mounted`,
/// `nothing_can_be_unmounted`,
/// `no_system_service_mounts_or_unmounts_for_a_command`.
const PROFILE: &str = r#"(version 1)
(allow default)
(deny file-write*)
(deny appleevent-send job-creation lsopen user-preference-write)
(allow file-write*
    (subpath (param "WORK_ROOT"))
    (subpath (param "TEMP_DIR"))
    (literal "/dev/null")
    (subpath "/dev/fd"))
(deny file-write-create file-write-unlink
    (literal (param "WORK_ROOT"))
    (literal (param "TEMP_DIR"))
    (path-ancestors (param "WORK_ROOT"))
    (path-ancestors (param "TEMP_DIR")))
(deny file-mount file-mount-update file-unmount)
(deny mach-lookup
    (global-name-prefix "com.apple.DiskArbitration.")
    (global-name-prefix "com.apple.filesystems.")
    (global-name-prefix "com.apple.fskit.")
    (global-name-prefix "com.apple.netauth.")
    (global-name-prefix "com.apple.storagekitd")
    (xpc-service-name "com.apple.diskimagescontroller"))
"#;

/// `sh -c <script>` under `sandbox-exec`; see `sandbox` for the contract.
///
/// Why: when `sandbox-exec` cannot apply the profile it exits without running
/// the shell, which would read as the script's own exit code.
/// What: first runs `/usr/bin/true` under the same profile (about 10 ms) and
/// reports a failure as an error. `sandbox-exec` then replaces itself with the
/// shell, so the pid stays the same.
/// Test: `setup_failure_refuses_the_command`,
/// `timeout_kills_the_confined_process_group`.
pub(super) async fn shell_command(
    sandbox: &Sandbox,
    script: &str,
) -> Result<Command, SandboxError> {
    let probe = confined(sandbox, "/usr/bin/true")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| SandboxError::Unavailable(format!("cannot run {SANDBOX_EXEC}: {e}")))?;
    if !probe.status.success() {
        return Err(SandboxError::Unavailable(format!(
            "{SANDBOX_EXEC} failed ({}): {}",
            probe.status,
            String::from_utf8_lossy(&probe.stderr).trim()
        )));
    }
    let mut cmd = confined(sandbox, "sh");
    cmd.arg("-c").arg(script);
    Ok(cmd)
}

/// `program` under the profile, with no arguments yet and only the standard
/// streams open.
fn confined(sandbox: &Sandbox, program: &str) -> Command {
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-D")
        .arg(parameter("WORK_ROOT", &sandbox.work_root))
        .arg("-D")
        .arg(parameter("TEMP_DIR", sandbox.temp.path()))
        .arg("-p")
        .arg(PROFILE)
        .arg(program);
    // SAFETY: `close_descriptors_on_exec` is async-signal-safe; see its doc
    // comment.
    unsafe {
        cmd.pre_exec(close_descriptors_on_exec);
    }
    cmd
}

/// Marks every open descriptor above standard error close-on-exec.
///
/// Why: the sandbox does not restrict writes to a file that is already open,
/// and the process that started this one may have left some open.
/// What: marks, not closes: one of them reports a failing `exec` to the parent.
/// Asked for the descriptors without a buffer, the kernel returns the size of
/// this process's whole table. That bounds the loop by what is open, not by
/// the descriptor limit, which may be huge, or lower than an open descriptor.
/// Any failure makes the spawn fail.
///
/// This runs between `fork` and `exec`, so it must not allocate or lock. It
/// makes system calls only (`proc_pidinfo` wraps one), and its errors hold a
/// plain `errno`.
/// Test: `the_shell_receives_only_the_standard_streams`,
/// `a_failure_to_limit_descriptors_refuses_the_command`.
fn close_descriptors_on_exec() -> io::Result<()> {
    // SAFETY: without a buffer the call writes nothing.
    let table = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDLISTFDS,
            0,
            std::ptr::null_mut(),
            0,
        )
    };
    if table <= 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in 3..table / libc::PROC_PIDLISTFD_SIZE {
        // SAFETY: `F_SETFD` touches no memory; a closed `fd` gives `EBADF`.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// `name=path`, as `sandbox-exec -D` takes it.
fn parameter(name: &str, path: &Path) -> OsString {
    let mut value = OsString::from(name);
    value.push("=");
    value.push(path);
    value
}
