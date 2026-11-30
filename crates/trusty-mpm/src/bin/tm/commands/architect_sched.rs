//! `tm architect sched [args...]`: run the installed scheduler (#9171).
//!
//! Why: the start and cutover path must run the `trusty-architect-sched`
//! binary resolved through `require()`, never a bare name from `PATH`, and a
//! missing binary must fail with the named message rather than a raw spawn
//! error.
//! What: `main` calls [`exit_if_sched`] on the raw argv before clap parses,
//! so every token after `tm architect sched` reaches the scheduler verbatim,
//! a leading `--help`, `--version` or tm global flag (`--url`) included.
//! [`run`] resolves the binary with
//! [`architect_bin::require`](trusty_mpm::core::architect_bin::require),
//! builds the command with
//! [`architect_bin::sched_command`](trusty_mpm::core::architect_bin::sched_command)
//! (`plist` gains `--exe <resolved path>`), runs it with inherited stdio and
//! returns its exit code (128 + the signal when a signal ended it). A missing
//! binary or a failed spawn prints `tm architect sched: <reason>` and exits
//! with code 1. No install step. A form clap still parses (`tm --url u
//! architect sched ...`) reaches [`run`] through `ArchitectAction::Sched`.
//! Test: `sched_args_take_every_token_after_sched_verbatim`,
//! `sched_missing_binary_reports_the_require_error`,
//! `sched_spawn_failure_exits_non_zero`,
//! `sched_passes_args_and_propagates_the_exit_code`, and the binary in
//! `sched_binary_passes_leading_flags_through`.

use std::path::PathBuf;

use trusty_mpm::core::architect_bin::{self, SCHED_BIN};

/// Exits the process with [`run`]'s code when `argv` is `tm architect sched ...`.
///
/// Why: clap matches a leading `--help`, `-h`, `--version` or global flag
/// against tm's own arguments even under `allow_hyphen_values`, so the
/// scheduler would never see it.
/// Test: `sched_args_take_every_token_after_sched_verbatim`,
/// `sched_binary_passes_leading_flags_through`.
pub(crate) fn exit_if_sched(argv: &[String]) {
    // #9171: raw argv, before clap can consume a token meant for the scheduler.
    if let Some(args) = sched_args(argv) {
        std::process::exit(run(args));
    }
}

/// The tokens after `<tm> architect sched`, verbatim; `None` for any other argv.
fn sched_args(argv: &[String]) -> Option<&[String]> {
    match argv {
        [_, verb, sub, rest @ ..] if verb == "architect" && sub == "sched" => Some(rest),
        _ => None,
    }
}

/// Runs the resolved scheduler with `args`; returns the exit code for `tm`.
pub(crate) fn run(args: &[String]) -> i32 {
    run_with(args, &architect_bin::resolve)
}

/// [`run`] with the resolver supplied: the scheduler's code, or 1 after
/// printing why it could not run.
///
/// Test: `sched_missing_binary_reports_the_require_error`,
/// `sched_spawn_failure_exits_non_zero`.
fn run_with(args: &[String], resolve: &dyn Fn(&str) -> Option<PathBuf>) -> i32 {
    status_with(args, resolve).unwrap_or_else(|reason| {
        eprintln!("tm architect sched: {reason}");
        1
    })
}

/// The scheduler's exit code, or the reason it could not run (the
/// [`architect_bin::require_with`] error when it is not installed).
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
