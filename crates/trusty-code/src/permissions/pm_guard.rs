//! tm's pm-guard on tcode tool calls (#12707) — compile skeleton.
//!
//! Why: the tests for #12707 land first and must fail on their assertions,
//! not on missing items.
//! What: the public surface with no behaviour: no guard call is made.
//! Test: `permissions::tests::pm_guard_tests`, `agent_loop::tests::pm_guard`.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::gate::Outcome;

/// The program tcode runs.
pub const TM_PROGRAM: &str = "tm";

/// The arguments of the guard invocation.
pub const TM_GUARD_ARGS: &[&str] = &["hook", "--pm-guard"];

/// How long one guard call may take.
pub const PM_GUARD_TIMEOUT: Duration = Duration::from_secs(10);

/// The text every fail-closed refusal starts with.
pub const FAIL_CLOSED_PREFIX: &str =
    "tcode refused the call: the tm pm-guard check failed (fail-closed): ";

/// Why one guard call produced no verdict.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PmGuardError {
    /// The guard printed output tcode cannot parse.
    #[error("`tm hook --pm-guard` printed output tcode cannot parse: {0}")]
    Unparseable(String),
}

/// One guard decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The guard does not refuse the call.
    Allow,
    /// The guard refuses the call; the text is its reason.
    Deny(String),
}

/// The pm-guard check of one tm-managed run.
#[derive(Debug, Clone)]
pub struct PmGuard {
    managed_session_id: String,
    top_level_agent_id: String,
    search_path: Option<OsString>,
    timeout: Duration,
}

impl PmGuard {
    /// A guard for `managed_session_id`.
    pub fn new(
        managed_session_id: impl Into<String>,
        top_level_agent_id: impl Into<String>,
    ) -> Self {
        Self {
            managed_session_id: managed_session_id.into(),
            top_level_agent_id: top_level_agent_id.into(),
            search_path: None,
            timeout: PM_GUARD_TIMEOUT,
        }
    }

    /// The guard a run needs.
    pub fn for_managed_session(
        _managed_session_id: Option<&str>,
        _top_level_agent_id: &str,
    ) -> Option<Arc<Self>> {
        None
    }

    /// Run the guard with `path` as its `PATH`.
    pub fn with_search_path(mut self, path: impl Into<OsString>) -> Self {
        self.search_path = Some(path.into());
        self
    }

    /// Replace [`PM_GUARD_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The gate's answer for one call.
    pub async fn outcome(
        &self,
        _tool: &str,
        _args: &Value,
        _agent_name: &str,
        _agent_id: &str,
        _cwd: Option<&Path>,
    ) -> Outcome {
        Outcome::Allow
    }

    /// The Claude Code `PreToolUse` payload for one call.
    pub fn payload(
        &self,
        _tool_name: &str,
        tool_input: Value,
        _agent_name: &str,
        _agent_id: &str,
        _cwd: Option<&Path>,
    ) -> Value {
        let _ = (
            &self.managed_session_id,
            &self.top_level_agent_id,
            &self.search_path,
            self.timeout,
        );
        tool_input
    }
}

/// Read a guard's exit code and output.
pub fn interpret(
    _code: Option<i32>,
    _stdout: &[u8],
    _stderr: &[u8],
) -> Result<Verdict, PmGuardError> {
    Ok(Verdict::Allow)
}

/// Map one tcode tool call to the Claude Code calls it stands for.
pub fn claude_calls(tool: &str, args: &Value) -> Vec<(String, Value)> {
    vec![(tool.to_string(), args.clone())]
}
