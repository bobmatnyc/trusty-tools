//! The AWS region and profile an assistant declares for Bedrock (#14745).
//!
//! Why: `[llm] aws_profile` / `aws_region` were parsed and merged across
//! `extends` but never read, so a declared profile had no effect and the SDK
//! default chain signed every Bedrock call.
//! What: [`production_client`] builds the engine's inference client on the
//! values [`declared_aws_in`] reads from the assistant's own agent config (the
//! one named by its home id, `extends` resolved). An assistant with no agent
//! config declares neither. A config that exists but does not load is an
//! error, never "nothing declared".
//! Test: the client side is `crates/trusty-common/src/inference/bedrock/profile_tests.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use trusty_code::llm::InferenceAdapter;

use super::AskError;
use crate::assistants::AssistantHome;

/// The production inference client for `home`, on its declared AWS settings.
///
/// What: `trusty_code::task::mock_llm::build_llm_client_for_bedrock` with the
/// region and profile from [`declared_aws_in`] over the default agent
/// directories. A declared profile the AWS files do not define is
/// [`AskError::Client`] naming it; a mock client still wins.
pub(super) fn production_client(
    home: &AssistantHome,
) -> Result<Arc<dyn InferenceAdapter>, AskError> {
    let dirs = crate::agents::agents_dir_candidates();
    let (region, profile) = declared_aws_in(&dirs, home)?;
    trusty_code::task::mock_llm::build_llm_client_for_bedrock(region.as_deref(), profile.as_deref())
        .map_err(|e| AskError::Client(e.to_string()))
}

/// `(aws_region, aws_profile)` from the agent config of `home`, searched in `dirs`.
pub(super) fn declared_aws_in(
    dirs: &[PathBuf],
    home: &AssistantHome,
) -> Result<(Option<String>, Option<String>), AskError> {
    let id = home.id().as_str();
    if !crate::agents::agent_name_resolves(dirs, id) {
        return Ok((None, None));
    }
    let config = crate::agents::AgentConfig::by_name_in(dirs, id).map_err(|e| {
        AskError::Client(format!(
            "the agent config of `{id}` does not load, so its declared AWS profile \
             is unknown: {e:#}"
        ))
    })?;
    Ok((config.llm.aws_region, config.llm.aws_profile))
}
