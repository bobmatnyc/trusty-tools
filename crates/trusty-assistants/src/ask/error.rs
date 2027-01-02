//! Typed errors for one ask (#11650).
//!
//! Why: the Fail-Open Check. Every way an ask can stop short is a variant, so
//! no caller can mistake a cancelled, capped or failed run for an answer, and
//! the turn log only advances on `Ok`.
//! What: [`AskError`]. The loop's partial output is dropped, never carried.
//! Test: `super::tests::engine_tests` — one test per reachable arm.

use std::path::PathBuf;

use thiserror::Error;
use trusty_code::agent_loop::AgentLoopError;

use crate::assistants::AssistantError;

/// A failure to answer one question for one instance.
///
/// Why/What/Test: see this module's doc comment.
#[derive(Debug, Error)]
pub enum AskError {
    /// #12453: the instance is stopped; nothing was read or sent.
    #[error("{0}")]
    Stopped(String),

    /// #14124: the instance is reached only through the Architect relay;
    /// nothing was read or sent.
    #[error("{}", crate::assistants::instance::RELAY_ONLY_REFUSAL)]
    RelayOnly,

    /// #12453: the saved agenda or the handoff ledger could not be read, so
    /// the ask does not run as if the instance had no goals or delegations.
    #[error("cannot read the instance's saved state: {0}")]
    State(String),

    /// #14169: a sandbox rerun's fixed clock (`TA_ASK_NOW`) is set but
    /// unusable; nothing was read or sent, and real time is never used.
    #[error("the sandbox clock was refused: {0}")]
    SandboxClock(&'static str),

    /// The question was empty or whitespace only.
    #[error("the question is empty")]
    EmptyQuestion,

    /// #14330: an attached file was refused; the model was not asked. The
    /// message is fixed text plus the cut file name, never a path, so the
    /// console may show it.
    #[error("{0}")]
    Attachment(String),

    /// `instructions.md` is missing, unreadable, too large, not UTF-8 or
    /// empty. The ask never runs without instructions.
    #[error("cannot read the instance's instructions: {0}")]
    Instructions(#[source] AssistantError),

    /// `config.toml` could not be read or parsed.
    #[error("cannot read the instance's config: {0}")]
    Config(#[source] AssistantError),

    /// An `[ask]` setting in `config.toml` is out of range.
    #[error("`[ask] {key}` in `{}` is invalid: {reason}", path.display())]
    InvalidSetting {
        path: PathBuf,
        key: &'static str,
        reason: String,
    },

    /// A turn-log line is not a valid turn record.
    #[error("turn log `{}` line {line} is corrupt: {reason}", path.display())]
    CorruptTurnLog {
        path: PathBuf,
        line: usize,
        reason: String,
    },

    /// The turn log could not be read or appended to.
    #[error("turn log `{}` could not be used: {source}", path.display())]
    TurnLogIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// #12453 M39: the instance's MCP servers (its `[mcp]` table over the
    /// global file) could not be resolved. The ask is refused: it never
    /// falls back to the global servers and never runs with none.
    #[error("cannot resolve the instance's MCP servers, so the ask was refused: {0}")]
    McpScope(String),

    /// The production inference client could not be built.
    #[error("cannot build the inference client: {0}")]
    Client(String),

    /// The cancel flag was set; the loop stopped at a turn boundary.
    #[error("the ask was cancelled")]
    Cancelled,

    /// The loop used `max_turns` without a final answer.
    #[error("no answer within {max_turns} turns")]
    TurnCapExceeded { max_turns: u32 },

    /// The loop ran past `timeout_secs`.
    #[error("no answer within {timeout_secs}s")]
    Timeout { timeout_secs: u64 },

    /// The model finished with no answer text.
    #[error("the model returned an empty answer")]
    EmptyAnswer,

    // See #12453
    /// The turn's pending write action could not be read, so the answer is
    /// withheld and the question is not logged: a later yes grants nothing.
    #[error("the pending action could not be read, so the answer was withheld: {0}")]
    PendingAction(String),

    /// #13350: the owner's decline reply could not be recorded or was
    /// refused; the proposal is unchanged and no model ran.
    #[error("{0}")]
    Decline(String),

    /// Db3: the AWS sign-in has lapsed; no model was called and the owner
    /// was asked to sign in. The text starts with `AWS sign-in needed`.
    #[error("{0}")]
    SignInNeeded(String),

    /// Any other loop failure, including an inference error.
    #[error("the agent loop failed: {0}")]
    Loop(#[source] AgentLoopError),

    /// #12453: a window-thread key that is malformed, or sent with a thread.
    #[error("thread_key is refused: {0}")]
    InvalidThreadKey(String),

    // #12453 M23: the thread store's failures.
    /// An origin outside `owner | branch | task | architect`.
    #[error("unknown origin `{0}`: expected owner, branch, task or architect")]
    UnknownOrigin(String),

    /// The key's turn is still open; a second run is refused.
    #[error("thread `{id}` has a turn still open; wait for it to finish")]
    ThreadBusy { id: String },

    // #12453 M23: a key keeps its first text; nothing is written on refusal.
    /// The key was posted again with text that differs from its stored turn.
    #[error(
        "thread key `{key}` (thread `{id}`) was posted with different text; \
         the stored turn's text differs, so use a new key for a new decision"
    )]
    ThreadTextMismatch { key: String, id: String },

    /// A thread file is not a valid thread.
    #[error("thread `{}` is corrupt: {reason}", path.display())]
    CorruptThread { path: PathBuf, reason: String },

    /// A thread file could not be read or written.
    #[error("thread `{}` could not be used: {source}", path.display())]
    ThreadIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl From<AgentLoopError> for AskError {
    /// Map a loop failure to its variant, dropping any partial output.
    /// Test: `super::tests::engine_tests::cancel_stops_at_the_next_turn_boundary`.
    fn from(e: AgentLoopError) -> Self {
        match e {
            AgentLoopError::Cancelled { .. } => Self::Cancelled,
            AgentLoopError::TurnCapExceeded { max_turns, .. } => {
                Self::TurnCapExceeded { max_turns }
            }
            AgentLoopError::Timeout { timeout_secs, .. } => Self::Timeout { timeout_secs },
            // Db3: a lapsed sign-in is its own state, not a loop failure.
            AgentLoopError::Llm(e) if crate::aws_signin::gate::is_sign_in_needed(&e) => {
                Self::SignInNeeded(sign_in_text(&e))
            }
            other => Self::Loop(other),
        }
    }
}

/// The gate's own text of a sign-in refusal, without the provider prefix.
fn sign_in_text(e: &trusty_code::llm::InferenceError) -> String {
    match e {
        trusty_code::llm::InferenceError::Bedrock(inner) => inner.to_string(),
        other => other.to_string(),
    }
}
