//! `tm rules check`: run the rule gate and map its answer to an exit code.
//!
//! Why: a script that promotes a change needs one exit code per outcome.
//! What: [`run`] calls `rule_gate::check` for the repository in the current
//! directory. Exit 0 prints `PASS ...` on stdout, exit 1 prints one
//! `REFUSE check <n>: ...` line per finding on stderr, exit 2 prints
//! `ERROR: ...` on stderr. A pass that cannot be printed is an error and
//! leaves no record; so is a check that SIGINT, SIGTERM or SIGHUP stops.
//! Test: this file's unit tests; `tests/rule_gate_check.rs`.

use std::io::{self, Write as _};
use std::path::PathBuf;

use trusty_mpm::core::rule_gate::{self, Admission, CheckRequest, GateError};

use crate::cli::{RulesAction, RulesCheckArgs};

/// Dispatch `tm rules <action>`; a refusal or error ends the process.
pub(crate) fn run(action: RulesAction) -> anyhow::Result<()> {
    let RulesAction::Check(args) = action;
    let policy = args.policy.clone();
    let printed = rule_gate::remove_record(&policy)
        .and_then(|()| rule_gate::stop_on_signals(&policy))
        .and_then(|()| answer(args, dirs::home_dir(), std::env::current_dir()))
        .and_then(|record| {
            // `println!` panics on a closed stdout.
            writeln!(io::stdout(), "{}", record.pass_line()).map_err(|e| {
                let removed = rule_gate::remove_record(&policy);
                let error = GateError::Tool(format!("cannot print the result: {e}"));
                removed.err().unwrap_or(error)
            })
        })
        .and_then(|()| rule_gate::finish(&policy));
    match printed {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            std::process::exit(e.exit_code());
        }
    }
}

/// Check `args` for the repository at `repo`, with the signers under `home`.
///
/// What: removes the old record first, so that a missing home or directory
/// leaves none either.
/// Test: `an_early_error_leaves_no_old_record`.
fn answer(
    args: RulesCheckArgs,
    home: Option<PathBuf>,
    repo: io::Result<PathBuf>,
) -> Result<Admission, GateError> {
    rule_gate::remove_record(&args.policy)?;
    let home = home.ok_or_else(|| GateError::Tool("cannot resolve the home directory".into()))?;
    let repo =
        repo.map_err(|e| GateError::Tool(format!("cannot read the current directory: {e}")))?;
    rule_gate::check(&CheckRequest {
        repo,
        signers_root: rule_gate::signers_root(&home),
        project: args.project,
        policy: args.policy,
        candidate: args.candidate,
        artifact: args.artifact,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_early_error_leaves_no_old_record() {
        let gone = || io::Error::from(io::ErrorKind::NotFound);
        for (home, repo) in [
            (None, Ok(PathBuf::from("/"))),
            (Some(PathBuf::from("/nonexistent")), Err(gone())),
        ] {
            let policy = tempfile::tempdir().expect("tempdir");
            let record = policy.path().join(rule_gate::RECORD_FILE);
            std::fs::write(&record, "{}").expect("plant an old record");
            let args = RulesCheckArgs {
                project: "parcels".into(),
                policy: policy.path().to_owned(),
                candidate: "HEAD".into(),
                artifact: None,
            };
            let error = answer(args, home, repo).expect_err("an error");
            assert_eq!(error.exit_code(), 2, "{error}");
            assert!(error.to_string().contains("cannot re"), "{error}");
            assert!(!record.exists(), "a record survived");
        }
    }
}
