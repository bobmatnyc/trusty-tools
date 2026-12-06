//! `tm archive` — copy closed transcripts and prompt logs to S3 (#12739).
//!
//! What: [`ArchiveAction`] — `run [--dry-run]`.
//! Test: `cli_parses_archive_run_and_dry_run`.

use clap::Subcommand;

/// Actions for the `archive` subcommand.
#[derive(Debug, Subcommand)]
pub(crate) enum ArchiveAction {
    /// Upload closed Claude transcripts and trusty-memory prompt logs.
    ///
    /// Uploads files last modified before today and at least
    /// `archive.min_age_days` old from `~/.claude/projects` (sub-agents
    /// included) and the trusty-memory prompt-log directory. Keeps only the
    /// text of user and assistant messages, removes credential shapes, and
    /// records each confirmed upload in the archive ledger. Local files are
    /// never changed. Needs `archive.bucket` and `archive.aws_profile` in
    /// `~/.trusty-tools/trusty-mpm/config.yaml`; exits non-zero without them,
    /// and when any file failed.
    Run {
        /// Build every upload and print the keys; upload and record nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::ArchiveAction;
    use crate::cli::{Cli, Command};

    /// #12739: `tm archive run` and its `--dry-run` flag; `archive` alone is refused.
    #[test]
    fn cli_parses_archive_run_and_dry_run() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["trusty-mpm", "archive"];
            argv.extend_from_slice(args);
            match Cli::try_parse_from(argv).expect("parses").command {
                Some(Command::Archive { action }) => action,
                other => panic!("expected archive, got {other:?}"),
            }
        };
        assert!(matches!(
            parse(&["run"]),
            ArchiveAction::Run { dry_run: false }
        ));
        assert!(matches!(
            parse(&["run", "--dry-run"]),
            ArchiveAction::Run { dry_run: true }
        ));
        assert!(Cli::try_parse_from(["trusty-mpm", "archive"]).is_err());
    }
}
