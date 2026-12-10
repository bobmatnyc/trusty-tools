//! `tm commit-trailers` flags (#7074).
//!
//! Why (#12897): moved out of `cli/mod.rs`, which sits at the 500-SLOC cap, to
//! make room for the `tm turns` variant.
//! What: [`CommitTrailersArgs`], unchanged; re-exported at `cli::*`.
//! Test: `cli_parses_commit_trailers`.

/// Flags for [`crate::cli::Command::CommitTrailers`] (`tm commit-trailers`, #7074).
///
/// Why: the same one-line-dispatch-arm reason as
/// [`crate::cli::ReinstallArgs`] — `main.rs` sits against the 500-SLOC
/// production cap.
/// What: the one optional path the `prepare-commit-msg` hook passes.
/// Test: `cli_parses_commit_trailers`.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct CommitTrailersArgs {
    /// Commit message file to splice the trailers into, as git hands one to a
    /// `prepare-commit-msg` hook. Omitted, the trailers go to stdout.
    #[arg(long, value_name = "PATH")]
    pub(crate) message_file: Option<std::path::PathBuf>,
    /// Git's commit source — its second `prepare-commit-msg` argument (#7249).
    ///
    /// `merge` and `squash` write nothing; `commit` (cherry-pick, revert,
    /// amend, `-c`/`-C`) strips any inherited block before stamping; anything
    /// else, the empty string included, stamps as usual.
    #[arg(long, value_name = "SOURCE")]
    pub(crate) commit_source: Option<String>,
}
