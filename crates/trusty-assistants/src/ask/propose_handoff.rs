//! `propose_handoff`: the ask path's one handoff tool (#12453, M10).
//!
//! Why: an assistant does no coding itself. It may suggest handing a task to
//! trusty-code (`tc`) or trusty-mpm (`tm`), but only the owner may start the
//! work, so this tool records a pending proposal and never dispatches.
//! What: [`ProposeHandoffTool`] takes `{task, target?, key?}` (`target`
//! defaults to `tc`) and calls [`crate::handoff::approvals::propose`]. It
//! returns the key and the `ta approve <instance> <key>` line the owner runs
//! to review it; `--yes` on that line dispatches it.
//! A tm or tc proposal is refused when the instance has no `project_dir`;
//! #12453 M22: an `architect` proposal needs none, and the Architect routes it
//! to trusty-code or a PM. The same key again records nothing new and says
//! so. It never calls [`crate::handoff::handoff`] and never touches the
//! handoff ledger. #12832: its description and result tell the model to say
//! the request is proposed and awaiting approval, never "handed off".
//! #12975: an approved-action run is refused and records nothing.
//! Test: `super::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`,
//! `super::tests::tools_tests::propose_handoff_refuses_an_approved_run`,
//! `super::tests::tools_tests::propose_handoff_refuses_an_unset_project_dir`,
//! `super::tests::tools_tests::propose_handoff_to_the_architect_needs_no_project_dir`.

use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::approval::{ApprovalError, AskTurn};
use crate::assistants::AssistantHome;
use crate::handoff::Target;
use crate::handoff::approvals::propose;

/// The tool's registered name.
pub const PROPOSE_HANDOFF_TOOL_NAME: &str = "propose_handoff";

/// Proposes a handoff for one instance; the owner approves it out of band.
/// Test: `super::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`.
pub struct ProposeHandoffTool {
    home: AssistantHome,
    // See #12453: the user home the project check compares against.
    user_home: Option<PathBuf>,
}

impl ProposeHandoffTool {
    /// A tool for `home`, checking project dirs against `user_home`
    /// (#12453: [`crate::handoff::isolation::user_home`] in production).
    /// Touches no filesystem.
    pub fn new(home: AssistantHome, user_home: Option<PathBuf>) -> Self {
        Self { home, user_home }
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
                "description": "Propose handing a coding task to the Architect (architect), \
                                which routes it to trusty-code or a PM, or straight to \
                                trusty-code (tc, the default) or trusty-mpm (tm). This only \
                                records a pending proposal; nothing is handed off until the \
                                owner runs `ta approve … --yes`. Tell the user the request \
                                is proposed and awaiting approval, give the approve \
                                command, and say you did not do the work.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "The task, in full." },
                        "target": {
                            "type": "string",
                            "enum": ["architect", "tc", "tm"],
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

    /// Why: #12975 — an approved-action run must propose nothing, in the
    /// handoff store as in the approval store.
    /// What: a turn marked [`AskTurn::for_approved_run`] is refused with
    /// [`ApprovalError::ApprovedRun`]'s reason before the store is opened;
    /// any other turn, or a call outside a turn, proposes as before.
    /// Test: `super::tests::tools_tests::propose_handoff_refuses_an_approved_run`,
    /// `super::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`.
    async fn execute(&self, args: Value) -> ToolResult {
        // #12975: an approved-action run never records a new proposal.
        if AskTurn::current_or(String::new()).approved_run() {
            let reason = ApprovalError::ApprovedRun;
            return ToolResult::err(format!("{PROPOSE_HANDOFF_TOOL_NAME}: {reason}"));
        }
        let task = args.get("task").and_then(Value::as_str).unwrap_or_default();
        let target = match args.get("target").and_then(Value::as_str) {
            None => Target::Tc,
            Some(raw) => match Target::parse(raw) {
                Ok(target) => target,
                Err(e) => return ToolResult::err(format!("{PROPOSE_HANDOFF_TOOL_NAME}: {e}")),
            },
        };
        let key = args.get("key").and_then(Value::as_str);
        // See #12453: the stored user home, never `$HOME` at call time.
        match propose(&self.home, self.user_home.as_deref(), target, key, task).await {
            Ok(report) => {
                let instance = self.home.id();
                let approve = format!("ta approve {instance} {}", report.key);
                // #12453 M22: a repeated key records and sends nothing new.
                let (status, first) = if report.created {
                    ("pending_approval", "Nothing was handed off yet.")
                } else {
                    (
                        "already_proposed",
                        "This key was already proposed; nothing new was recorded or sent.",
                    )
                };
                ToolResult::ok(
                    json!({
                        "status": status,
                        "key": report.key,
                        "target": report.target.as_str(),
                        "project_dir": report.project_dir.map(|d| d.display().to_string()),
                        "approve_command": approve,
                        "note": format!(
                            "{first} The owner reviews it with `{approve}`, then sends it \
                             with `{approve} --yes`. Tell the user the request is \
                             proposed and awaiting approval, give `{approve}`, and say \
                             you did not do the work yourself."
                        ),
                    })
                    .to_string(),
                )
            }
            Err(e) => ToolResult::err(format!("{PROPOSE_HANDOFF_TOOL_NAME}: {e}")),
        }
    }
}
