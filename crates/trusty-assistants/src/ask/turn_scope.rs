//! What one ask turn is scoped to: its chat turn and its project root.
//!
//! Why: #14330 — split out of `ask/mod.rs` for the SLOC cap; the functions are
//! unchanged.
//! What: [`turn_for`] makes the engine turn the write-approval gate accepts;
//! [`project_root_of`] resolves the root MCP servers are scoped to;
//! [`Reader`] says who gets the ask's reply (#14319).
//! Test: `super::approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`.

use std::path::PathBuf;

use super::{AskEngine, AskKind, AskOrigin, Origin, ThreadRef, owner_turns, threads};
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// The chat turn an ask's tools run in (#12453).
///
/// What: a plain ask is [`owner_turns::plain_thread_id`] of its window key
/// with `question` as the owner's current message, which `ask-turns.jsonl`
/// holds only after the answer. A thread ask is its `thr_<16 hex>` id with no
/// extra message: the open turn is already in the thread file. #13600: when
/// the owner started that thread, `question` is still what he said in the turn
/// ([`owner_turns::AskTurn::said`]); in any other it is not his. The only
/// maker of an engine turn, the one kind the gate accepts. An `origin` that is
/// not an owner channel ([`AskOrigin::is_owner_channel`]) marks the turn
/// [`owner_turns::AskTurn::off_owner_channel`], which the gate refuses.
/// Test: `approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`,
/// `approval::tests::a_turn_off_the_owner_channel_can_neither_propose_nor_grant`.
pub(crate) fn turn_for(
    instance: &crate::assistants::AssistantInstanceId,
    thread: Option<&ThreadRef>,
    key: Option<&str>,
    question: &str,
    origin: Option<AskOrigin>,
) -> owner_turns::AskTurn {
    let turn = match thread {
        Some(t) => {
            // #13600: a task, event or Architect thread holds no owner text.
            let owners = matches!(t.origin, Origin::Owner | Origin::Branch);
            owner_turns::AskTurn::engine(threads::thread_id(t.origin, &t.key), None)
                .saying(owners.then(|| question.to_string()))
        }
        None => owner_turns::AskTurn::engine(
            owner_turns::plain_thread_id(instance, key),
            Some(question.to_string()),
        ),
    };
    // #12453 control 5: kept for the audit line only.
    let turn = turn.with_origin(origin);
    // #12453: an ask from the MCP surface, a non-owner console ask or an older client is not the owner's.
    if AskOrigin::is_owner_channel(origin) {
        turn
    } else {
        turn.off_owner_channel()
    }
}

/// The project root for MCP resolution: `config.toml`'s `project_dir`, else
/// the home itself.
pub(super) fn project_root_of(
    home: &AssistantHome,
    config: Option<&crate::assistants::AssistantHomeConfig>,
) -> PathBuf {
    config
        .and_then(|c| c.project_dir.clone())
        .unwrap_or_else(|| home.path().to_path_buf())
}

/// Who gets an ask's reply (#14319).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reader {
    /// Somebody can answer a question the reply asks.
    pub can_answer: bool,
    /// The owner, so the reply may hold a full path.
    pub owner: bool,
}

impl AskEngine {
    /// The [`Reader`] of this engine's ask.
    ///
    /// Why: #14319 — the post's origin alone does not tell: an event thread can
    /// be posted with `cli` or with no origin, an Architect decision with `mcp`.
    /// What: nobody can answer a kind other than [`AskKind::Ask`], a scheduled,
    /// event or handoff-finished post, or an event, task or Architect thread.
    /// The owner is a reader who can answer on an owner channel.
    /// Test: `super::tests::writing_tests::a_scheduled_turn_names_every_tied_document`,
    /// `super::tests::writing_tests::a_thread_nobody_answers_is_never_stopped`,
    /// `super::tests::writing_tests::only_the_owner_gets_full_paths_in_a_tie`.
    pub(super) fn reader(&self) -> Reader {
        let unattended = matches!(
            self.origin,
            Some(AskOrigin::Plan | AskOrigin::Event | AskOrigin::HandoffFinished)
        ) || matches!(
            self.thread.as_ref().map(|t| t.origin),
            Some(Origin::Event | Origin::Task | Origin::Architect)
        );
        let can_answer = self.kind == AskKind::Ask && !unattended;
        Reader {
            can_answer,
            owner: can_answer && AskOrigin::is_owner_channel(self.origin),
        }
    }

    /// The project root `config.toml` names, read for [`AskEngine::start_mcp`].
    /// #14169: moved from `ask/mod.rs` for the SLOC cap, unchanged.
    pub(super) fn project_root(&self) -> Result<PathBuf, super::AskError> {
        let config = read_home_config(&self.home).map_err(super::AskError::Config)?;
        Ok(project_root_of(&self.home, config.as_ref()))
    }
}
