//! `tm rules check`: refuse a rule change that has no signed approval.
//!
//! What: [`RulesAction`] and [`RulesCheckArgs`]; the check itself is
//! `trusty_mpm::core::rule_gate`.
//! Test: `cli_parses_rules_check`.

use std::path::PathBuf;

use clap::Subcommand;

/// One `tm rules` verb.
#[derive(Debug, Subcommand)]
pub(crate) enum RulesAction {
    /// Compare a candidate commit with the signed baseline and rules.
    ///
    /// Run it inside the candidate's repository. Exit 0: pass, and
    /// `<policy>/admission.json` is written. Exit 1: refused. Exit 2: the
    /// check could not run. It runs the adapter against candidate code with
    /// your user rights; it is not a sandbox.
    Check(RulesCheckArgs),
}

/// Flags of `tm rules check`.
#[derive(Debug, clap::Args)]
pub(crate) struct RulesCheckArgs {
    /// Project slug; picks the pinned signer list and must equal the signed one.
    #[arg(long)]
    pub(crate) project: String,
    /// Folder holding rules.toml, rules.toml.sig, adapter/ and scenarios/.
    #[arg(long)]
    pub(crate) policy: PathBuf,
    /// The commit to judge.
    #[arg(long)]
    pub(crate) candidate: String,
    /// A build output to name in the record by its SHA-256.
    #[arg(long)]
    pub(crate) artifact: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::RulesAction;
    use crate::cli::{Cli, Command};

    #[test]
    fn cli_parses_rules_check() {
        let line = [
            "tm",
            "rules",
            "check",
            "--project",
            "parcels",
            "--policy",
            "/p",
            "--candidate",
            "abc",
        ];
        let cli = Cli::try_parse_from(line).expect("parses");
        let Some(Command::Rules {
            action: RulesAction::Check(args),
        }) = cli.command
        else {
            panic!("expected Command::Rules");
        };
        assert_eq!(args.project, "parcels");
        assert_eq!(args.policy, std::path::Path::new("/p"));
        assert_eq!(args.candidate, "abc");
        assert_eq!(args.artifact, None);
        assert!(
            Cli::try_parse_from(&line[..7]).is_err(),
            "--candidate is required"
        );
    }
}
