//! The AWS region and profile an assistant declares for Bedrock (#14745).
//!
//! Why: `[llm] aws_profile` / `aws_region` were parsed and merged across
//! `extends` but never read, so a declared profile had no effect and the SDK
//! default chain signed every Bedrock call.
//! What: [`declared_aws_in`] reads both from the assistant's own agent config
//! (the one named by its home id, `extends` resolved); with no such file in
//! any agent directory nothing is declared, and a file that does not load is
//! an error. [`production_client_in`] builds the engine's inference client on
//! them, checking a declared profile only when an `[ask]` model routes to
//! Bedrock. [`check_at_start`] is that build, logged, for the daemon and the
//! Runner to refuse an engine before they serve it.
//! Test: `super::tests::declared_aws_tests::an_agent_package_that_does_not_load_is_an_error`,
//! `super::tests::declared_aws_tests::a_declared_profile_gates_only_a_bedrock_ask`.

use std::path::PathBuf;
use std::sync::Arc;

use trusty_code::llm::InferenceAdapter;

use super::AskError;
use crate::agents::FALLBACK_MODEL;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// What an assistant's agent config declares for Bedrock.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct DeclaredAws {
    /// The agent config file read; `None` when the assistant has none.
    pub(crate) source: Option<PathBuf>,
    /// `[llm] aws_region`.
    pub(crate) region: Option<String>,
    /// `[llm] aws_profile`.
    pub(crate) profile: Option<String>,
}

/// Refuse, before anything is served, an engine for `home` that cannot be built.
///
/// Why (#14745): an undefined declared profile must fail the daemon's and the
/// Runner's start, not each ask after it.
/// What: [`production_client_in`] over the default agent directories, its
/// client dropped. Logs once which agent config file was read (the path, no
/// value) and whether the profile is checked, i.e. whether Bedrock was decided.
/// Test: `a_declared_aws_profile_that_is_not_defined_fails_the_start`
/// (`tests/ask_daemon.rs`), `an_instance_with_an_undefined_profile_is_not_hosted`
/// (`tests/runner.rs`).
pub(crate) fn check_at_start(home: &AssistantHome) -> Result<(), AskError> {
    let dirs = crate::agents::agents_dir_candidates();
    let declared = declared_aws_in(&dirs, home)?;
    let bedrock = calls_bedrock(home);
    // #14745: the path makes "no profile" visible; no value is logged.
    match &declared.source {
        Some(path) => tracing::info!(
            "ask `{}`: AWS settings from {}; Bedrock decided: {bedrock}",
            home.id(),
            path.display()
        ),
        None => tracing::info!(
            "ask `{}`: no agent config, so no AWS profile is declared; Bedrock decided: {bedrock}",
            home.id()
        ),
    }
    // Db3: with `[aws_signin]`, a Bedrock engine runs only isolated.
    if bedrock {
        crate::aws_signin::check_at_start(declared.profile.as_deref())
            .map_err(|e| AskError::Client(e.to_string()))?;
    }
    client_for(&declared, bedrock).map(drop)
}

/// The production inference client for `home`, on its declared AWS settings.
/// Test: `super::tests::declared_aws_tests::a_declared_profile_gates_only_a_bedrock_ask`.
pub(super) fn production_client(
    home: &AssistantHome,
) -> Result<Arc<dyn InferenceAdapter>, AskError> {
    production_client_in(&crate::agents::agents_dir_candidates(), home)
}

/// [`production_client`] with the agent directories `dirs`.
///
/// What: `trusty_code::task::mock_llm::build_llm_client_for_bedrock` with the
/// declared region and profile. The profile is checked now only when an
/// `[ask]` model of `home` routes to Bedrock; otherwise an undefined one is
/// refused only if a Bedrock call is ever made. A mock client still wins.
/// Test: `super::tests::declared_aws_tests::a_declared_profile_gates_only_a_bedrock_ask`.
pub(super) fn production_client_in(
    dirs: &[PathBuf],
    home: &AssistantHome,
) -> Result<Arc<dyn InferenceAdapter>, AskError> {
    client_for(&declared_aws_in(dirs, home)?, calls_bedrock(home))
}

/// The client on `declared`; `check` refuses an undefined profile now.
fn client_for(declared: &DeclaredAws, check: bool) -> Result<Arc<dyn InferenceAdapter>, AskError> {
    trusty_code::task::mock_llm::build_llm_client_for_bedrock(
        declared.region.as_deref(),
        declared.profile.as_deref(),
        check,
    )
    .map_err(|e| AskError::Client(e.to_string()))
}

/// Whether an ask of `home` can call Bedrock: its `[ask] model` (or the
/// default model) or `brief_model` routes there. A `config.toml` that cannot
/// be read counts as Bedrock, so the check fails closed; the ask itself then
/// refuses on that file.
fn calls_bedrock(home: &AssistantHome) -> bool {
    let Ok(config) = read_home_config(home) else {
        return true;
    };
    let ask = config.map(|c| c.ask).unwrap_or_default();
    let model = ask
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| FALLBACK_MODEL.to_string());
    [Some(model.as_str()), ask.brief_model.as_deref()]
        .into_iter()
        .flatten()
        .any(routes_to_bedrock)
}

/// Whether `model` routes to Bedrock, by trusty-code's own routing rule
/// (`lemonade/`, `local/` and OpenRouter slugs do not).
fn routes_to_bedrock(model: &str) -> bool {
    trusty_code::provider::provider_for(model).name() == "bedrock"
}

/// The AWS settings the agent config of `home`, searched in `dirs`, declares.
///
/// What: nothing is declared only when no `<id>/`, `<id>.toml` or `<id>.md`
/// exists in any directory (the loader's own tiers and order). Otherwise
/// the config is loaded with `extends` resolved, and an error loading it is
/// [`AskError::Client`], never "nothing declared".
/// Test: `super::tests::declared_aws_tests::an_agent_package_that_does_not_load_is_an_error`.
pub(crate) fn declared_aws_in(
    dirs: &[PathBuf],
    home: &AssistantHome,
) -> Result<DeclaredAws, AskError> {
    let id = home.id().as_str();
    let Some(source) = config_source(dirs, id) else {
        return Ok(DeclaredAws::default());
    };
    let config = crate::agents::AgentConfig::by_name_in(dirs, id).map_err(|e| {
        AskError::Client(format!(
            "the agent config of `{id}` ({}) does not load, so its declared AWS \
             profile is unknown: {e:#}",
            source.display()
        ))
    })?;
    Ok(DeclaredAws {
        source: Some(source),
        region: config.llm.aws_region,
        profile: config.llm.aws_profile,
    })
}

/// The first agent config file for `id` in `dirs`, in the loader's order:
/// per directory a `<id>/` package (its `agent.toml`), then `<id>.toml`,
/// then `<id>.md`.
fn config_source(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        let package = dir.join(id);
        if package.is_dir() {
            return Some(package.join("agent.toml"));
        }
        [format!("{id}.toml"), format!("{id}.md")]
            .into_iter()
            .map(|name| dir.join(name))
            .find(|path| path.exists())
    })
}
