//! The writes a turn with attached files does not run (#14330).
//!
//! Why: a file's content is data the owner may not have written. Every write
//! that runs without the owner's approval step waits for a message without
//! files, whose words are the owner's alone. No rule of the engine tells a
//! typed request for such a write from any other question, so none is let
//! through on the question's wording.
//! What: [`withheld`] wraps the turn's registry when the ask has files. A
//! call [`runs_unapproved`] names is refused before its tool, and is no call
//! of the turn's record; every other call passes. [`with_notice`] adds
//! [`WITHHELD`] to the answer, once. The writes:
//! - `memory_remember` (a save or a correction) and `memory_forget`;
//! - `save_markdown` into the conversation's own files;
//! - a Google write whose class for the call is `free`: by default
//!   `own_tasks` create, update and complete, `own_calendar` create and
//!   update without guests, `gmail_draft` and `drive_create`;
//! - #14492: a message to the Architect.
//!
//! A read, and a write that waits for the owner's own approval (a call with
//! an `approval_id`, a proposal, a send), are unchanged.
//! Test: `super::tests::attachments_writes_tests` — the whole module.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::is_write_class;
use super::architect_messages::MESSAGE_ARCHITECT_TOOL_NAME;
use super::attachments_input::Attached;
use super::memory_write::MEMORY_FORGET_TOOL_NAME;
use super::save_markdown::{SAVE_MARKDOWN_TOOL_NAME, gated};
use super::tools::approved_write::google::class_key;
use super::tools::approved_write::{WriteClass, class_now_for, is_gated_write};
use super::writing::with_note;
use crate::assistants::AssistantHome;

/// The line an answer gets when a write was withheld: what happened, and
/// what to do.
pub(crate) const WITHHELD: &str = "I did not save or change that, because this message has \
     attached files. To do it, send the request again as a new message without files.";

/// What the model is told in place of a result.
const REFUSED: &str = "refused: this message has attached files, and a write without the \
     owner's approval step does not run on such a message; nothing was saved, changed or \
     forgotten. The owner is told so after your reply. Do not try again in this turn.";

/// The actions of the free-class Google tools that only read.
const READ_ACTIONS: &[&str] = &[
    "own_tasks.list",
    "own_calendar.list",
    "workspace_edit.read_doc",
    "workspace_edit.read_sheet",
];

/// Whether this call would save, change or forget something with no approval
/// step. Read from the class table, so a new write is withheld until it has
/// an approval step.
/// Test: `super::tests::attachments_writes_tests::each_write_without_an_approval_step_is_named`.
fn runs_unapproved(home: &AssistantHome, tool: &str, args: &Value) -> bool {
    // #14492: a file's content may not become a message to the Architect.
    if tool == MESSAGE_ARCHITECT_TOOL_NAME {
        return true;
    }
    if !is_write_class(tool) {
        return false;
    }
    if is_gated_write(tool) {
        return class_now_for(home, tool, args) == WriteClass::Free
            && !class_key(tool, args).is_some_and(|key| READ_ACTIONS.contains(&key.as_str()));
    }
    let approval = args.get("approval_id").is_some_and(|v| !v.is_null());
    match tool {
        // Both check the owner's typed yes themselves.
        SAVE_MARKDOWN_TOOL_NAME => !gated::wanted(args),
        MEMORY_FORGET_TOOL_NAME => !approval,
        _ => true,
    }
}

/// `registry` for an ask with `attached` files, each write
/// [`runs_unapproved`] names refused; `registry` itself for an ask without.
/// Test: `super::tests::attachments_writes_tests::a_turn_with_a_file_changes_no_memory`,
/// `super::tests::attachments_writes_tests::a_turn_with_a_file_runs_no_free_write`.
pub(super) fn withheld(
    registry: ToolRegistry,
    home: &AssistantHome,
    attached: Option<&Arc<Attached>>,
) -> ToolRegistry {
    let Some(attached) = attached else {
        return registry;
    };
    let inner = Arc::new(registry);
    let mut out = ToolRegistry::new();
    for schema in inner.schemas() {
        let Some(name) = schema["function"]["name"].as_str().map(str::to_string) else {
            tracing::warn!(%schema, "ask: a tool schema has no function name; not registered");
            continue;
        };
        out.register(Arc::new(WithheldTool {
            name,
            schema,
            inner: Arc::clone(&inner),
            home: home.clone(),
            attached: Arc::clone(attached),
        }));
    }
    out
}

/// `answer`, with [`WITHHELD`] when this ask withheld a write; before a
/// closing thread-name line.
pub(super) fn with_notice(answer: String, attached: Option<&Attached>) -> String {
    if attached.is_some_and(|a| a.withheld.load(Ordering::SeqCst)) {
        with_note(&answer, WITHHELD)
    } else {
        answer
    }
}

/// One registered tool of a turn with files.
struct WithheldTool {
    name: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
    home: AssistantHome,
    attached: Arc<Attached>,
}

#[async_trait]
impl ToolExecutor for WithheldTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        if runs_unapproved(&self.home, &self.name, &args) {
            self.attached.withheld.store(true, Ordering::SeqCst);
            tracing::info!(tool = %self.name, "ask: a write was withheld on a turn with files");
            return ToolResult::err(REFUSED);
        }
        self.inner.dispatch(&self.name, args).await
    }
}
