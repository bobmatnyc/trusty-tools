//! `tm skills` command group (#10184).
//!
//! Why: an external git repo of skills needs a register verb and a refresh verb.
//! What: [`SkillsAction`] — `source add|list|remove` and `sync`.
//! Test: `cli_parses_skills_source_add`, `cli_parses_skills_sync`.

use clap::Subcommand;

/// Actions for `tm skills`.
#[derive(Debug, Subcommand)]
pub(crate) enum SkillsAction {
    /// Manage git repositories that supply skills to the user tier.
    Source {
        /// Source action to perform.
        #[command(subcommand)]
        action: SkillSourceAction,
    },
    /// Clone or refresh every configured source into `~/.trusty-mpm/skills/`.
    Sync,
}

/// Actions for `tm skills source`.
#[derive(Debug, Subcommand)]
pub(crate) enum SkillSourceAction {
    /// Register a git skill source in `config.toml`, then sync.
    ///
    /// Credentials come from git or the gh credential helper; none is stored.
    Add {
        /// Git URL: https://, ssh://, file:///<path> or user@host:path.
        // #10184: not `url`, which is the global `--url` arg id (#10569).
        #[arg(value_name = "GIT_URL")]
        repo_url: String,
        /// Source name (default: the repository name from the URL).
        #[arg(long)]
        name: Option<String>,
        /// Branch, tag or commit (default: the remote default branch).
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Sub-directory of the repo holding `<skill>/SKILL.md` directories.
        #[arg(long)]
        path: Option<String>,
    },
    /// List configured sources with their last sync.
    List,
    /// Remove a source from `config.toml`; copied skills stay in place.
    Remove {
        /// Source name.
        name: String,
    },
}
