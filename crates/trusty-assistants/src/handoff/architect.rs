//! The Architect as a handoff target (#12453, M22).
//!
//! Why: owner ruling — an assistant's coding request goes to the Architect,
//! which routes it to trusty-code or a PM. The assistant only proposes; `ta
//! approve` sends the proposal once, through the Architect's own inbound
//! queue.
//! What:
//! - [`ArchitectSettings`] / [`ArchitectAuthority`] — the instance's
//!   `[architect] authority`, which accepts only `advisory` (the default); any
//!   other value is refused when `config.toml` is loaded.
//! - [`HandoffOrigin`] — the channel and thread a request came from.
//! - [`ArchitectEnvelope`] — origin and authority, frozen at propose time;
//!   [`ArchitectEnvelope::message`] is the exact text sent.
//! - [`ArchitectClient`] / [`StdioArchitect`] — `architect_send` on
//!   `trusty-architect-mcp serve`, the Architect's stdio MCP bridge.
//!
//! Test: `super::tests::architect_tests` — the whole module.

use std::path::Path;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::clients::{CallError, connect_stdio};
use crate::assistants::{AssistantError, AssistantInstanceId};

/// The Architect's longest accepted message, in code points (its `MAX_TEXT`).
pub const ARCHITECT_MAX_TEXT: usize = 4000;

/// The program and arguments of the Architect's stdio MCP bridge.
pub const ARCHITECT_MCP_PROGRAM: &str = "trusty-architect-mcp";

/// The channel every ask-path proposal comes from today.
pub const ASK_CHANNEL: &str = "ta-ask";

/// The `architect_send` kind: a question wakes the Architect, `fyi` would wait
/// for a digest.
// #13006: public, since the proof binds the same kind the call sends.
pub const SEND_KIND: &str = "question";

// #12453 M22: `advisory` is the only authority; `route` was removed.
/// How the Architect treats a handed-off request.
/// Test: `super::tests::architect_tests::an_unknown_authority_is_refused_at_config_load`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchitectAuthority {
    /// Information only; the Architect decides whether and where to route it.
    #[default]
    Advisory,
}

impl ArchitectAuthority {
    /// Every accepted spelling, for the refusal message.
    pub const NAMES: &'static [&'static str] = &["advisory"];

    /// `advisory`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Advisory => "advisory",
        }
    }

    fn meaning(self) -> &'static str {
        match self {
            Self::Advisory => "information only; you decide whether and where to route it",
        }
    }
}

/// The `[architect]` table of an instance's `config.toml`.
///
/// What: the raw `authority` string, so [`ArchitectSettings::authority`] can
/// name the bad value in its error (a TOML parse error's first line names
/// only the position). #14492: `messages = true` gives this home the two
/// message tools (`crate::ask::architect_messages`); absent is off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    // #14492: read from this file only; no request and no default sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub messages: bool,
}

impl ArchitectSettings {
    /// The configured authority; absent is `advisory`, any other value is
    /// [`AssistantError::InvalidConfig`] for `path`.
    /// Test: `super::tests::architect_tests::an_unknown_authority_is_refused_at_config_load`.
    pub fn authority(&self, path: &Path) -> Result<ArchitectAuthority, AssistantError> {
        match self.authority.as_deref().map(str::trim) {
            None => Ok(ArchitectAuthority::Advisory),
            Some("advisory") => Ok(ArchitectAuthority::Advisory),
            Some(other) => Err(AssistantError::InvalidConfig {
                path: path.to_path_buf(),
                reason: format!(
                    "[architect] authority `{other}` is refused; it accepts only: {}",
                    ArchitectAuthority::NAMES.join(", ")
                ),
            }),
        }
    }
}

/// Where a handed-off request came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffOrigin {
    pub channel: String,
    pub thread_id: String,
}

impl HandoffOrigin {
    /// The ask path's origin: [`ASK_CHANNEL`] and the ask loop's thread.
    pub fn ask(id: &AssistantInstanceId) -> Self {
        Self {
            channel: ASK_CHANNEL.to_string(),
            thread_id: ask_thread_id(id),
        }
    }
}

/// The one conversation thread of an instance's ask path; also the ask loop's
/// session id, so the two always agree.
pub fn ask_thread_id(id: &AssistantInstanceId) -> String {
    format!("ta-ask:{id}")
}

/// What an Architect proposal freezes besides its task.
/// Test: `super::tests::architect_tests::an_architect_proposal_sends_once_on_approve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectEnvelope {
    pub origin: HandoffOrigin,
    pub authority: ArchitectAuthority,
}

impl ArchitectEnvelope {
    /// The exact text `architect_send` carries for `request`.
    pub fn message(&self, assistant: &AssistantInstanceId, key: &str, request: &str) -> String {
        format!(
            "Handoff from trusty assistant `{assistant}`, sent by the owner's `ta approve`.\n\
             assistant: {assistant}\nthread: {thread}\nchannel: {channel}\nkey: {key}\n\
             authority: {authority} ({meaning})\n\
             The assistant did not do this work. Route it to trusty-code or a PM, or answer it.\n\
             request:\n{request}",
            thread = self.origin.thread_id,
            channel = self.origin.channel,
            authority = self.authority.as_str(),
            meaning = self.authority.meaning(),
        )
    }

    /// Why the Architect would refuse `message`, if it would.
    ///
    /// What: the Architect's own limits — at most [`ARCHITECT_MAX_TEXT`] code
    /// points and no control character other than tab, newline and carriage
    /// return. Checked at propose so a proposal that cannot be sent is never
    /// recorded.
    pub fn refusal(message: &str) -> Option<String> {
        let n = message.chars().count();
        if n > ARCHITECT_MAX_TEXT {
            return Some(format!(
                "the message is {n} characters; the Architect takes at most {ARCHITECT_MAX_TEXT}"
            ));
        }
        message
            .chars()
            .any(|c| c.is_ascii_control() && !matches!(c, '\t' | '\n' | '\r'))
            .then(|| "the request holds a control character".to_string())
    }
}

/// The `architect_send` sender for an instance: its id, at most 64 characters
/// (instance ids already use only the Architect's sender characters).
pub fn sender(id: &AssistantInstanceId) -> String {
    id.as_str().chars().take(64).collect()
}

/// The Architect operation a handoff needs.
#[async_trait]
pub trait ArchitectClient: Send + Sync {
    /// Queue `text` from `sender`, with the compact JSON `proof` when one was
    /// sealed (#13006); returns the Architect's message id.
    async fn send(
        &self,
        sender: &str,
        text: &str,
        proof: Option<&str>,
    ) -> Result<String, CallError>;
}

/// The `architect_send` arguments for one send.
///
/// Why: #13006 — the proof rides in its own argument, never in `text`, and a
/// send without one keeps the D1 arguments exactly.
/// What: `kind` [`SEND_KIND`], `sender`, `text` as given; `proof` only when
/// `Some`, as a JSON string. No `urgent`.
/// Test: `super::tests::proof_v2_tests::the_send_arguments_carry_the_proof_as_a_string`.
pub(crate) fn send_args(sender: &str, text: &str, proof: Option<&str>) -> Value {
    let mut args = json!({ "kind": SEND_KIND, "sender": sender, "text": text });
    if let (Some(proof), Some(map)) = (proof, args.as_object_mut()) {
        map.insert("proof".to_string(), Value::String(proof.to_string()));
    }
    args
}

/// The Architect through `trusty-architect-mcp serve`, spawned per send.
///
/// What: the child inherits this process's environment, so it finds the
/// Architect checkout the same way every other MCP client's child does
/// (`ARCHITECT_PROJECT_DIR`, else the working directory).
pub struct StdioArchitect {
    program: String,
}

impl StdioArchitect {
    /// A client that runs `program serve`. Construction spawns nothing.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

#[async_trait]
impl ArchitectClient for StdioArchitect {
    async fn send(
        &self,
        sender: &str,
        text: &str,
        proof: Option<&str>,
    ) -> Result<String, CallError> {
        let mut client = connect_stdio(&self.program, &["serve"], "architect").await?;
        let args = send_args(sender, text, proof);
        match client.call_tool("architect_send", args).await {
            Ok(result) => decode_send(&result),
            // #12453 M22: the retry decision lives in one tested function.
            Err(e) => Err(classify_send_error(&e)),
        }
    }
}

/// Map a failed `architect_send` call onto [`CallError`].
///
/// Why: `NotSent` may be approved again, `Unknown` never is; a wrong answer
/// either sends twice or strands a request.
/// What: a JSON-RPC error answer (the client renders it `JSON-RPC error
/// <code>: <message>`) is `NotSent`, since the Architect answered without
/// queuing; anything else after the write (timeout, EOF) is `Unknown`.
/// Test: `super::tests::architect_tests::a_json_rpc_error_is_not_sent_and_a_timeout_is_unknown`.
pub(crate) fn classify_send_error(e: &anyhow::Error) -> CallError {
    if e.to_string().starts_with("JSON-RPC error") {
        CallError::NotSent(format!("architect_send: {e:#}"))
    } else {
        CallError::Unknown(format!("architect_send: {e:#}"))
    }
}

/// Map an `architect_send` result onto the queued message id.
///
/// What: `isError` (`refused: …` or `failed: …`) is `NotSent` with the
/// Architect's text; `queued id=<id> …` is `Ok(<id>)`; any other answer is
/// `Unknown`, since the queue line may have been written.
/// Test: `super::tests::architect_tests::architect_send_answers_decode`.
pub(crate) fn decode_send(result: &Value) -> Result<String, CallError> {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(CallError::NotSent(format!("architect_send: {text}")));
    }
    text.strip_prefix("queued id=")
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| CallError::Unknown(format!("architect_send answered `{text}`")))
}
