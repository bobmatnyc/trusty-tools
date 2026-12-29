//! The memory block of a Session Manager prompt (DOC-14 §7.5 step 3, §8.3).
//!
//! Why: the chat turn, the action turn and the delegation loop each put recalled
//! memory in their prompt. #14232: with two copies of that code, one dropped a
//! recall error without a trace, and neither could say that part of the search
//! was not done. One builder keeps them the same.
//! What: [`super::SessionManagerAgent::recall_block`]; without the `sm-memory`
//! feature it is always `None`.
//! Test: `recall_block_tests`; end to end in `chat_tests.rs`.

#[cfg(feature = "sm-memory")]
use trusty_memory::engine::retrieval::exact_lookup_configured;

use super::{AgentRuntime, SessionManagerAgent};

/// The line for a recall that failed. The prompt hook says the same words.
#[cfg(feature = "sm-memory")]
const NOT_ANSWERED: &str = "Memory search did not answer this turn.";

impl SessionManagerAgent {
    /// The memory block for `message`, or `None` when there is nothing to say.
    ///
    /// Why: recall is best-effort and never fails the turn. #14232: but the
    /// model must not take a search that failed for "nothing is remembered".
    /// What: the contents of the hits, one below the other, and then the `note`
    /// of the exact lookup when the question has a number or name, or when not
    /// everything could be checked. A recall error is logged; with exact lookup
    /// on it is also one line of the block, without its detail. So is a palace
    /// that did not open when the agent was built. With it off, a recall error
    /// or an empty recall gives `None`, as before; so does an agent for which
    /// no memory is configured.
    /// Test: `chat_includes_recall_when_memory_present`,
    /// `the_block_ends_with_the_note_of_the_exact_lookup`,
    /// `a_failed_recall_is_one_line_only_with_the_switch_on`,
    /// `a_palace_that_did_not_open_is_one_line_only_with_the_switch_on`.
    #[cfg(feature = "sm-memory")]
    pub(super) async fn recall_block(
        &self,
        runtime: &AgentRuntime,
        message: &str,
    ) -> Option<String> {
        let Some(memory) = runtime.memory.as_ref() else {
            // The open failure was logged once, when the agent was built.
            let say_so = runtime.memory_failed && exact_lookup_configured();
            return say_so.then(|| NOT_ANSWERED.to_string());
        };
        match memory.recall(message).await {
            Ok(found) => block_of(&found),
            Err(e) if memory.exact_lookup() => {
                tracing::warn!("sm: memory recall failed, the prompt says so: {e}");
                Some(NOT_ANSWERED.to_string())
            }
            Err(e) => {
                tracing::debug!("sm: memory recall failed, continuing without it: {e}");
                None
            }
        }
    }

    /// Without the `sm-memory` feature there is no palace, so never a block.
    /// Test: `chat_works_without_memory_recall`.
    #[cfg(not(feature = "sm-memory"))]
    pub(super) async fn recall_block(
        &self,
        _runtime: &AgentRuntime,
        _message: &str,
    ) -> Option<String> {
        None
    }
}

/// The contents of the hits, then the note; `None` when both are empty.
#[cfg(feature = "sm-memory")]
fn block_of(found: &trusty_memory::engine::retrieval::CheckedRecall) -> Option<String> {
    let contents = found.hits.iter().map(|h| h.result.drawer.content().trim());
    let mut lines: Vec<&str> = contents.filter(|c| !c.is_empty()).collect();
    // #14232: `None` with exact lookup off, so the block is then the hits only.
    if let Some(report) = &found.text_search
        && report.has_something_to_say()
    {
        lines.push(report.note.trim());
    }
    let block = lines.join("\n");
    (!block.trim().is_empty()).then_some(block)
}

#[cfg(all(test, feature = "sm-memory"))]
#[path = "recall_block_tests.rs"]
mod recall_block_tests;
