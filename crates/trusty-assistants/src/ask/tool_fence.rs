//! The untrusted-text fence on ask-path tool results (#13322, write-map C10).
//!
//! Why: a tool that reads an outside system (Slack, Notion, mail, a web page,
//! any MCP server) returns text other people wrote. Spliced into the
//! transcript bare, an instruction inside it reads like one from the owner.
//! Sender text is untrusted (Dgr); `client_surface` is display only (Dd3).
//! What: [`UNFENCED_TOOLS`] is the one table of tools whose result is NOT
//! fenced: text this crate writes from its own state, or text that already
//! carries its own fence. Every other tool, including any tool added later,
//! is fenced ([`is_fenced`]). [`fenced`] wraps a registry so each fenced
//! tool's result, success or error, reaches the model inside
//! [`TOOL_RESULT_FENCE`] via [`UntrustedFence::wrap_exact`]: the bytes are
//! kept, and a line naming the tag has `<` escaped, so content cannot close
//! the fence early. The engine applies it outside the call log, so the
//! recorded call text stays raw for the answer checks; [`fenced_body`] gives
//! the engine's own reads the text back.
//! Test: `super::tests::tool_fence_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::ABOUT_ME_TOOL_NAME;
use super::mail::SEND_EMAIL_TOOL_NAME;
use super::propose_handoff::PROPOSE_HANDOFF_TOOL_NAME;
use super::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use super::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use super::service_directory::SERVICE_DIRECTORY_TOOL_NAME;
use crate::untrusted::{TOOL_RESULT_FENCE, UntrustedFence};

/// The tools whose result is NOT fenced, each with why. Deny by default: a
/// tool missing here is fenced.
/// #13322 review: `okg_search` is fenced; its hits are ingested outside text.
/// Test: `super::tests::tool_fence_tests::owner_and_system_tools_are_not_fenced`,
/// `super::tests::tool_fence_tests::an_unlisted_tool_defaults_to_fenced`,
/// `super::tests::tool_fence_tests::an_already_fenced_tool_really_carries_its_fence`.
pub const UNFENCED_TOOLS: &[(&str, &str)] = &[
    (ABOUT_ME_TOOL_NAME, "system: this instance's own settings"),
    (SERVICE_DIRECTORY_TOOL_NAME, "system: local service health"),
    (PROPOSE_HANDOFF_TOOL_NAME, "system: the pending proposal"),
    (SAVE_MARKDOWN_TOOL_NAME, "system: the save receipt"),
    (
        SEND_EMAIL_TOOL_NAME,
        "system: the model's own draft, pending approval",
    ),
    (
        READ_SAVED_MARKDOWN_TOOL_NAME,
        "already fenced: SAVED_FILE_FENCE",
    ),
];

/// Whether `name`'s result is fenced: every tool [`UNFENCED_TOOLS`] does not
/// name.
/// Test: `super::tests::tool_fence_tests::an_unlisted_tool_defaults_to_fenced`.
pub fn is_fenced(name: &str) -> bool {
    !UNFENCED_TOOLS.iter().any(|(tool, _)| *tool == name)
}

/// The text inside a [`TOOL_RESULT_FENCE`] that [`fence_result`] made, or
/// `text` unchanged when it is not one.
///
/// Why: #13322 — the engine's own reads (the source lookup) classify the
/// result's lines; the model still sees the fenced text.
/// Test: `super::tests::tool_fence_tests::the_body_of_a_fenced_result_is_the_original_text`.
pub fn fenced_body(text: &str) -> &str {
    let fence = &TOOL_RESULT_FENCE;
    let head = format!("{}\n\n{}\n", fence.preamble(), fence.open());
    let tail = format!("\n{}", fence.close());
    text.strip_prefix(head.as_str())
        .and_then(|rest| rest.strip_suffix(tail.as_str()))
        .unwrap_or(text)
}

/// `result` with its text inside `fence`; telemetry and `recoverable` kept.
/// Test: `super::tests::tool_fence_tests::a_closing_marker_in_a_result_cannot_close_the_fence`,
/// `super::tests::tool_fence_tests::an_error_result_is_fenced_and_stays_recoverable`.
pub fn fence_result(fence: &UntrustedFence, result: ToolResult) -> ToolResult {
    match result {
        ToolResult::Success { text, telemetry } => ToolResult::Success {
            text: fence.wrap_exact(&text),
            telemetry,
        },
        ToolResult::Error {
            message,
            recoverable,
        } => ToolResult::Error {
            message: fence.wrap_exact(&message),
            recoverable,
        },
    }
}

/// One registered tool whose result is fenced when `fence` is set.
struct FencedTool {
    name: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
    fence: bool,
}

#[async_trait]
impl ToolExecutor for FencedTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let result = self.inner.dispatch(&self.name, args).await;
        if self.fence {
            fence_result(&TOOL_RESULT_FENCE, result)
        } else {
            result
        }
    }
}

/// `registry` with every [`is_fenced`] tool's result fenced; the same names
/// and schemas. A schema with no function name cannot be dispatched by name
/// and is warned about and left out, as [`super::live_state::logged_into`]
/// does.
/// Test: `super::tests::tool_fence_tests::the_registry_fences_outside_tools_only`,
/// `super::tests::tool_fence_tests::an_ask_shows_the_model_an_outside_result_inside_the_fence`,
/// `super::tests::tool_fence_engine_tests::each_outside_source_reaches_the_model_inside_the_fence`,
/// `super::tests::tool_fence_engine_tests::an_instruction_in_a_slack_result_sends_nothing_without_approval`.
pub fn fenced(registry: ToolRegistry) -> ToolRegistry {
    let inner = Arc::new(registry);
    let mut out = ToolRegistry::new();
    for schema in inner.schemas() {
        let Some(name) = schema["function"]["name"].as_str().map(str::to_string) else {
            tracing::warn!(%schema, "ask: a tool schema has no function name; not registered");
            continue;
        };
        out.register(Arc::new(FencedTool {
            fence: is_fenced(&name),
            name,
            schema,
            inner: Arc::clone(&inner),
        }));
    }
    out
}
