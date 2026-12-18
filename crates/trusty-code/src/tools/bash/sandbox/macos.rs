//! macOS backend: runs the shell under `sandbox-exec` (#13775).

use std::ffi::OsString;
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
/// The second `deny` closes ways to have an unconfined system process do the
/// write: Apple events, launchd jobs, `open`, and the preferences daemon.
const PROFILE: &str = r#"(version 1)
(allow default)
(deny file-write*)
(deny appleevent-send job-creation lsopen user-preference-write)
(allow file-write*
    (subpath (param "WORK_ROOT"))
    (subpath (param "TEMP_DIR"))
    (literal "/dev/null")
    (subpath "/dev/fd"))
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

/// `program` under the profile, with no arguments yet.
fn confined(sandbox: &Sandbox, program: &str) -> Command {
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-D")
        .arg(parameter("WORK_ROOT", &sandbox.work_root))
        .arg("-D")
        .arg(parameter("TEMP_DIR", sandbox.temp.path()))
        .arg("-p")
        .arg(PROFILE)
        .arg(program);
    cmd
}

/// `name=path`, as `sandbox-exec -D` takes it.
fn parameter(name: &str, path: &Path) -> OsString {
    let mut value = OsString::from(name);
    value.push("=");
    value.push(path);
    value
}
