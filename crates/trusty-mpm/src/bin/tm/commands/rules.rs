//! `tm rules check` and `tm rules approval-text`: run the rule gate and map its answer to an exit code.
//!
//! Why: a script that promotes a change needs one exit code per outcome.
//! What: [`run`] calls `rule_gate::check` for the repository in the current
//! directory. Exit 0 prints `PASS ...` on stdout, after a `NOTE: ...` line on
//! stderr when it is a rollback, exit 1 prints one
//! `REFUSE check <n>: ...` line per finding on stderr, exit 2 prints
//! `ERROR: ...` on stderr. A pass that cannot be printed is an error and
//! leaves no record; so is a check that SIGINT, SIGTERM or SIGHUP stops. The
//! same signals stop `approval-text`, which has no record.
//! Test: this file's unit tests; `tests/rule_gate_check.rs` and
//! `tests/rule_gate_exact.rs`.

use std::io::{self, Write as _};
use std::path::PathBuf;

use trusty_mpm::core::rule_gate::{self, Admission, CheckRequest, GateError, TextRequest};

use crate::cli::{RulesAction, RulesCheckArgs, RulesTextArgs};

/// Dispatch `tm rules <action>`; a refusal or error ends the process.
pub(crate) fn run(action: RulesAction) -> anyhow::Result<()> {
    let printed = match action {
        RulesAction::Check(args) => run_check(args),
        RulesAction::ApprovalText(args) => {
            run_text(args, dirs::home_dir(), std::env::current_dir())
        }
    };
    match printed {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            std::process::exit(e.exit_code());
        }
    }
}

fn cannot_print(error: io::Error) -> GateError {
    GateError::Tool(format!("cannot print the result: {error}"))
}

fn run_check(args: RulesCheckArgs) -> Result<(), GateError> {
    let policy = args.policy.clone();
    rule_gate::remove_record(&policy)
        .and_then(|()| rule_gate::stop_on_signals(Some(policy.as_path())))
        .and_then(|()| answer(args, dirs::home_dir(), std::env::current_dir()))
        .and_then(|record| {
            // `println!` panics on a closed stdout.
            let noted = record
                .notice()
                .map_or(Ok(()), |note| writeln!(io::stderr(), "{note}"));
            let printed = noted.and_then(|()| writeln!(io::stdout(), "{}", record.pass_line()));
            printed.map_err(|e| {
                let removed = rule_gate::remove_record(&policy);
                removed.err().unwrap_or(cannot_print(e))
            })
        })
        .and_then(|()| rule_gate::finish(Some(policy.as_path())))
}

/// Print each change on stderr, then the text to sign on stdout.
///
/// Test: `the_printed_text_is_what_the_check_accepts`,
/// `a_stop_during_the_approval_text_is_an_error`.
fn run_text(
    args: RulesTextArgs,
    home: Option<PathBuf>,
    repo: io::Result<PathBuf>,
) -> Result<(), GateError> {
    rule_gate::stop_on_signals(None)?;
    let (home, repo) = places(home, repo)?;
    let approval = rule_gate::approval_text(&TextRequest {
        repo,
        signers_root: rule_gate::signers_root(&home),
        project: args.project,
        candidate: args.candidate,
    })?;
    let text = approval.text();
    // The person must see the changes before the text counts as printed.
    for change in &approval.changes {
        writeln!(io::stderr(), "CHANGE {change}").map_err(cannot_print)?;
    }
    write!(io::stdout(), "{text}").map_err(cannot_print)?;
    rule_gate::finish(None)
}

fn places(
    home: Option<PathBuf>,
    repo: io::Result<PathBuf>,
) -> Result<(PathBuf, PathBuf), GateError> {
    let home = home.ok_or_else(|| GateError::Tool("cannot resolve the home directory".into()))?;
    let repo =
        repo.map_err(|e| GateError::Tool(format!("cannot read the current directory: {e}")))?;
    Ok((home, repo))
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
    let (home, repo) = places(home, repo)?;
    rule_gate::check(&CheckRequest {
        repo,
        signers_root: rule_gate::signers_root(&home),
        project: args.project,
        policy: args.policy,
        candidate: args.candidate,
        artifact: args.artifact,
        results_only: args.results_only,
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
                results_only: false,
            };
            let error = answer(args, home, repo).expect_err("an error");
            assert_eq!(error.exit_code(), 2, "{error}");
            assert!(error.to_string().contains("cannot re"), "{error}");
            assert!(!record.exists(), "a record survived");
        }
    }
}
