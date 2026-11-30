//! `tm architect sched [args...]`: run the installed scheduler (#9171).
//!
//! Why: the start and cutover path must run the `trusty-architect-sched`
//! binary resolved through `require()`, never a bare name from `PATH`, and a
//! missing binary must fail with the named message rather than a raw spawn
//! error.
//! What: [`run`] resolves the binary with
//! [`architect_bin::require`](trusty_mpm::core::architect_bin::require),
//! builds the command with
//! [`architect_bin::sched_command`](trusty_mpm::core::architect_bin::sched_command)
//! (every argument passed through; `plist` gains `--exe <resolved path>`),
//! runs it with inherited stdio and returns its exit code (128 + the signal
//! when a signal ended it). A missing binary or a failed spawn prints
//! `tm architect sched: <reason>` and returns 1. No install step.
//! Test: `cli_parses_architect_sched_passthrough`,
//! `architect_help_lists_sched`,
//! `sched_missing_binary_reports_the_require_error`,
//! `sched_passes_args_and_propagates_the_exit_code`.

use std::path::PathBuf;

use trusty_mpm::core::architect_bin::{self, SCHED_BIN};

/// Runs the resolved scheduler with `args`; returns the exit code for `tm`.
pub(crate) fn run(args: &[String]) -> i32 {
    status_with(args, &architect_bin::resolve).unwrap_or_else(|reason| {
        eprintln!("tm architect sched: {reason}");
        1
    })
}

/// [`run`] with the resolver supplied: the scheduler's exit code, or the
/// reason it could not run (the [`architect_bin::require_with`] error when
/// it is not installed).
fn status_with(args: &[String], resolve: &dyn Fn(&str) -> Option<PathBuf>) -> Result<i32, String> {
    // #9171: the one resolution path; a miss names the binary and the install command.
    let sched = architect_bin::require_with(SCHED_BIN, resolve).map_err(|e| e.to_string())?;
    let status = architect_bin::sched_command(&sched, args)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", sched.display()))?;
    Ok(super::compress_run::exit_code(status))
}

#[cfg(test)]
#[path = "architect_sched_tests.rs"]
mod tests;
