//! Direct coding requests use the same scoped, logged tools as model turns.
//! Neither command can approve or dispatch work. Only the current question
//! is parsed, never earlier turns, documents or tool results.
use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::tools::handoff_status_tool::HANDOFF_STATUS_TOOL_NAME;
use super::{AskKind, AskOrigin, PROPOSE_HANDOFF_TOOL_NAME, owner_turns, tool_fence};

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
