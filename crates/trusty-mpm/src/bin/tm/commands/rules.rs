//! `tm rules check`: run the rule gate and map its answer to an exit code.
//!
//! Why: a script that promotes a change needs one exit code per outcome.
//! What: [`run`] calls `rule_gate::check` for the repository in the current
//! directory. Exit 0 prints `PASS ...` on stdout, exit 1 prints one
//! `REFUSE check <n>: ...` line per finding on stderr, exit 2 prints
//! `ERROR: ...` on stderr.
//! Test: `tests/rule_gate_check.rs`.

use anyhow::Context as _;
use trusty_mpm::core::rule_gate::{self, CheckRequest};

use crate::cli::{RulesAction, RulesCheckArgs};

/// Dispatch `tm rules <action>`; a refusal or error ends the process.
pub(crate) fn run(action: RulesAction) -> anyhow::Result<()> {
    let RulesAction::Check(args) = action;
    let request = match request(args) {
        Ok(request) => request,
        Err(e) => {
            eprintln!("ERROR: {e:#}");
            std::process::exit(rule_gate::EXIT_TOOL_ERROR);
        }
    };
    match rule_gate::check(&request) {
        Ok(record) => {
            println!("{}", record.pass_line());
            Ok(())
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(e.exit_code());
        }
    }
}

/// The library request for `args`, over this process's home and directory.
fn request(args: RulesCheckArgs) -> anyhow::Result<CheckRequest> {
    let home = dirs::home_dir().context("cannot resolve the home directory")?;
    let repo = std::env::current_dir().context("cannot read the current directory")?;
    Ok(CheckRequest {
        repo,
        signers_root: rule_gate::signers_root(&home),
        project: args.project,
        policy: args.policy,
        candidate: args.candidate,
        artifact: args.artifact,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    })
}
