//! A delegated coder that runs under its own harness (#14138).
//!
//! Why: a PM in normal mode must be able to hand coding to an agent that runs
//! in micro mode: micro's prompt and one sandboxed `bash`. The runner stays
//! policy-free, as it does for tools ([`super::RegistryFactory`]): the caller
//! injects how a coder's harness is prepared, and tests inject a harness that
//! refuses.
//! What: [`CoderHarness::prepare`] returns a [`CoderRun`] or the reason the
//! harness cannot serve the agent. `run_pipeline` then runs the coder with
//! that prompt, that registry and that mode instead of the factory's tools.
//! A refusal fails the delegation; there is no fallback to the factory.
//! Test: `runner::coder_tests`, `task::micro_delegate_tests`.

use async_trait::async_trait;

use crate::agent_loop::DropFile;
use crate::agents::AgentConfig;
use crate::mode::HarnessMode;
use crate::tools::ToolRegistry;

/// What one delegated coder runs with in place of the normal prompt and tools.
pub(crate) struct CoderRun {
    /// The whole system prompt.
    pub(crate) prompt: String,
    /// The coder's only tools.
    pub(crate) tools: ToolRegistry,
    /// Where the coder asks to drop old turns.
    pub(crate) drop_file: Option<DropFile>,
}

/// Prepares the harness every delegated agent of one runner runs under.
///
/// Why: the micro sandbox lives in `task::micro` and can be refused by the
/// platform (Landlock ABI below 3, no backend); the runner must not know how.
/// What: `mode` is the coder's mode, which its loop runs in and which prefixes
/// its agent id on every event. `prepare` is called once per delegation,
/// before the coder's first model call.
/// Test: `runner::coder_tests::a_refused_harness_fails_the_delegation_and_builds_no_tools`.
#[async_trait]
pub(crate) trait CoderHarness: Send + Sync {
    /// The mode the coder runs in.
    fn mode(&self) -> HarnessMode;

    /// The coder's prompt and tools for `agent`, or why it cannot run.
    async fn prepare(&self, agent: &AgentConfig) -> Result<CoderRun, String>;
}

/// The id of one delegated agent on its events and permission checks.
///
/// Why (#14138): the id is on every event of a delegation (`agent_spawned`,
/// tool events, `agent_done`), so a coder's mode prefixed there is visible
/// everywhere without a new event field. trusty-mpm's guard treats every id
/// that is not `pm-<session>` as a delegated agent's, so the prefix changes
/// nothing there.
/// What: `micro-<uuid>` for a micro coder; a bare UUID v4 otherwise, as before.
/// Test: `runner::coder_tests::the_agent_id_names_the_coders_mode`.
pub(crate) fn delegate_agent_id(coder_mode: Option<HarnessMode>) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    match coder_mode {
        Some(mode) => format!("{}-{id}", mode.as_str()),
        None => id,
    }
}
