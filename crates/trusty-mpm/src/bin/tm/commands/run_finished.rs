//! `tm __run-finished <status>` — the end of every `tcode` launch line (#13833).
//!
//! Why: only the pane shell sees how `tcode` exited, and a clean finish must
//! keep the auto-resume sweep from running the task again.
//! What: [`exit`] reads `TM_MANAGED_SESSION_ID`, resolves the session store
//! under the framework root, and calls
//! [`trusty_mpm::session_manager::run_finished::record_run_finished`]. It never
//! talks to the daemon. Internal: hidden from help, not for operators.
//! Test: `cli_parses_the_hidden_run_finished_verb` below; the write by
//! `run_finished_tests.rs` in the library.

use anyhow::{Context, Result};
use trusty_mpm::core::harness_root::MANAGED_SESSION_ID_ENV;
use trusty_mpm::core::paths::FrameworkPaths;
use trusty_mpm::session_manager::run_finished::{RunFinished, record_run_finished};

/// Record the run's finish and exit: 0 on success or a non-zero `status`
/// (nothing to record), 1 when the record could not be written.
///
/// Why: the pane shell ignores this exit code; a failure prints one line so the
/// pane shows why the next sweep may run the task again.
pub(crate) async fn exit(status: i32) -> ! {
    match run(status).await {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            eprintln!("tm: could not record the finished run (#13833): {e:#}");
            std::process::exit(1)
        }
    }
}

/// The fallible body of [`exit`].
async fn run(status: i32) -> Result<RunFinished> {
    if status != 0 {
        return Ok(RunFinished::Failed(status));
    }
    let id = std::env::var(MANAGED_SESSION_ID_ENV)
        .with_context(|| format!("{MANAGED_SESSION_ID_ENV} is not set in this pane"))?;
    let data_dir = FrameworkPaths::try_default()
        .context("the tm config dir is unresolved")?
        .root
        .join("session-manager");
    Ok(record_run_finished(&data_dir, &id, status).await?)
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use crate::cli::{Cli, Command};

    /// The `tcode` launch line's `tm __run-finished $?` parses, with the status
    /// as typed, and the verb stays out of `tm --help`.
    #[test]
    fn cli_parses_the_hidden_run_finished_verb() {
        for (typed, status) in [("0", 0), ("1", 1), ("130", 130)] {
            let cli = Cli::try_parse_from(["trusty-mpm", "__run-finished", typed]).unwrap();
            assert!(
                matches!(cli.command, Some(Command::RunFinished { status: s }) if s == status),
                "{typed}"
            );
        }
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("__run-finished"), "{help}");
    }
}
