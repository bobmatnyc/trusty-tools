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
//! #14446: a result over [`MAX_TOOL_RESULT_BYTES`] is cut here, the one place
//! every tool result of an ask passes. A cut result is always fenced and ends
//! with a line naming the fence's tag, which no result text can write bare.
//! Test: `super::tests::tool_fence_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::ABOUT_ME_TOOL_NAME;
use super::mail::SEND_EMAIL_TOOL_NAME;
use super::propose_handoff::PROPOSE_HANDOFF_TOOL_NAME;
use super::read_saved::{MAX_READ_BYTES, READ_SAVED_MARKDOWN_TOOL_NAME, cut};
use super::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use super::service_directory::SERVICE_DIRECTORY_TOOL_NAME;
use crate::untrusted::TOOL_RESULT_FENCE;

/// The most bytes of one tool result the model is sent (#14446): about 18,000 tokens of English prose, so four fit the smallest window an ask assumes (128,000) beside a 30,000-token prompt.
/// Base64, dense JSON and CJK text take more tokens. The limit is per result: nothing limits the sum of parallel calls.
/// Test: `super::tests::tool_fence_tests::a_result_at_the_limit_is_unchanged_and_one_byte_more_is_cut`.
pub const MAX_TOOL_RESULT_BYTES: usize = 72 * 1024;

// #14446: a whole saved file with its frame must fit, or a revision loses text.
const _: () = assert!(MAX_TOOL_RESULT_BYTES >= MAX_READ_BYTES + 4 * 1024);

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

/// Everything [`UntrustedFence::wrap_exact`](crate::untrusted::UntrustedFence::wrap_exact)
/// writes before the text of a [`TOOL_RESULT_FENCE`].
fn fence_head() -> String {
    let fence = &TOOL_RESULT_FENCE;
    format!("{}\n\n{}\n", fence.preamble(), fence.open())
}

/// The text inside a [`TOOL_RESULT_FENCE`] that [`fence_result`] made, or
/// `text` unchanged when it is not one.
///
/// Why: #13322 — the engine's own reads (the source lookup) classify the
/// result's lines; the model still sees the fenced text.
/// Test: `super::tests::tool_fence_tests::the_body_of_a_fenced_result_is_the_original_text`.
pub fn fenced_body(text: &str) -> &str {
    let tail = format!("\n{}", TOOL_RESULT_FENCE.close());
    text.strip_prefix(fence_head().as_str())
        .and_then(|rest| rest.strip_suffix(tail.as_str()))
        .unwrap_or(text)
}

/// `text`, the result of tool `name`, as the model is sent it.
///
/// Why: #14446 — one 5 MB result ended the turn; the owner and the model must
/// both learn that text is missing.
/// What: fenced when [`is_fenced`]. A text over [`MAX_TOOL_RESULT_BYTES`],
/// counted after the fence's escaping, keeps its first bytes, is fenced
/// whatever the tool, ends with the cut line inside the fence, and logs one
/// warning with the tool's name and both sizes, no argument and no text. Both
/// sizes count the escaped text, so kept is never more than original.
/// Test: `super::tests::tool_fence_tests::an_oversized_result_is_cut_and_says_so`,
/// `super::tests::tool_fence_tests::result_text_cannot_imitate_the_cut_line`,
/// `super::tests::tool_fence_tests::a_cut_is_logged_once_without_text`.
fn shown(name: &str, text: &str) -> String {
    if !is_fenced(name) && text.len() <= MAX_TOOL_RESULT_BYTES {
        return text.to_string();
    }
    let fenced = TOOL_RESULT_FENCE.wrap_exact(text);
    let body = fenced_body(&fenced);
    if body.len() <= MAX_TOOL_RESULT_BYTES {
        return fenced;
    }
    let kept = cut(body, MAX_TOOL_RESULT_BYTES);
    let (original_bytes, kept_bytes) = (body.len(), kept.len());
    tracing::warn!(tool = %name, original_bytes, kept_bytes, "ask: tool result cut");
    format!(
        "{}{kept}\n<outside_tool_result_cut tool=\"{name}\" original_bytes=\"{original_bytes}\" \
         kept_bytes=\"{kept_bytes}\"/> The result was cut here; the rest is not shown. Ask for \
         less, or say that you read only a part.\n{}",
        fence_head(),
        TOOL_RESULT_FENCE.close(),
    )
}

/// `result` of tool `name` with its text as [`shown`]; telemetry and
/// `recoverable` kept.
/// Test: `super::tests::tool_fence_tests::a_closing_marker_in_a_result_cannot_close_the_fence`,
/// `super::tests::tool_fence_tests::an_error_result_is_fenced_and_stays_recoverable`.
pub fn fence_result(name: &str, result: ToolResult) -> ToolResult {
    match result {
        ToolResult::Success { text, telemetry } => ToolResult::Success {
            text: shown(name, &text),
            telemetry,
        },
        ToolResult::Error {
            message,
            recoverable,
        } => ToolResult::Error {
            message: shown(name, &message),
            recoverable,
        },
    }
}

/// One registered tool whose result passes [`fence_result`].
struct FencedTool {
    name: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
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
        fence_result(&self.name, result)
    }
}

/// `registry` with every [`is_fenced`] tool's result fenced and every
/// oversized result cut ([`shown`]); the same names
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
            name,
            schema,
            inner: Arc::clone(&inner),
        }));
    }
    out
}
