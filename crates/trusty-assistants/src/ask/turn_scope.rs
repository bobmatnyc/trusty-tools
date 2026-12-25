//! What one ask turn is scoped to: its chat turn and its project root.
//!
//! Why: #14330 — split out of `ask/mod.rs` for the SLOC cap; the functions are
//! unchanged.
//! What: [`turn_for`] makes the engine turn the write-approval gate accepts;
//! [`project_root_of`] resolves the root MCP servers are scoped to.
//! Test: `super::approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`.

use std::path::PathBuf;

use super::{AskOrigin, ThreadRef, owner_turns, threads};
use crate::assistants::AssistantHome;

/// The chat turn an ask's tools run in (#12453).
///
/// What: a plain ask is [`owner_turns::plain_thread_id`] of its window key
/// with `question` as the owner's current message, which `ask-turns.jsonl`
/// holds only after the answer. A thread ask is its `thr_<16 hex>` id with no
/// extra message: the open turn is already in the thread file. The only maker
/// of an engine turn, the one kind the gate accepts. An `origin` that is not
/// an owner channel ([`AskOrigin::is_owner_channel`]) marks the turn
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
        Some(t) => owner_turns::AskTurn::engine(threads::thread_id(t.origin, &t.key), None),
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
