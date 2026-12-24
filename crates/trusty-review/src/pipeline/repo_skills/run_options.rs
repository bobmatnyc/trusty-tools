//! The review options the CLI `run` command builds (#11899, #13456).
//!
//! Why: a `--local-diff` file or stdin diff has no base commit, so it read no
//! repo review skill (DOC-93 RS-45). `--skills-repo` and `--skills-base-sha`
//! name the repository and commit; without them `run` must build exactly the
//! options it built before. The builder lives in the library so a test can
//! call it and read the options it returns.
//! What: [`run_review_options`]. The token is resolved only for a well-formed
//! pin, in the CLI order, and is never logged.
//! Test: `run_options_without_skills_flags_are_todays_options`,
//! `run_options_with_malformed_skills_flags_resolve_no_token`.

use super::{RepoSkillsInput, SkillsPin};
use crate::config::ReviewConfig;
use crate::integrations::github::{AuthStrategy, GithubClient};
use crate::pipeline::optional_context::{OptionalContextRequest, ReviewOptions};

/// The options `run` hands the pipeline, from its `--skills-*` flags.
///
/// Why: DOC-93 RS-37, RS-53 — the cwd's git root by default; the pinned
/// repository and commit when both flags are given, and then never the cwd.
/// What: either flag `None` → `with_repo_skills(RepoSkillsInput::from_cwd())`,
/// as before #13456 (clap makes each flag require the other). Both → a
/// [`SkillsPin`] through `with_pinned_repo_skills`, with a token from
/// `GITHUB_TOKEN`, `GH_TOKEN`, then `gh auth token` when the pin is
/// well-formed; a malformed pin resolves no token and makes no request.
/// Test: `run_options_without_skills_flags_are_todays_options`,
/// `run_options_with_malformed_skills_flags_resolve_no_token`.
pub async fn run_review_options(
    config: &ReviewConfig,
    skills_repo: Option<&str>,
    skills_base_sha: Option<&str>,
    request: OptionalContextRequest,
) -> ReviewOptions {
    let options = ReviewOptions::new(request);
    let (Some(repo), Some(sha)) = (skills_repo, skills_base_sha) else {
        return options.with_repo_skills(RepoSkillsInput::from_cwd());
    };
    let pin = SkillsPin::new(repo, sha);
    let pin = if pin.needs_token() {
        pin.with_token(cli_token(config).await)
    } else {
        pin // malformed: no token is resolved and no request is made
    };
    options.with_pinned_repo_skills(pin)
}

/// A developer token in the CLI order; `Err` names why there is none.
async fn cli_token(config: &ReviewConfig) -> Result<String, String> {
    let client = GithubClient::new().map_err(|e| format!("GitHub HTTP client: {e}"))?;
    AuthStrategy::Cli
        .resolve_token(&client, config, "")
        .await
        .map_err(|e| e.to_string())
}
