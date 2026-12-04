//! `propose_handoff`: the ask path's one handoff tool (#12453, M10).
//!
//! Why: an assistant does no coding itself. It may suggest handing a task to
//! trusty-code (`tc`) or trusty-mpm (`tm`), but only the owner may start the
//! work, so this tool records a pending proposal and never dispatches.
//! What: [`ProposeHandoffTool`] takes `{task, target?, key?}` (`target`
//! defaults to `tc`) and calls [`crate::handoff::approvals::propose`]. It
//! returns the key and the `ta approve <instance> <key>` line the owner runs
//! to review it; `--yes` on that line dispatches it.
//! It refuses when the instance has no `project_dir`. It never calls
//! [`crate::handoff::handoff`] and never touches the handoff ledger.
//! Test: `super::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`,
//! `super::tests::tools_tests::propose_handoff_refuses_an_unset_project_dir`.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use crate::assistants::AssistantHome;
use crate::handoff::Target;
use crate::handoff::approvals::propose;

/// The tool's registered name.
pub const PROPOSE_HANDOFF_TOOL_NAME: &str = "propose_handoff";

/// Proposes a handoff for one instance; the owner approves it out of band.
/// Test: `super::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`.
pub struct ProposeHandoffTool {
    home: AssistantHome,
}

impl ProposeHandoffTool {
    /// A tool for `home`. Touches no filesystem.
    pub fn new(home: AssistantHome) -> Self {
        Self { home }
    }
}

#[async_trait]
impl ToolExecutor for ProposeHandoffTool {
    fn name(&self) -> &str {
        PROPOSE_HANDOFF_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": PROPOSE_HANDOFF_TOOL_NAME,
                "description": "Propose handing a coding task to trusty-code (tc, the default) \
                                or trusty-mpm (tm). This only records a pending proposal; \
                                nothing is handed off until the owner runs `ta approve … --yes`. \
                                Tell the owner the returned approve command.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "The task, in full." },
                        "target": {
                            "type": "string",
                            "enum": ["tc", "tm"],
                            "description": "Where the task would go (default tc)."
                        },
                        "key": {
                            "type": "string",
                            "description": "Optional idempotency key; omitted, one is minted."
                        }
                    },
                    "required": ["task"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let task = args.get("task").and_then(Value::as_str).unwrap_or_default();
        let target = match args.get("target").and_then(Value::as_str) {
            None => Target::Tc,
            Some(raw) => match Target::parse(raw) {
                Ok(target) => target,
                Err(e) => return ToolResult::err(format!("{PROPOSE_HANDOFF_TOOL_NAME}: {e}")),
            },
        };
        let key = args.get("key").and_then(Value::as_str);
        match propose(&self.home, target, key, task).await {
            Ok(report) => {
                let instance = self.home.id();
                let approve = format!("ta approve {instance} {}", report.key);
                ToolResult::ok(
                    json!({
                        "status": "pending_approval",
                        "key": report.key,
                        "target": report.target.as_str(),
                        "project_dir": report.project_dir.display().to_string(),
                        "approve_command": approve,
                        "note": format!(
                            "Nothing was handed off. The owner reviews it with `{approve}`, \
                             then dispatches it with `{approve} --yes`."
                        ),
                    })
                    .to_string(),
                )
            }
            Err(e) => ToolResult::err(format!("{PROPOSE_HANDOFF_TOOL_NAME}: {e}")),
        }
    }
}
