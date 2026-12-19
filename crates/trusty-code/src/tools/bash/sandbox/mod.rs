//! Write-confined variant of the `bash` tool (#13775).
//!
//! Why: an agent whose only tool is a shell has no path checks of its own, so
//! the operating system has to enforce them.
//! What: [`SandboxedBashTool`] is `BashTool` with one fixed policy, held in
//! [`Sandbox`]. Each platform supplies one `backend` module with a single
//! function:
//!
//! ```text
//! async fn shell_command(sandbox: &Sandbox, script: &str) -> Result<Command, SandboxError>
//! ```
//!
//! It returns an unspawned command that runs `sh -c <script>` confined, or an
//! error, which refuses the script. The backend builds the whole command, so it
//! may wrap the shell in another program or register a `pre_exec` hook that
//! confines the child before `exec`. It must:
//! - allow writes only below `work_root` and `temp`, and to `/dev/null` and
//!   `/dev/fd`;
//! - not let the command remove, rename or replace `work_root` or `temp`
//!   itself, since a later run on the same path would follow a link left there;
//! - not let the command mount or unmount a file system;
//! - pass no descriptor but the three standard streams to the command, because
//!   a file that is already open can be written without permission;
//! - confine every descendant;
//! - keep the spawned pid as the shell's own, since the timeout kills that
//!   pid's process group;
//! - return an error rather than a weaker confinement. A failing `pre_exec`
//!   hook also refuses: the spawn then fails, and `BashTool` reports it as a
//!   refusal;
//! - not trust that `work_root` and `temp` still name the same directories: an
//!   process outside the sandbox may have replaced either one with a link.
//!
//! Test: `bash::sandbox::tests`.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod unsupported;

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tempfile::TempDir;
use tokio::process::Command;

use super::BashTool;
use crate::tools::traits::{ServiceTier, ToolExecutor, ToolResult};

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
use unsupported as backend;

/// Why a command could not be confined.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// The work root does not resolve to an existing path.
    #[error("cannot resolve the work root {}: {source}", .path.display())]
    WorkRoot {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The run's temp directory could not be created.
    #[error("cannot create the run's temp directory: {0}")]
    TempDir(#[source] std::io::Error),
    /// The platform has no sandbox, or it refused this policy.
    #[error("{0}")]
    Unavailable(String),
}

/// The fixed policy: the two directories a confined shell may write below.
///
/// Both paths are resolved once, before any command runs, so a link made later
/// cannot change what they mean.
pub(super) struct Sandbox {
    work_root: PathBuf,
    /// Removed on drop.
    temp: TempDir,
    /// The same directories, held open.
    #[cfg(target_os = "linux")]
    writable: linux::Writable,
}

impl Sandbox {
    fn new(work_root: &Path) -> Result<Self, SandboxError> {
        let work_root = work_root
            .canonicalize()
            .map_err(|source| SandboxError::WorkRoot {
                path: work_root.to_path_buf(),
                source,
            })?;
        let temp = std::env::temp_dir()
            .canonicalize()
            .and_then(|base| {
                tempfile::Builder::new()
                    .prefix("tcode-run-")
                    .tempdir_in(base)
            })
            .map_err(SandboxError::TempDir)?;
        Ok(Self {
            #[cfg(target_os = "linux")]
            writable: linux::Writable::open(&work_root, temp.path())?,
            work_root,
            temp,
        })
    }

    /// A confined `sh -c <script>` with `TMPDIR` set, ready to spawn.
    pub(super) async fn shell_command(&self, script: &str) -> Result<Command, SandboxError> {
        let mut cmd = backend::shell_command(self, script).await?;
        cmd.env("TMPDIR", self.temp.path());
        Ok(cmd)
    }
}

/// The `bash` tool, able to write only to a work root and a temp directory.
///
/// **This limits file writes and nothing else:**
/// - The shell can read anything the user can read, credentials included, and
///   it can use the network.
/// - A command can ask a service outside the sandbox to write for it.
/// - On Linux, changing the permissions, ownership, attributes or timestamps of
///   files outside is not blocked.
/// - A hard link to an outside file that is already in the work root still
///   writes to that file.
/// - A work root of `/` or the home directory makes everything below it
///   writable.
/// - A background job, or a command that moves to its own session, can survive
///   a timeout. It stays confined.
///
/// Why: gives an agent a shell that cannot damage files outside its project.
/// What: one value serves one run. `new` creates the run's temp directory,
/// every command gets it as `TMPDIR`, and dropping the value removes it. A
/// command that cannot be confined is refused and never starts; there is no
/// unconfined fallback and no setting that changes the policy. Otherwise it
/// behaves as [`BashTool`]. macOS uses `sandbox-exec`; tools that work with disk
/// images or volumes, such as `hdiutil`, fail there. Linux uses Landlock and
/// needs kernel 6.2 or newer with Landlock enabled. Other platforms refuse every
/// command.
/// Test: `bash::sandbox::tests`, such as
/// `writes_land_only_in_the_work_root_and_tmpdir`,
/// `a_kernel_without_landlock_refuses_the_command` and
/// `platform_without_a_backend_refuses_every_command`.
pub struct SandboxedBashTool {
    tool: BashTool,
    sandbox: Sandbox,
}

impl SandboxedBashTool {
    /// Prepares one run whose commands start in, and may write to, `work_root`.
    ///
    /// Fails when `work_root` does not exist or the temp directory cannot be
    /// created.
    ///
    /// Test: `missing_work_root_is_refused`, `temp_dir_exists_for_one_run_only`.
    pub fn new(work_root: &Path, default_timeout: Duration) -> Result<Self, SandboxError> {
        let sandbox = Sandbox::new(work_root)?;
        Ok(Self {
            tool: BashTool::new(Some(sandbox.work_root.clone()), default_timeout),
            sandbox,
        })
    }

    /// The run's temp directory, which commands see as `TMPDIR`.
    pub fn temp_dir(&self) -> &Path {
        self.sandbox.temp.path()
    }
}

#[async_trait]
impl ToolExecutor for SandboxedBashTool {
    fn name(&self) -> &str {
        self.tool.name()
    }

    fn schema(&self) -> Value {
        self.tool.schema()
    }

    fn restricted_tiers(&self) -> &[ServiceTier] {
        self.tool.restricted_tiers()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.tool.run(args, Some(&self.sandbox)).await
    }
}
