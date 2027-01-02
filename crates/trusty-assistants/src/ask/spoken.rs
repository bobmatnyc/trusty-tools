//! A spoken turn never counts as the owner's approval, and an owner chat yes
//! grants with no prompt only when its turn is marked typed (#14811).
//!
//! Why: a speech recogniser can hear "yes" that the owner never meant as an
//! answer, and a spoken yes once granted a pending write action. The daemon
//! already runs a spoken ask as `chat`
//! ([`super::daemon::AskRequest::channel_origin`]), so no gate grants it; this
//! module also answers a spoken yes with a fixed reply that points at the
//! approval card, with no model call and no store read. #14811: the decision
//! fails closed: a turn with no mark is not typed, so its chat yes falls back
//! to the Touch ID step (`super::approval::grant::needs_presence`).
//! What: [`TurnInput`], the mark a client sends; the engine's channel builders
//! ([`AskEngine::with_origin`], [`AskEngine::with_input`]); `turn_of`, the
//! engine turn carrying the mark; and the pre-pass `AskEngine::spoken_yes`,
//! called first by `answered_without_model`.
//! Test: `super::tests::memory_change_tests::a_spoken_yes_to_a_memory_change_forgets_nothing`,
//! `super::daemon::tests::origin_tests::a_spoken_yes_to_a_pending_write_grants_nothing_and_points_at_trusty_assistants`,
//! `super::tests::chat_yes_tests::only_a_typed_chat_yes_grants_each_kind_with_no_prompt`.

use serde::{Deserialize, Serialize};

use super::live_state::Turn;
use super::memory_change::may_be_yes;
use super::owner_turns::AskTurn;
use super::{AskEngine, AskError, AskOrigin, ThreadRef, TurnLog, turn_for};

/// The reply to a spoken yes. It grants nothing and names the one way that does.
pub const SPOKEN_YES_REPLY: &str =
    "Speech cannot approve. To approve, tap or type yes in Trusty Assistants.";

/// How the owner gave a turn, as the client marks it (#14811).
///
/// Why: only a typed owner chat yes may grant with no prompt; a spoken one
/// never grants, and a turn with no mark (`None`, an older client) falls back
/// to the Touch ID step.
/// What: the wire values `"typed"` and `"spoken"` of a request's `input`
/// field. Any other value fails the parse.
/// Test: `super::daemon::tests::origin_tests::a_malformed_input_mark_is_a_bad_request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnInput {
    /// The owner typed the turn.
    Typed,
    /// The owner spoke the turn.
    Spoken,
}

impl AskEngine {
    /// The entry point this engine's asks came through (#12453); `None`, the
    /// default, and any origin but [`AskOrigin::Cli`] and (#12975)
    /// [`AskOrigin::ChatOwner`] are not the owner's channel
    /// ([`AskOrigin::is_owner_channel`]): such a turn's tools can neither
    /// propose nor grant a write action. #12975: `None` also gets only the
    /// read-only tool set.
    /// Test: `super::daemon::tests::origin_tests::an_mcp_origin_yes_never_grants_a_pending_action`,
    /// `super::daemon::tests::origin_tests::a_cli_origin_yes_grants_the_pending_action`.
    #[must_use]
    pub fn with_origin(mut self, origin: Option<AskOrigin>) -> Self {
        self.origin = origin;
        self
    }

    /// Mark how the owner gave this engine's asks (#14811); `None`, the
    /// default, is no mark. A spoken ask gets the fixed reply of
    /// `Self::spoken_yes` (the daemon also sets its origin to `chat`); only a
    /// typed one may grant with no prompt, through the turn `turn_of` makes.
    /// Test: `super::tests::memory_change_tests::a_spoken_yes_to_a_memory_change_forgets_nothing`,
    /// `super::tests::memory_change_tests::an_unmarked_chat_yes_to_a_memory_change_forgets_nothing`.
    #[must_use]
    pub fn with_input(mut self, input: Option<TurnInput>) -> Self {
        self.input = input;
        self
    }

    /// The engine turn of an ask in `thread` or window `key` saying
    /// `question` ([`turn_for`]), carrying this engine's mark (#14811).
    pub(super) fn turn_of(
        &self,
        thread: Option<&ThreadRef>,
        key: Option<&str>,
        question: &str,
    ) -> AskTurn {
        turn_for(self.home.id(), thread, key, question, self.origin).with_input(self.input)
    }

    /// The fixed reply to a spoken yes in a plain ask; `None` for any other
    /// message, which then runs as a read-only `chat` turn.
    ///
    /// What: a spoken plain ask whose text may be a yes (`may_be_yes`) gets
    /// [`SPOKEN_YES_REPLY`], logged with the engine's origin (`chat` from the
    /// daemon), so the owner-turn replay never counts it and a later typed
    /// yes still takes the yes slot. No model runs and the approval store is
    /// not opened. A thread ask is left to its normal turn, where no gate
    /// grants a `chat` origin.
    /// Test: `super::tests::memory_change_tests::a_spoken_yes_to_a_memory_change_forgets_nothing`,
    /// `super::daemon::tests::origin_tests::a_spoken_turn_is_logged_as_chat_and_never_replayed_as_an_owner_turn`.
    pub(super) async fn spoken_yes(
        &self,
        question: &str,
        asked_at: &str,
    ) -> Option<Result<String, AskError>> {
        if self.input != Some(TurnInput::Spoken) || self.thread.is_some() || !may_be_yes(question) {
            return None;
        }
        let log = TurnLog::for_home(&self.home);
        let ran = Turn::default();
        let logged = self.log_plain_turn(
            &log,
            question,
            SPOKEN_YES_REPLY,
            asked_at.to_string(),
            &ran,
            false,
            Vec::new(),
        );
        if let Err(e) = logged.await {
            // Nothing was granted; the reply still says how to approve.
            tracing::warn!(error = %e, "ask: the turn of a spoken yes was not logged");
        }
        Some(Ok(SPOKEN_YES_REPLY.to_string()))
    }
}
