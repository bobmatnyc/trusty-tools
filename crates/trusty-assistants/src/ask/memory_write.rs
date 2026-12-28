//! Own-palace memory writes on an owner-channel ask (#12453 M47).
//!
//! Why: the ask registry offered memory reads only, so an assistant could not
//! save, correct or forget a fact in a turn. A write changes what every later
//! turn recalls, so only the owner may drive it: the same rule #12927 set for
//! write actions ([`AskOrigin::is_owner_channel`]), and never an event turn.
//! What: [`register`] adds [`MEMORY_WRITE_TOOLS`] as [`OwnMemoryTool`]s when
//! [`owner_may_write`] holds for the turn; a digest turn gets `memory_list`
//! alone ([`tools_for`], #13539). Each call is refused again unless
//! the running [`AskTurn`] is the engine's owner-channel turn, then runs
//! through [`try_in_palace`] on the trusty-memory daemon with the palace
//! [`super::memory_read::own_palace_of`] resolved, the one the reads use. The
//! model never names the palace; a call naming another is refused.
//! #13600: [`LABELS`] never leave this module, and a forget only asks
//! ([`super::memory_change`]).
//! #13439: every error reaches the model as a [`plain_error`].
//! Test: `super::tests::memory_write_tests` — the whole module.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::AboutTurn;
use super::config::AskKind;
use super::memory_read::{MEMORY_UNAVAILABLE, READ_FAILED, plain_error};
use super::owner_turns::{AskOrigin, AskTurn};
use super::tools::{ToolScope, scope_for_turn};
use crate::assistants::{AssistantHome, memory_policy};
use crate::tools::assistant_memory::{own_palace_schema, try_in_palace};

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
/// The reply to an approved forget that removed some, then stopped (#13439 review).
// #13439: the last removal may have run unaudited, so claim neither way.
pub(super) const FORGET_PARTWAY: &str =
    "I forgot some of it, then something went wrong, so I can't confirm the rest was forgotten.";
/// The reply to an approved forget whose outcome is not known (#13439).
pub(super) const FORGET_FAILED: &str =
    "Something went wrong, so I can't confirm that was forgotten.";

/// How far a failed memory call got; it picks the plain lead (#13439 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// Refused before any write ran.
    NotRun,
    /// Not known: the call may have run.
    Unknown,
}

/// The plain lead of a failed `tool` call that got as far as `reached`.
/// Test: `super::tests::memory_write_tests::a_save_refused_before_any_write_says_nothing_was_saved`,
/// `super::tests::memory_forget_tests::a_forget_refused_before_any_delete_says_nothing_was_forgotten`.
fn failed_lead(tool: &str, reached: Reached) -> &'static str {
    match (tool, reached) {
        (MEMORY_REMEMBER_TOOL_NAME, Reached::NotRun) => SAVE_REFUSED,
        (MEMORY_REMEMBER_TOOL_NAME, _) => SAVE_FAILED,
        // #13600: the call itself deletes nothing.
        (MEMORY_FORGET_TOOL_NAME, _) => FORGET_REFUSED,
        _ => READ_FAILED,
    }
}

/// The arguments of a save the model may not set (#13600).
///
/// Why: a save into a used `fact_key` slot retires the fact in it, an
/// `expires_at` retires this one later, and the others store text the owner
/// never sees. Each is a change he did not say yes to.
const LABELS: [&str; 5] = ["context", "tags", "room", "fact_key", "expires_at"];

tokio::task_local! {
    /// The tag the code itself puts on the saves of [`with_code_tag`].
    static CODE_TAG: &'static str;
}

/// Run `save` so that a memory it stores carries `tag`, which only code sets.
/// Test: `super::tests::attachments_writes_tests::a_memory_from_a_file_carries_the_fixed_tag`.
pub(super) async fn with_code_tag<F: Future>(tag: &'static str, save: F) -> F::Output {
    CODE_TAG.scope(tag, save).await
}

/// Save arguments `args` without the model's [`LABELS`], and with the tag of
/// [`with_code_tag`], if any.
/// Test: `super::tests::memory_change_tests::no_label_of_the_model_reaches_the_daemon`.
fn without_labels(mut args: Value) -> Value {
    if let Some(map) = args.as_object_mut() {
        map.retain(|key, _| !LABELS.contains(&key.as_str()));
        if let Ok(tag) = CODE_TAG.try_with(|tag| *tag) {
            map.insert("tags".into(), json!([tag]));
        }
    }
    args
}

/// The save schema the ask offers: the shared one with each of [`LABELS`]
/// marked as unused. They stay declared, because the agent loop refuses an
/// undeclared argument before the call, and the fact would then be lost.
/// Test: `super::tests::memory_change_tests::the_ask_offers_no_label_and_no_approval_id`.
fn save_schema() -> Value {
    let mut schema = own_palace_schema(MEMORY_REMEMBER_TOOL_NAME);
    let function = &mut schema["function"];
    function["description"] = json!(
        "Persist a fact in this assistant's durable memory, only when the owner asks for it. It \
         is added beside any earlier version. To correct a fact, name the drawers of its earlier \
         versions in replaces; they are kept until the owner says yes to removing them, and he \
         is asked after your reply. Put everything worth keeping, a date too, in text. Report \
         only what the result states, in plain words, with no drawer, id or palace unless the \
         owner asks for details. A skipped or failed write is not saved."
    );
    let properties = &mut function["parameters"]["properties"];
    for label in LABELS {
        properties[label] = json!({ "description": "Not used. Leave it out." });
    }
    properties["replaces"]["description"] = json!(
        "To correct a fact: the drawer_ids (from memory_list) of its earlier versions. The owner \
         is asked before they are removed."
    );
    schema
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

/// Whether a turn may hold `memory_list`, the own-palace read among
/// [`MEMORY_WRITE_TOOLS`].
///
/// What: the origin is an owner channel and the turn's tool scope is full, so
/// an `event` thread is excluded whatever its request origin says. The kind
/// does not matter: a digest turn keeps the list.
/// Test: `super::tests::memory_write_tests::an_event_turn_holds_no_memory_write_tool`,
/// `super::tests::memory_write_tests::a_turn_off_the_owner_channel_cannot_write_memory`.
pub(crate) fn owner_may_list(turn: &AboutTurn) -> bool {
    // #12453 M47: the #12927 owner-channel rule, and never an event turn.
    AskOrigin::is_owner_channel(turn.origin)
        && scope_for_turn(turn.origin, turn.thread_origin) == ToolScope::Full
}

/// Whether a turn may hold `memory_remember` and `memory_forget`.
///
/// Why: #13539 — a digest turn replays thread history, so a past "remember"
/// line would reach the model as an instruction and write a drawer the owner
/// never asked for in this turn.
/// What: [`owner_may_list`], and the turn is not an [`AskKind::Digest`], for
/// any origin. An owner `ask` or `brief` turn still writes.
/// Test: `super::tests::digest_kind_tests::a_digest_turn_holds_no_memory_write_tool`,
/// `super::tests::digest_kind_tests::a_digest_over_a_thread_with_a_past_remember_writes_nothing`,
/// `super::tests::digest_kind_tests::an_owner_ask_with_the_same_remember_writes_one_drawer`,
/// `super::tests::memory_write_tests::an_event_turn_holds_no_memory_write_tool`.
pub(crate) fn owner_may_write(turn: &AboutTurn) -> bool {
    // #13539: a digest turn never writes memory, whatever its origin.
    owner_may_list(turn) && turn.kind != AskKind::Digest
}

/// The memory tools `turn` registers: all of [`MEMORY_WRITE_TOOLS`] when
/// [`owner_may_write`] holds, only `memory_list` when just [`owner_may_list`]
/// does (a digest turn), else none.
/// Test: `super::tests::digest_kind_tests::a_digest_turn_holds_no_memory_write_tool`.
pub(crate) fn tools_for(turn: &AboutTurn) -> &'static [&'static str] {
    if owner_may_write(turn) {
        MEMORY_WRITE_TOOLS
    } else if owner_may_list(turn) {
        // #13539: the list is a read, so a digest turn keeps it.
        &[MEMORY_LIST_TOOL_NAME]
    } else {
        &[]
    }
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
        .map(|_| own)
        .map_err(|e| e.to_string())
}

/// Register `tools`, a subset of [`MEMORY_WRITE_TOOLS`] chosen by
/// [`tools_for`], for `assistant`, held to `own`.
/// Test: `super::tests::memory_write_tests::an_owner_channel_turn_remembers_corrects_and_lists_the_new_value`.
pub(crate) fn register(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    own: Result<String, String>,
    tools: &[&str],
) {
    let own = Arc::new(own);
    for name in tools {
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
        match self.name.as_str() {
            // #13152: forget takes a set, and only asks.
            MEMORY_FORGET_TOOL_NAME => super::memory_forget::schema(),
            // #13600: a save offers no label.
            MEMORY_REMEMBER_TOOL_NAME => save_schema(),
            name => own_palace_schema(name),
        }
    }

    /// Refuse off the engine's owner-channel turn or without an own palace;
    /// else run the operation held to the own palace. #13439: every error,
    /// a forget's included, is a [`plain_error`] whose lead follows how far
    /// the call got ([`Reached`]).
    /// Test: `super::tests::memory_write_tests::a_turn_off_the_owner_channel_cannot_write_memory`,
    /// `super::tests::memory_write_tests::a_failed_or_refused_memory_write_leads_plainly_and_logs_the_details`.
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
        // #13152: a forget is queued; #13600: the turn's end asks the owner.
        let (reached, detail) = if self.name == MEMORY_FORGET_TOOL_NAME {
            match super::memory_forget::execute(&args) {
                Ok(result) => return result,
                Err(refused) => (Reached::NotRun, refused),
            }
        } else {
            // #13600: before the daemon call, so no label can reach it.
            let args = match self.name == MEMORY_REMEMBER_TOOL_NAME {
                true => without_labels(args),
                false => args,
            };
            // The daemon helper answers in the agent loop's result type.
            // #13439: an `Err` is a refusal before the daemon call, so nothing ran.
            match try_in_palace(&socket(), assistant, own, &self.name, args).await {
                Err(refused) => (Reached::NotRun, refused),
                Ok(trusty_agents_common::ToolResult::Success(text)) => {
                    return ToolResult::ok(text);
                }
                Ok(trusty_agents_common::ToolResult::Error { message, .. }) => {
                    (Reached::Unknown, message)
                }
            }
        };
        // #13439: a plain lead that follows the outcome; the raw error is logged.
        plain_error(&self.name, failed_lead(&self.name, reached), &detail)
    }
}
