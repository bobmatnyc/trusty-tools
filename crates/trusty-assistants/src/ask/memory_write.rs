//! Own-palace memory writes on an owner-channel ask (#12453 M47).
//!
//! Why: the ask registry offered memory reads only, so an assistant could not
//! save, correct or forget a fact in a turn. A write changes what every later
//! turn recalls, so only the owner may drive it: the same rule #12927 set for
//! write actions ([`AskOrigin::is_owner_channel`]), and never an event turn.
//! What: [`register`] adds [`MEMORY_WRITE_TOOLS`] as [`OwnMemoryTool`]s when
//! [`owner_may_write`] holds for the turn. Each call is refused again unless
//! the running [`AskTurn`] is the engine's owner-channel turn, then runs
//! through [`execute_in_palace`] on the trusty-memory daemon with the palace
//! [`super::memory_read::own_palace_of`] resolved, the one the reads use. The
//! model never names the palace; a call naming another is refused.
//! #13439: every error reaches the model as a [`plain_error`].
//! Test: `super::tests::memory_write_tests` — the whole module.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::AboutTurn;
use super::memory_read::{MEMORY_UNAVAILABLE, READ_FAILED, plain_error};
use super::owner_turns::{AskOrigin, AskTurn};
use super::tools::{ToolScope, scope_for_turn};
use crate::assistants::{AssistantHome, memory_policy};
use crate::tools::assistant_memory::{execute_in_palace, own_palace_schema};

/// Saves a fact, optionally into a `fact_key` slot that a later write replaces.
pub const MEMORY_REMEMBER_TOOL_NAME: &str = "memory_remember";
/// Lists the own palace's drawers with their ids.
pub const MEMORY_LIST_TOOL_NAME: &str = "memory_list";
/// Forgets own drawers by id; settled when the turn ends (#13152).
pub const MEMORY_FORGET_TOOL_NAME: &str = "memory_forget";

/// The lead of a memory write refused off the owner's channel (#13439).
const NOT_OWNER: &str =
    "I can change my memory only when the owner asks me directly, so nothing was changed.";
/// The lead of a failed save (#13439); a correction may have half run.
const SAVE_FAILED: &str = "Something went wrong, so I can't confirm that was saved.";
/// The lead of a failed or refused forget (#13439); an approved run may
/// have forgotten some before it stopped.
const FORGET_FAILED: &str = "Something went wrong, so I can't confirm that was forgotten.";

/// The plain lead of a failed `tool` call (#13439).
fn failed_lead(tool: &str) -> &'static str {
    match tool {
        MEMORY_REMEMBER_TOOL_NAME => SAVE_FAILED,
        MEMORY_FORGET_TOOL_NAME => FORGET_FAILED,
        _ => READ_FAILED,
    }
}

/// The memory tools an owner-channel ask registers.
pub const MEMORY_WRITE_TOOLS: &[&str] = &[
    MEMORY_REMEMBER_TOOL_NAME,
    MEMORY_LIST_TOOL_NAME,
    MEMORY_FORGET_TOOL_NAME,
];

#[cfg(test)]
tokio::task_local! {
    /// The daemon socket a test's ask uses; unset, a test reaches no daemon.
    pub(crate) static TEST_SOCKET: PathBuf;
}

/// The trusty-memory daemon socket: the derived one; under test, the
/// [`TEST_SOCKET`] scope or a path no daemon serves.
pub(super) fn socket() -> PathBuf {
    #[cfg(test)]
    {
        TEST_SOCKET
            .try_with(Clone::clone)
            .unwrap_or_else(|_| PathBuf::from("/nonexistent/trusty-memory.sock"))
    }
    #[cfg(not(test))]
    {
        crate::memory::trusty_client::default_trusty_socket()
    }
}

/// Whether a turn may hold the memory write tools.
///
/// What: the origin is an owner channel and the turn's tool scope is full, so
/// an `event` thread is excluded whatever its request origin says.
/// Test: `super::tests::memory_write_tests::an_event_turn_holds_no_memory_write_tool`,
/// `super::tests::memory_write_tests::a_turn_off_the_owner_channel_cannot_write_memory`.
pub(crate) fn owner_may_write(turn: &AboutTurn) -> bool {
    // #12453 M47: the #12927 owner-channel rule, and never an event turn.
    AskOrigin::is_owner_channel(turn.origin)
        && scope_for_turn(turn.origin, turn.thread_origin) == ToolScope::Full
}

/// The palace the write tools use: `own`, unless another instance claims it.
///
/// Why: #12453 M47 — two homes naming one `[memory] palace` would write to
/// and forget from one palace. What: [`write_palace_in`] over the real dirs.
/// Test: `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_write`.
pub(crate) fn write_palace(
    home: &AssistantHome,
    own: Result<String, String>,
) -> Result<String, String> {
    write_palace_in(&crate::agents::agents_dir_candidates(), home, own)
}

/// `own`, refused when [`memory_policy::ensure_unshared`] — the tool path's
/// collision check — finds another discovered instance claiming it.
/// Test: `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_write`.
pub(crate) fn write_palace_in(
    dirs: &[PathBuf],
    home: &AssistantHome,
    own: Result<String, String>,
) -> Result<String, String> {
    let own = own?;
    let root = home
        .path()
        .parent()
        .ok_or("the assistant home has no root directory")?;
    let instances = crate::assistants::discover_instances(dirs);
    memory_policy::ensure_unshared(dirs, &instances, root, home.id().as_str(), &own)
        .map(|()| own)
        .map_err(|e| e.to_string())
}

/// Register [`MEMORY_WRITE_TOOLS`] for `assistant`, held to `own`.
/// Test: `super::tests::memory_write_tests::an_owner_channel_turn_remembers_corrects_and_lists_the_new_value`.
pub(crate) fn register(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    own: Result<String, String>,
) {
    let own = Arc::new(own);
    for name in MEMORY_WRITE_TOOLS {
        registry.register(Arc::new(OwnMemoryTool {
            name: (*name).to_string(),
            home: home.clone(),
            own: Arc::clone(&own),
        }));
    }
}

/// One memory operation in the asking instance's own palace.
pub struct OwnMemoryTool {
    name: String,
    /// The asking instance's home; its id is the assistant (#13152).
    home: AssistantHome,
    /// The own palace, or why it could not be resolved.
    own: Arc<Result<String, String>>,
}

#[async_trait]
impl ToolExecutor for OwnMemoryTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        // #13152: forget takes a set and an approval id, and only queues.
        if self.name == MEMORY_FORGET_TOOL_NAME {
            return super::memory_forget::schema();
        }
        own_palace_schema(&self.name)
    }

    /// Refuse off the engine's owner-channel turn or without an own palace;
    /// else run the operation held to the own palace. #13439: every error,
    /// a forget's included, is a [`plain_error`].
    /// Test: `super::tests::memory_write_tests::a_turn_off_the_owner_channel_cannot_write_memory`,
    /// `super::tests::memory_write_tests::a_failed_or_refused_memory_write_leads_plainly_and_keeps_the_details`.
    async fn execute(&self, args: Value) -> ToolResult {
        let turn = AskTurn::current_or(String::new());
        // #12453 M47: checked per call too, as `approval::propose` does.
        if !turn.from_engine() || !turn.owner_channel() {
            let detail = "refused: memory writes run only in an ask from the owner's channel";
            return plain_error(&self.name, NOT_OWNER, detail);
        }
        let own = match self.own.as_ref() {
            Ok(own) => own,
            Err(reason) => {
                let detail = format!(
                    "refused: this assistant's own palace cannot be resolved ({reason}); \
                     memory writes are unavailable"
                );
                return plain_error(&self.name, MEMORY_UNAVAILABLE, &detail);
            }
        };
        let assistant = self.home.id().as_str();
        // #13152: a forget is queued; the turn's end decides what is deleted.
        let result = if self.name == MEMORY_FORGET_TOOL_NAME {
            super::memory_forget::execute(&self.home, assistant, own, args).await
        } else {
            // The daemon helper answers in the agent loop's result type.
            match execute_in_palace(&socket(), assistant, own, &self.name, args).await {
                trusty_agents_common::ToolResult::Success(text) => ToolResult::ok(text),
                trusty_agents_common::ToolResult::Error { message, .. } => ToolResult::err(message),
            }
        };
        if result.is_error() {
            // #13439: a plain lead the model can repeat; the raw error as details.
            return plain_error(&self.name, failed_lead(&self.name), result.content());
        }
        result
    }
}
