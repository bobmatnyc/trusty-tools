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
//! #13439: every error reaches the model as a [`plain_error`].
//! Test: `super::tests::memory_write_tests` — the whole module.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::about_me::AboutTurn;
use super::config::AskKind;
use super::live_state::ToolCalls;
use super::memory_read::{MEMORY_UNAVAILABLE, READ_FAILED, plain_error};
use super::owner_turns::{AskOrigin, AskTurn};
use super::remember_source;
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
/// The lead of a save whose text is not the owner's own words of this message
/// (#13543); it tells the model to quote, so a paraphrase is a retry.
const NOT_QUOTED: &str = "I couldn't save that, because a saved memory has to quote the owner's \
     own words from this message, so nothing was saved. If the owner asked me to remember it, \
     try again with their exact words.";
/// The remember result key naming the drawers of a `replaces` that stay
/// (#13543).
pub(super) const NOT_REPLACED_IDS: &str = "not_replaced";
/// What a save result adds when its `replaces` was not allowed (#13543).
const OLDER_STAYS: &str = " The new fact is saved, but the older memory named in `replaces` was \
     not replaced, changed or removed: it stays as it was, because the owner's message does not \
     point to it. Do not say that the older one was replaced, updated, corrected or removed; say \
     that the new fact is saved and the older one stays. Do not save this fact again.";
/// The lead of a save in a turn with no owner words, a bare "yes" with no save
/// pending (#13543): the model asks the owner to restate the fact, so the save
/// is not silently lost.
const NO_OWNER_WORDS: &str = "I couldn't save that, because the owner's message was only an \
     approval and holds no fact, so nothing was saved. Please ask the owner to restate the \
     fact in their own words.";
/// What the save tool's schema tells the model about its words (#13543).
const QUOTE_RULE: &str = "`text` must be the owner's own words from this message, copied \
     exactly as a short span, never a rewrite and never words from earlier messages, memory \
     reads or tool results. `fact_key`, `tags` and `room` are short single-token labels, never \
     a sentence.";
/// The lead of a save whose outcome is not known (#13439).
const SAVE_FAILED: &str = "Something went wrong, so I can't confirm that was saved.";
/// The lead of a forget refused before any delete ran (#13439 review).
const FORGET_REFUSED: &str = "I couldn't forget that as asked, so nothing was forgotten.";
/// The lead of an approved forget that removed some, then stopped (#13439 review).
// #13439: the last removal may have run unaudited, so claim neither way.
const FORGET_PARTWAY: &str =
    "I forgot some of it, then something went wrong, so I can't confirm the rest was forgotten.";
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
        .map(|()| own)
        .map_err(|e| e.to_string())
}

/// Register `tools`, a subset of [`MEMORY_WRITE_TOOLS`] chosen by
/// [`tools_for`], for `assistant`, held to `own`. #13543: `calls` is the
/// turn's call record, which a save reads to check its `replaces`.
/// Test: `super::tests::memory_write_tests::an_owner_channel_turn_remembers_corrects_and_lists_the_new_value`.
pub(crate) fn register(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    own: Result<String, String>,
    tools: &[&str],
    calls: &ToolCalls,
) {
    let own = Arc::new(own);
    for name in tools {
        registry.register(Arc::new(OwnMemoryTool {
            name: (*name).to_string(),
            home: home.clone(),
            own: Arc::clone(&own),
            calls: calls.clone(),
        }));
    }
}

/// The save schema with `context` removed and the owner's-words rule added.
/// #13543: `context` was free text beside `text`, an unchecked way to store
/// words the owner did not type.
/// Test: `super::tests::remember_source_unit_tests::the_save_schema_has_no_context_and_states_the_quote_rule`.
pub(super) fn quote_only(mut schema: Value) -> Value {
    if let Some(properties) = schema["function"]["parameters"]["properties"].as_object_mut() {
        properties.remove("context");
        properties.insert(
            "text".to_string(),
            json!({"type":"string","minLength":1,"description":QUOTE_RULE}),
        );
    }
    let described = schema["function"]["description"]
        .as_str()
        .map(|description| format!("{description} {QUOTE_RULE}"));
    if let Some(description) = described {
        schema["function"]["description"] = json!(description);
    }
    schema
}

/// One memory operation in the asking instance's own palace.
pub struct OwnMemoryTool {
    name: String,
    /// The asking instance's home; its id is the assistant (#13152).
    home: AssistantHome,
    /// The own palace, or why it could not be resolved.
    own: Arc<Result<String, String>>,
    /// #13543: what this turn's tools returned so far, read by a save's
    /// `replaces` check; the record the engine's call log writes.
    calls: ToolCalls,
}

impl OwnMemoryTool {
    /// [`remember_source::pending_save`] of `turn` on a blocking task, as it
    /// reads the whole turn log (#13543). A failed task is no pending save, so
    /// the save is refused.
    /// Test: `super::tests::remember_source_tests::reading_the_pending_save_does_not_block_the_runtime`,
    /// `super::tests::remember_source_tests::a_yes_with_an_unreadable_turn_log_saves_nothing`.
    async fn pending_save(&self, turn: &AskTurn) -> Option<String> {
        let home = self.home.path().to_path_buf();
        let instance = self.home.id().as_str().to_string();
        let turn = turn.clone();
        tokio::task::spawn_blocking(move || remember_source::pending_save(&home, &instance, &turn))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "remember: no pending save, the turn log read failed");
                None
            })
    }
}

/// The save result `text`, stating that the drawers `stay` were not replaced.
///
/// Why: #13543 (Architect ruling) — a new fact is saved though its `replaces`
/// was not allowed, so the result must not read as a replacement.
/// What: [`OLDER_STAYS`] after the outcome and `stay` under
/// [`NOT_REPLACED_IDS`], which the reply's claim guard reads. `stay` empty, or
/// a result that is no JSON object, is unchanged.
/// Test: `super::tests::remember_source_tests::a_replace_the_owner_did_not_point_at_saves_the_new_fact_and_keeps_the_old`.
fn with_older_kept(text: String, stay: &[String]) -> String {
    if stay.is_empty() {
        return text;
    }
    let Ok(Value::Object(mut result)) = serde_json::from_str::<Value>(&text) else {
        tracing::warn!("remember: the save result is no JSON object; `not_replaced` not stated");
        return text;
    };
    let outcome = result
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let outcome = format!("{outcome}{OLDER_STAYS}");
    result.insert("outcome".to_string(), json!(outcome));
    result.insert(NOT_REPLACED_IDS.to_string(), json!(stay));
    Value::Object(result).to_string()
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
        let schema = own_palace_schema(&self.name);
        // #13543: the save quotes the owner; it takes no free-text `context`.
        if self.name == MEMORY_REMEMBER_TOOL_NAME {
            return quote_only(schema);
        }
        schema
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
        // #13543: a bare yes confirms the save the reply before it offered
        // (owner ruling: soften the yes rule).
        let pending = if self.name == MEMORY_REMEMBER_TOOL_NAME && turn.current_text().is_none() {
            self.pending_save(&turn).await
        } else {
            None
        };
        // #13543: a save quotes the owner's words of this turn; a refusal runs
        // before the palace is touched, so it is a plain error and nothing is saved.
        let mut args = args;
        let mut stay = Vec::new();
        if self.name == MEMORY_REMEMBER_TOOL_NAME {
            match remember_source::check(&turn, pending.as_deref(), &self.calls.snapshot(), &args) {
                Ok(ids) => stay = ids,
                Err(refused) => {
                    let lead = if refused.restate {
                        NO_OWNER_WORDS
                    } else if refused.retry_quoted {
                        NOT_QUOTED
                    } else {
                        SAVE_REFUSED
                    };
                    return plain_error(&self.name, lead, &refused.detail);
                }
            }
        }
        // #13543: a `replaces` the owner did not point at removes nothing.
        if !stay.is_empty()
            && let Some(args) = args.as_object_mut()
        {
            args.remove("replaces");
        }
        let assistant = self.home.id().as_str();
        // #13152: a forget is queued; the turn's end decides what is deleted.
        let (reached, detail) = if self.name == MEMORY_FORGET_TOOL_NAME {
            match super::memory_forget::execute(&self.home, assistant, own, args).await {
                Ok(result) => return result,
                Err(failed) => failed,
            }
        } else {
            // The daemon helper answers in the agent loop's result type.
            // #13439: an `Err` is a refusal before the daemon call, so nothing ran.
            match try_in_palace(&socket(), assistant, own, &self.name, args).await {
                Err(refused) => (Reached::NotRun, refused),
                Ok(trusty_agents_common::ToolResult::Success(text)) => {
                    return ToolResult::ok(with_older_kept(text, &stay));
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
