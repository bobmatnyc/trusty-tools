//! `run`'s repo-skills input (#11899, #13456).
//!
//! Why: a `--local-diff` file or stdin diff has no base commit, so it read no
//! repo review skill (DOC-93 RS-45). `--skills-repo` and `--skills-base-sha`
//! name the repository and commit; without them `run` builds exactly the
//! options it built before.
//! What: [`run_review_options`] builds the review options; [`skills_pin`]
//! reads the two flags. The token is resolved only for a well-formed pin, in
//! the CLI order, and is never logged.
//! Test: `run_skills_tests.rs`.

use trusty_review::{
    config::ReviewConfig,
    integrations::github::{AuthStrategy, GithubClient},
    pipeline::{OptionalContextRequest, RepoSkillsInput, ReviewOptions, SkillsPin},
};

use crate::commands::run::RunArgs;

/// The options `cmd_run` hands the pipeline.
///
/// Why: DOC-93 RS-37, RS-53 — the cwd's git root by default; the pinned
/// repository and commit when both flags are given, and then never the cwd.
/// What: no flags → `with_repo_skills(RepoSkillsInput::from_cwd())`, as
/// before #13456. Both flags → [`SkillsPin`], with a token from
/// `GITHUB_TOKEN`, `GH_TOKEN`, then `gh auth token` when the pin is
/// well-formed, through `with_pinned_repo_skills`.
/// Test: `skills_flags_absent_build_no_pin`, `malformed_skills_flags_build_a_refused_pin`.
pub(crate) async fn run_review_options(
    config: &ReviewConfig,
    args: &RunArgs,
    request: OptionalContextRequest,
) -> ReviewOptions {
    let options = ReviewOptions::new(request);
    let Some(pin) = skills_pin(args) else {
        return options.with_repo_skills(RepoSkillsInput::from_cwd());
    };
    let pin = if pin.needs_token() {
        pin.with_token(cli_token(config).await)
    } else {
        pin // malformed: no token is resolved and no request is made
    };
    options.with_pinned_repo_skills(pin)
}

/// The pin `--skills-repo` and `--skills-base-sha` name, or `None` without them.
///
/// What: clap makes each flag require the other, so one alone never parses.
pub(crate) fn skills_pin(args: &RunArgs) -> Option<SkillsPin> {
    let repo = args.skills_repo.as_deref()?;
    let sha = args.skills_base_sha.as_deref()?;
    Some(SkillsPin::new(repo, sha))
}

/// A developer token in the CLI order; `Err` names why there is none.
async fn cli_token(config: &ReviewConfig) -> Result<String, String> {
    let client = GithubClient::new().map_err(|e| format!("GitHub HTTP client: {e}"))?;
    AuthStrategy::Cli
        .resolve_token(&client, config, "")
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "run_skills_tests.rs"]
mod tests;
