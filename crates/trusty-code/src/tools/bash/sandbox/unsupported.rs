//! Backend for platforms without a sandbox: refuses every command (#13775).

use tokio::process::Command;

use super::{Sandbox, SandboxError};

/// Always an error; see the module doc of `sandbox` for the contract.
///
/// Test: `platform_without_a_backend_refuses_every_command`.
pub(super) async fn shell_command(
    sandbox: &Sandbox,
    _script: &str,
) -> Result<Command, SandboxError> {
    Err(SandboxError::Unavailable(format!(
        "this platform has no sandbox to confine writes to {}",
        sandbox.work_root.display()
    )))
}
