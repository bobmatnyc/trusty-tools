//! How one owner grant of a write action was given (#13321, #12975).
//!
//! Why: #13321: once the app is unlocked,
//! the owner's yes in the chat is enough for a mail, an invite copy, a
//! calendar event, a file save and a Workspace edit. Such a grant seals no
//! proof, so its `consumed` line says what it rests on instead; a grant at
//! this Mac's Touch ID prompt still carries its proof.
//! What: [`Grant`] is the one value [`super::permission`] consumes an action
//! with: a typed `cli` yes, an owner chat yes ([`SessionGrant`]) or a Touch
//! ID answer, which holds its [`ApprovalProof`], so no Touch ID grant exists
//! without one. [`Grant::via`] names it for the audit line.
//! #14811: [`needs_presence`] decides when a chat yes skips Touch ID: only
//! on a turn the client marked typed.
//! Test: `crate::ask::tests::chat_yes_tests` — the whole module.

use serde::{Deserialize, Serialize};

use super::AskOrigin;
use super::presence;
use crate::ask::spoken::TurnInput;
use crate::handoff::proof::ApprovalProof;

/// Whether an owner chat yes for a stored action of `kind` needs the Touch ID
/// step: the one grant decision of [`super::permission`] (#14811).
///
/// Why: the server decides on the words alone, so a misheard spoken "yes"
/// must never grant, and a client that does not say how the owner gave the
/// turn must not be taken as typing. The decision fails closed.
/// What: off the chat-owner channel (`chat_owner` false: a `cli` turn) no
/// step is needed. On it, a turn marked [`TurnInput::Typed`] skips the step
/// for a kind not [`presence::needed`] (#13321); a turn with no mark, or any
/// other mark, needs the step for every kind. A spoken turn never reaches
/// this: the daemon runs it as `chat`, which grants nothing.
/// Test: `crate::ask::tests::chat_yes_tests::the_grant_decision_needs_a_typed_mark_for_every_kind`,
/// `crate::ask::tests::chat_yes_tests::only_a_typed_chat_yes_grants_each_kind_with_no_prompt`.
pub(crate) fn needs_presence(chat_owner: bool, input: Option<TurnInput>, kind: &str) -> bool {
    // #14811: only an explicit typed mark skips Touch ID.
    chat_owner && (input != Some(TurnInput::Typed) || presence::needed(kind))
}

/// What reached the daemon to show the owner's chat ask came from an
/// unlocked app (#13321).
///
/// Why: the gateway checks the app's unlock and session signature, and
/// none of it reaches the daemon; the record names only what did.
/// What: one value today. A later gateway change that forwards more adds a
/// variant; an older reader ignores the whole `session` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionEvidence {
    /// trusty-console set `owner_channel: true` on a `chat` ask at protocol
    /// 5 or later (`AskRequest::channel_origin`), sent over the daemon's
    /// socket by a process of the daemon's own uid.
    ConsoleOwnerFlag,
}

/// The record of an owner chat grant with no presence step (#13321).
/// Test: `crate::ask::tests::chat_yes_tests::a_chat_yes_grants_each_kind_once_with_no_prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionGrant {
    /// Always [`AskOrigin::ChatOwner`].
    pub origin: AskOrigin,
    pub evidence: SessionEvidence,
}

/// How [`super::permission`] grants one action.
#[derive(Debug, Clone)]
pub(super) enum Grant {
    /// The owner's typed yes at a `cli` turn.
    Typed,
    /// #13321: the owner's yes in the chat of an unlocked app.
    Session(SessionGrant),
    /// #12975: an owner chat yes answered at this Mac's prompt.
    // Boxed: a proof is far larger than the other variants (clippy::large_enum_variant).
    TouchId(Box<ApprovalProof>),
}

impl Grant {
    /// The grant of a yes with no presence step: [`Grant::Session`] for an
    /// owner chat turn (`chat_owner`), else [`Grant::Typed`].
    pub(super) fn without_presence(chat_owner: bool) -> Self {
        if !chat_owner {
            return Self::Typed;
        }
        Self::Session(SessionGrant {
            origin: AskOrigin::ChatOwner,
            evidence: SessionEvidence::ConsoleOwnerFlag,
        })
    }

    /// The audit line's `via`: `typed`, `session` or `touch_id`.
    pub(super) fn via(&self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Session(_) => "session",
            Self::TouchId(_) => "touch_id",
        }
    }

    /// The `consumed` line's `proof` and `session` fields.
    pub(super) fn into_fields(self) -> (Option<ApprovalProof>, Option<SessionGrant>) {
        match self {
            Self::Typed => (None, None),
            Self::Session(session) => (None, Some(session)),
            Self::TouchId(proof) => (Some(*proof), None),
        }
    }
}
