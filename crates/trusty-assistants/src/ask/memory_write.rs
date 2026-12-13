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
/// The lead of a save refused before any write ran (#13439 review).
const SAVE_REFUSED: &str = "I couldn't save that as asked, so nothing was saved.";
/// The lead of a save whose outcome is not known (#13439).
const SAVE_FAILED: &str = "Something went wrong, so I can't confirm that was saved.";
/// The lead of a forget refused before any delete ran (#13439 review).
const FORGET_REFUSED: &str = "I couldn't forget that as asked, so nothing was forgotten.";
/// The lead of an approved forget that removed some, then stopped (#13439 review).
const FORGET_PARTWAY: &str =
    "I forgot some of it, then something went wrong, so not all of it is forgotten.";
/// The lead of a forget whose outcome is not known (#13439).
const FORGET_FAILED: &str = "Something went wrong, so I can't confirm that was forgotten.";

/// How far a failed memory call got; it picks the plain lead (#13439 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reached {
    /// Refused before any write or delete ran.
    NotRun,
    /// A forget that removed some memories, then stopped.
    Partway,
    /// Not known: the call may have run.
    Unknown,
}

/// The plain lead of a failed `tool` call that got as far as `reached`.
/// Test: `super::tests::memory_write_tests::a_save_refused_before_any_write_says_nothing_was_saved`,
/// `super::tests::memory_forget_tests::an_approved_forget_that_stops_partway_says_some_was_forgotten`.
fn failed_lead(tool: &str, reached: Reached) -> &'static str {
    match (tool, reached) {
        (MEMORY_REMEMBER_TOOL_NAME, Reached::NotRun) => SAVE_REFUSED,
        (MEMORY_REMEMBER_TOOL_NAME, _) => SAVE_FAILED,
        (MEMORY_FORGET_TOOL_NAME, Reached::NotRun) => FORGET_REFUSED,
        (MEMORY_FORGET_TOOL_NAME, Reached::Partway) => FORGET_PARTWAY,
        (MEMORY_FORGET_TOOL_NAME, Reached::Unknown) => FORGET_FAILED,
        _ => READ_FAILED,
    }
}

/// How far a failed save got, from its error `message`.
///
/// Why: #13439 review — [`execute_in_palace`] answers a string, with no
/// variant for "refused before the call". Its pre-call refusals start
/// `refused:` and say "nothing was saved"; any other error may have run.
/// Test: `super::tests::memory_write_tests::a_save_refused_before_any_write_says_nothing_was_saved`,
/// `super::tests::memory_write_tests::a_save_with_an_unknown_outcome_still_cannot_confirm`.
fn save_reached(message: &str) -> Reached {
    if message.starts_with("refused:") && message.contains("nothing was saved") {
        Reached::NotRun
    } else {
        Reached::Unknown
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
    /// a forget's included, is a [`plain_error`] whose lead follows how far
    /// the call got ([`Reached`]).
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
        let (reached, detail) = if self.name == MEMORY_FORGET_TOOL_NAME {
            match super::memory_forget::execute(&self.home, assistant, own, args).await {
                Ok(result) => return result,
                Err(failed) => failed,
            }
        } else {
            // The daemon helper answers in the agent loop's result type.
            match execute_in_palace(&socket(), assistant, own, &self.name, args).await {
                trusty_agents_common::ToolResult::Success(text) => return ToolResult::ok(text),
                trusty_agents_common::ToolResult::Error { message, .. } => {
                    (save_reached(&message), message)
                }
            }
        };
        // #13439: a plain lead that follows the outcome; the raw error as details.
        plain_error(&self.name, failed_lead(&self.name, reached), &detail)
    }
}
