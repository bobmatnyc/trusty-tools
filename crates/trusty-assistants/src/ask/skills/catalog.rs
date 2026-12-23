//! The fixed compile-time catalog of native tools a skill may bind (#12981).
//!
//! Why: a skill manifest is data in the assistant's home; it must never be
//! able to enable a tool by a name it invented. Only the names in
//! [`NATIVE_TOOLS`] map to code, and the mapping lives here, in the binary.
//! What: [`build`] turns a manifest's tool names and `[config]` table into
//! ask-registry tools, or one [`SkillError`] that disables the whole skill.
//! The train tools and the sync check (#12986) implement
//! `trusty_agents_common::ToolExecutor`; [`Common`] adapts them to the
//! `trusty_code` trait the ask registry takes.
//! Test: `super::tests::an_unknown_native_tool_disables_the_skill`,
//! `super::tests::the_skill_config_reaches_the_tools`.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::SkillError;
use crate::tools::granola_sync::{GranolaSyncConfig, GranolaSyncTool};
use crate::tools::izzie::metro_north::{
    API_KEY_ENV, FeedSource, GetTrainAlertsTool, GetTrainScheduleTool,
};

/// The schedule tool's name.
pub const TRAIN_SCHEDULE_TOOL: &str = "get_train_schedule";
/// The alerts tool's name.
pub const TRAIN_ALERTS_TOOL: &str = "get_train_alerts";

/// The local sync check's name (#12986).
pub const GRANOLA_SYNC_TOOL: &str = crate::tools::granola_sync::TOOL_NAME;

/// Every native tool name a skill manifest may name; nothing else binds.
pub const NATIVE_TOOLS: &[&str] = &[TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL, GRANOLA_SYNC_TOOL];

/// #12981: the only hosts a train skill's `feed_url` may name (port 443).
const FEED_HOSTS: &[&str] = &["api-endpoint.mta.info"];
/// #12981: the only variables a train skill's `api_key_env` may name.
const FEED_KEY_VARS: &[&str] = &[API_KEY_ENV];

/// A train skill's `[config]` table. Unknown keys are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrainFeedConfig {
    /// The GTFS-Realtime feed URL; `https` on a [`FEED_HOSTS`] host only.
    feed_url: String,
    /// The NAME of the variable that may hold a gateway key; one of
    /// [`FEED_KEY_VARS`].
    #[serde(default)]
    api_key_env: Option<String>,
}

impl TrainFeedConfig {
    /// The checked [`FeedSource`]; a URL or variable outside the allowlists
    /// is an error.
    ///
    /// Why: #12981 — the manifest is untrusted data; with a free host and a
    /// free variable name it could send any process secret to any host.
    /// What: `feed_url` must parse as `https`, with no user info, port 443,
    /// and a host in [`FEED_HOSTS`]; `api_key_env`, when set, must be in
    /// [`FEED_KEY_VARS`].
    /// Test: `super::tests::a_feed_host_or_key_variable_outside_the_allowlist_disables_the_skill`.
    fn source(self) -> Result<FeedSource, SkillError> {
        let url = reqwest::Url::parse(&self.feed_url)
            .map_err(|e| SkillError::Config(format!("`feed_url` is not a URL: {e}")))?;
        let allowed_host = url.host_str().is_some_and(|h| FEED_HOSTS.contains(&h));
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port_or_known_default() != Some(443)
            || !allowed_host
        {
            return Err(SkillError::Config(format!(
                "`feed_url` must be an https URL on {}",
                FEED_HOSTS.join(", ")
            )));
        }
        if let Some(name) = &self.api_key_env
            && !FEED_KEY_VARS.contains(&name.as_str())
        {
            return Err(SkillError::Config(format!(
                "`api_key_env` may only name {}",
                FEED_KEY_VARS.join(", ")
            )));
        }
        Ok(FeedSource {
            url: self.feed_url,
            api_key_env: self.api_key_env,
        })
    }
}

/// The ask-registry tools for `names`, configured from `config`.
///
/// What: no names and no config is an instructions-only skill (no tools); a
/// config with no tool, a name outside [`NATIVE_TOOLS`], or a config that
/// fails its tool family's config type is an error, and no tool is returned.
/// [`GRANOLA_SYNC_TOOL`] is bound alone and reads [`GranolaSyncConfig`]; the
/// train tools read [`TrainFeedConfig`].
/// Test: `super::tests::an_unknown_native_tool_disables_the_skill`,
/// `super::tests::an_unknown_key_disables_the_skill`,
/// `granola_skill_tests::a_bad_config_disables_the_whole_skill`.
pub(super) fn build(
    names: &[String],
    config: &toml::Table,
) -> Result<Vec<Arc<dyn ToolExecutor>>, SkillError> {
    if let Some(unknown) = names.iter().find(|n| !NATIVE_TOOLS.contains(&n.as_str())) {
        return Err(SkillError::UnknownTool(unknown.clone()));
    }
    if names.is_empty() {
        if config.is_empty() {
            return Ok(Vec::new());
        }
        return Err(SkillError::Config(
            "a `[config]` table needs a native tool".into(),
        ));
    }
    // #12986: each tool family parses its own `[config]`, so a skill binds
    // one family; the sync check reads only its own keys.
    if names.iter().any(|n| n == GRANOLA_SYNC_TOOL) {
        if names.len() != 1 {
            return Err(SkillError::Config(format!(
                "`{GRANOLA_SYNC_TOOL}` is bound alone, with no other tool"
            )));
        }
        return Ok(vec![adapt(GranolaSyncTool::new(granola_config(config)?))]);
    }
    let source = train_source(config)?;
    names
        .iter()
        .map(|name| match name.as_str() {
            TRAIN_SCHEDULE_TOOL => Ok(adapt(GetTrainScheduleTool::with_source(source.clone()))),
            TRAIN_ALERTS_TOOL => Ok(adapt(GetTrainAlertsTool::with_source(source.clone()))),
            other => Err(SkillError::UnknownTool(other.to_string())),
        })
        .collect()
}

/// The checked [`FeedSource`] a train skill's `[config]` table names.
/// Test: `super::tests::the_skill_config_reaches_the_tools`.
pub(super) fn train_source(config: &toml::Table) -> Result<FeedSource, SkillError> {
    let train: TrainFeedConfig = config
        .clone()
        .try_into()
        .map_err(|e| SkillError::Config(e.to_string()))?;
    train.source()
}

/// The checked [`GranolaSyncConfig`] a sync-check skill's `[config]` names.
/// Test: `granola_skill_tests::a_bad_config_disables_the_whole_skill`.
pub(super) fn granola_config(config: &toml::Table) -> Result<GranolaSyncConfig, SkillError> {
    let parsed: GranolaSyncConfig = config
        .clone()
        .try_into()
        .map_err(|e| SkillError::Config(e.to_string()))?;
    let checked = parsed.validate();
    checked.map_err(|e| SkillError::Config(e.to_string()))
}

/// `tool` as an ask-registry tool.
fn adapt<T: trusty_agents_common::ToolExecutor + 'static>(tool: T) -> Arc<dyn ToolExecutor> {
    Arc::new(Common(tool))
}

/// A `trusty_agents_common` tool behind the `trusty_code` trait.
///
/// What: forwards name, schema and execute; a recoverable error stays
/// recoverable and a fatal one stays fatal.
/// Test: `super::tests::a_home_with_the_skill_gets_the_train_tools`.
pub(super) struct Common<T>(pub(super) T);

#[async_trait]
impl<T: trusty_agents_common::ToolExecutor + 'static> ToolExecutor for Common<T> {
    fn name(&self) -> &str {
        trusty_agents_common::ToolExecutor::name(&self.0)
    }

    fn schema(&self) -> Value {
        trusty_agents_common::ToolExecutor::schema(&self.0)
    }

    async fn execute(&self, args: Value) -> ToolResult {
        use trusty_agents_common::ToolResult as Inner;
        match trusty_agents_common::ToolExecutor::execute(&self.0, args).await {
            Inner::Success(text) => ToolResult::ok(text),
            Inner::Error {
                message,
                recoverable: true,
            } => ToolResult::err(message),
            Inner::Error { message, .. } => ToolResult::fatal(message),
        }
    }
}

#[cfg(test)]
#[path = "granola_skill_tests.rs"]
mod granola_skill_tests;
