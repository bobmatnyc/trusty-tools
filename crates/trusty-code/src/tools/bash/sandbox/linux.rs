//! Linux backend: restricts the shell with Landlock (#13775).
//!
//! Why: Landlock needs no privileges and no helper program, and it also works
//! inside an outer container.
//! What: the ruleset handles every write right of Landlock ABI 3 (Linux 6.2)
//! and grants them on the two directories. Reads, `exec` and the network are
//! not handled, so they stay open. All requirements are hard: an older kernel
//! gets an error, never a weaker ruleset. Rights added after ABI 3 are not
//! requested on any kernel, so the policy is the same everywhere and does not
//! change with the `landlock` crate. Those are device `ioctl` (ABI 5) and
//! connecting to a Unix socket by path (ABI 9); neither opens a file for writing.
//!
//! Removing or renaming a directory needs a right on its parent. So a command
//! can replace neither the work root nor the temp directory, unless the system
//! temp directory is inside the work root. Landlock itself denies mounting.
//!
//! Landlock also sets `no_new_privs`, so `sudo` and other setuid programs gain
//! nothing.
//! Test: `bash::sandbox::tests::confined`.

use std::io;
use std::path::Path;

use landlock::{
    ABI, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, PathFdError, RestrictSelfError,
    Ruleset, RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetError, RulesetStatus,
};
use tokio::process::Command;

use super::{Sandbox, SandboxError};

/// What the shell may write to, opened before the first command runs.
///
/// Landlock rules name open files, not paths, so replacing a path later does
/// not change the policy. `PathFd` opens with `O_PATH | O_CLOEXEC`, so the
/// shell never sees these descriptors.
pub(super) struct Writable {
    work_root: PathFd,
    temp: PathFd,
    dev_null: PathFd,
}

impl Writable {
    /// Opens both directories, whose paths must already be resolved.
    ///
    /// Test: `a_new_directory_at_the_same_path_is_not_writable`,
    /// `no_sandbox_descriptor_reaches_the_shell`.
    pub(super) fn open(work_root: &Path, temp: &Path) -> Result<Self, SandboxError> {
        let open = || -> Result<Self, PathFdError> {
            Ok(Self {
                work_root: PathFd::new(work_root)?,
                temp: PathFd::new(temp)?,
                dev_null: PathFd::new("/dev/null")?,
            })
        };
        open().map_err(|e| SandboxError::Unavailable(e.to_string()))
    }

    /// The ruleset for one command.
    ///
    /// `/dev/fd` needs no rule: the shell's own streams are pipes, which
    /// Landlock does not restrict.
    fn ruleset(&self) -> Result<RulesetCreated, RulesetError> {
        let write = AccessFs::from_write(ABI::V3);
        let write_file = write & AccessFs::from_file(ABI::V3);
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(write)?
            .create()?
            .add_rule(PathBeneath::new(&self.work_root, write))?
            .add_rule(PathBeneath::new(&self.temp, write))?
            .add_rule(PathBeneath::new(&self.dev_null, write_file))
    }
}

/// `sh -c <script>` that restricts itself before `exec`; see `sandbox` for the
/// contract.
///
/// What: builds the ruleset here, in the parent. The child only limits its
/// descriptors and enforces the ruleset. An error there makes the spawn fail,
/// so the shell never starts.
/// Test: `a_kernel_without_landlock_refuses_the_command`,
/// `a_failure_after_the_fork_refuses_the_command`.
pub(super) async fn shell_command(
    sandbox: &Sandbox,
    script: &str,
) -> Result<Command, SandboxError> {
    let mut ruleset = Some(sandbox.writable.ruleset().map_err(|e| {
        SandboxError::Unavailable(format!(
            "cannot set up Landlock, which must be ABI 3 or newer (Linux 6.2): {e}"
        ))
    })?);
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    // SAFETY: both functions are async-signal-safe; see their doc comments.
    unsafe {
        cmd.pre_exec(move || {
            close_descriptors_on_exec()?;
            enforce(ruleset.take())
        });
    }
    Ok(cmd)
}

/// Marks every descriptor above standard error close-on-exec.
///
/// Why: Landlock does not restrict writes to a file that is already open, and
/// the process that started this one may have left some open.
/// What: marks, not closes: one of them reports a failing `exec` to the parent,
/// and another is the ruleset, which `enforce` still needs. The flag exists
/// since Linux 5.11, older than the Landlock this backend needs. Where the call
/// is missing or blocked, the spawn fails.
///
/// This runs between `fork` and `exec`: it makes one system call, and its error
/// holds a plain `errno`.
/// Test: `the_shell_receives_only_the_standard_streams`,
/// `a_failure_to_limit_descriptors_refuses_the_command`.
fn close_descriptors_on_exec() -> io::Result<()> {
    let (first, last): (libc::c_uint, libc::c_uint) = (3, libc::c_uint::MAX);
    // SAFETY: `close_range` takes three integers and touches no memory.
    let done = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            last,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Restricts the calling thread, which is the forked child's only one.
///
/// This runs between `fork` and `exec`, so it must not allocate or lock. In
/// `landlock` 0.4.8, `RulesetCreated::restrict_self` makes two system calls,
/// `prctl(PR_SET_NO_NEW_PRIVS)` and `landlock_restrict_self`, and closes the
/// ruleset descriptor. The rest is arithmetic on `Copy` fields, and its errors
/// hold a plain `errno`. Check that again before updating the crate. Here,
/// only the `errno` is passed on, because other `io::Error`s allocate.
fn enforce(ruleset: Option<RulesetCreated>) -> io::Result<()> {
    let Some(ruleset) = ruleset else {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    };
    match ruleset.restrict_self() {
        Ok(status) if status.ruleset == RulesetStatus::FullyEnforced => Ok(()),
        Err(RulesetError::RestrictSelf(
            RestrictSelfError::SetNoNewPrivsCall { source, .. }
            | RestrictSelfError::RestrictSelfCall { source, .. },
        )) => Err(source),
        _ => Err(io::Error::from_raw_os_error(libc::EPERM)),
    }
}
