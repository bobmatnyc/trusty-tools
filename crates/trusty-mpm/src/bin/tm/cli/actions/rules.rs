//! `tm rules check`: refuse a rule change that has no signed approval.
//!
//! What: [`RulesAction`], [`RulesCheckArgs`] and [`RulesTextArgs`]; the check is
//! `trusty_mpm::core::rule_gate`.
//! Test: `cli_parses_rules_check`, `cli_parses_rules_approval_text`.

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
    /// Print the approval of every rule change between the pin and a commit.
    ///
    /// Run it inside the candidate's repository. The text on stdout is what
    /// the approver signs as `approval.toml`; the list for a person is on
    /// stderr. It signs nothing, reads no key and runs no candidate code.
    ApprovalText(RulesTextArgs),
}

/// Flags of `tm rules approval-text`.
#[derive(Debug, clap::Args)]
pub(crate) struct RulesTextArgs {
    /// Project slug; picks the pin.
    #[arg(long)]
    pub(crate) project: String,
    /// The commit to approve.
    #[arg(long)]
    pub(crate) candidate: String,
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
    /// Compare results only, for a project without a pin. A rule change that
    /// no example shows then passes. Refused when the project has a pin.
    #[arg(long)]
    pub(crate) results_only: bool,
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
    fn cli_parses_rules_approval_text() {
        let line = ["tm", "rules", "approval-text", "--project", "p"];
        assert!(
            Cli::try_parse_from(line).is_err(),
            "--candidate is required"
        );
        let cli = Cli::try_parse_from(line.iter().chain(&["--candidate", "abc"]));
        let Some(Command::Rules {
            action: RulesAction::ApprovalText(args),
        }) = cli.expect("parses").command
        else {
            panic!("expected approval-text");
        };
        assert_eq!(
            (args.project.as_str(), args.candidate.as_str()),
            ("p", "abc")
        );
    }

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
        assert!(!args.results_only, "the weaker check is never the default");
        assert!(
            Cli::try_parse_from(&line[..7]).is_err(),
            "--candidate is required"
        );
    }
}
