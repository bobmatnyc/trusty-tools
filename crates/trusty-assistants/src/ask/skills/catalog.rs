//! The fixed compile-time catalog of native tools a skill may bind (#12981).
//!
//! Why: a skill manifest is data in the assistant's home; it must never be
//! able to enable a tool by a name it invented. Only the names in
//! [`NATIVE_TOOLS`] map to code, and the mapping lives here, in the binary.
//! What: [`build`] turns a manifest's tool names and `[config]` table into
//! ask-registry tools, or one [`SkillError`] that disables the whole skill.
//! The train tools implement `trusty_agents_common::ToolExecutor`; [`Common`]
//! adapts them to the `trusty_code` trait the ask registry takes.
//! Test: `super::tests::an_unknown_native_tool_disables_the_skill`,
//! `super::tests::the_skill_config_reaches_the_tools`.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::SkillError;
use crate::tools::izzie::metro_north::{FeedSource, GetTrainAlertsTool, GetTrainScheduleTool};

/// The schedule tool's name.
pub const TRAIN_SCHEDULE_TOOL: &str = "get_train_schedule";
/// The alerts tool's name.
pub const TRAIN_ALERTS_TOOL: &str = "get_train_alerts";

/// Every native tool name a skill manifest may name; nothing else binds.
pub const NATIVE_TOOLS: &[&str] = &[TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL];

/// A train skill's `[config]` table. Unknown keys are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrainFeedConfig {
    /// The GTFS-Realtime feed URL; `https` only.
    feed_url: String,
    /// The NAME of the environment variable that may hold a gateway key.
    #[serde(default)]
    api_key_env: Option<String>,
}

impl TrainFeedConfig {
    /// The checked [`FeedSource`]; a bad URL or variable name is an error.
    fn source(self) -> Result<FeedSource, SkillError> {
        if !self.feed_url.starts_with("https://") {
            return Err(SkillError::Config("`feed_url` must be an https URL".into()));
        }
        if let Some(name) = &self.api_key_env {
            if name.is_empty() || !name.chars().all(env_name_char) {
                return Err(SkillError::Config(
                    "`api_key_env` must name an environment variable (A-Z, 0-9, _)".into(),
                ));
            }
        }
        Ok(FeedSource {
            url: self.feed_url,
            api_key_env: self.api_key_env,
        })
    }
}

/// True for a character allowed in an environment variable name here.
fn env_name_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
}

/// The ask-registry tools for `names`, configured from `config`.
///
/// What: no names and no config is an instructions-only skill (no tools); a
/// config with no tool, a name outside [`NATIVE_TOOLS`], or a config that
/// fails [`TrainFeedConfig`] is an error, and no tool is returned.
/// Test: `super::tests::an_unknown_native_tool_disables_the_skill`,
/// `super::tests::an_unknown_key_disables_the_skill`.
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
        return Err(SkillError::Config("a `[config]` table needs a native tool".into()));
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
