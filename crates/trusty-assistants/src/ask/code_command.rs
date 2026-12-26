//! Direct coding requests use the same scoped, logged tools as model turns.
//! Neither command can approve or dispatch work. Only the current question
//! is parsed, never earlier turns, documents or tool results.
//! #14110: [`clock_offset`] answers one more closed form without the model.
use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::live_state::{self, ToolCalls};
use super::tools::handoff_status_tool::HANDOFF_STATUS_TOOL_NAME;
use super::{
    AskEngine, AskKind, AskOrigin, PROPOSE_HANDOFF_TOOL_NAME, TurnRecord, owner_turns, tool_fence,
};

// #14110: "N minutes before or after a time", with its day.
pub(super) mod clock_offset;

/// The early return of `AskEngine::run_turns` for a message answered without
/// the model: the answer and its turn.
///
/// Why: #12453 — moved out of `ask/mod.rs` for the 500-SLOC cap.
/// What: #14110 [`clock_offset::reply`] first, over the replayed `window`;
/// then [`answer`]. `None` when neither takes the question, so the model
/// runs; otherwise the reply with a turn that read nothing before the model
/// and records `calls` as they stand.
/// Test: `super::tests::tools_tests::code_command_proposes_once_and_status_only_reads`,
/// `super::tests::clock_offset_tests::before_midnight_is_answered_without_the_model`.
pub(super) async fn turn(
    engine: &AskEngine,
    question: &str,
    window: &[TurnRecord],
    registry: &ToolRegistry,
    calls: &ToolCalls,
    slack_offered: bool,
) -> Option<(String, live_state::Turn)> {
    // See #12453
    let reply = match clock_offset::reply(engine, question, window) {
        Some(reply) => reply,
        None => answer(question, engine.origin, engine.kind, registry).await?,
    };
    let turn = live_state::Turn {
        engine_read: None,
        calls: calls.snapshot(),
        slack_offered,
        file: None, // #14330: no model ran.
    };
    Some((reply, turn))
}

/// The reply to a `/code <task>` or `/code-status <key>` question.
///
/// Why: #12453 — the owner ruled that every assistant reaches Trusty Code for
/// coding tasks, through the same scoped and logged tools a model turn uses,
/// so the command proposes or reads and never approves or dispatches.
/// #14124: except `architect`, which is relay-only; the engine refuses it
/// before this runs.
/// What: `None` for any other question. For an origin other than the owner's
/// two channels, a non-`Ask` kind, or a registry without the tool, a refusal.
/// Otherwise `/code` calls `propose_handoff` with target `tc` and replies
/// with the approve command; `/code-status` calls the read-only status tool.
/// A refused proposal names its reason; no model request is made.
/// Test: `super::tests::tools_tests::code_command_proposes_once_and_status_only_reads`,
/// `super::tests::tools_tests::code_command_refuses_indirect_or_unverified_turns`,
/// `super::tests::tools_tests::code_command_names_a_project_dir_that_is_not_isolated`.
pub(super) async fn answer(
    question: &str,
    origin: Option<AskOrigin>,
    kind: AskKind,
    registry: &ToolRegistry,
) -> Option<String> {
    let text = owner_turns::owner_question(question).trim();
    let (command, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let arg = arg.trim();
    let (name, args) = match command {
        "/code" => (PROPOSE_HANDOFF_TOOL_NAME, json!({"target":"tc","task":arg})),
        "/code-status" => (HANDOFF_STATUS_TOOL_NAME, json!({"key":arg})),
        _ => return None,
    };
    if !AskOrigin::is_owner_channel(origin)
        || kind != AskKind::Ask
        || registry.schema_for(name).is_none()
    {
        return Some("Open a verified owner chat to use Trusty Code.".into());
    }
    if arg.is_empty() || (command == "/code-status" && arg.contains(char::is_whitespace)) {
        return Some(
            "Use `/code <task>` to propose work or `/code-status <key>` to check it.".into(),
        );
    }
    let result = registry.dispatch(name, args).await;
    let ToolResult::Success { text, .. } = result else {
        return Some(match result {
            ToolResult::Error { message, .. } if message.contains("no project_dir") => {
                "This assistant needs a coding workspace before it can propose a task.".into()
            }
            // See #12453: the approvals ledger's own reason, without the tool prefix.
            ToolResult::Error { message, .. } if message.contains("cannot hand work off") => {
                let prefix = format!("{PROPOSE_HANDOFF_TOOL_NAME}: ");
                let reason = message.strip_prefix(&prefix).unwrap_or(&message);
                format!("Nothing was proposed. {reason}")
            }
            _ => {
                "I couldn't confirm that request. Check the handoff records before retrying.".into()
            }
        });
    };
    let body: Value = serde_json::from_str(tool_fence::fenced_body(&text)).unwrap_or_default();
    Some(if command == "/code-status" {
        match body["state"].as_str() {
            Some("proposed") => "This proposal is awaiting your approval.".into(),
            Some("finished") => "The handoff finished.".into(),
            Some("unknown") => "I couldn't verify that key for this assistant.".into(),
            Some(state) => format!("Handoff status is {state}."),
            _ => "I couldn't confirm the handoff status.".into(),
        }
    } else if let (Some("pending_approval"), Some("tc"), Some(review), Some(key)) = (
        body["status"].as_str(),
        body["target"].as_str(),
        body["approve_command"].as_str(),
        body["key"].as_str(),
    ) {
        format!(
            "I prepared a Trusty Code task for your approval. Work hasn't started.\n\nReview with `{review}`. Add `--yes` to approve. Use `/code-status {key}` to check progress."
        )
    } else {
        "I couldn't confirm a new proposal. Check the handoff records before retrying.".into()
    })
}
