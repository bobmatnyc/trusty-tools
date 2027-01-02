//! The turn of a routine check: one answer over new items, with no tool
//! (#12800).
//!
//! Why: the text of a check turn is written by strangers. An event turn's
//! read-only set still holds a web search, a memory recall and account reads,
//! and the engine itself reads connectors a question names, so a sender could
//! make any of them run. This turn has nothing to run.
//! What: [`AskEngine::ask_check`] opens the slot's thread turn as
//! [`AskEngine::ask_thread`] does, then runs the model over an empty tool
//! registry, with no MCP server, no engine read and no claim check. Its
//! prompt says the items are data. The reply is stored and returned with every
//! fence's info string removed ([`plain_fences`]), so the chat page shows no
//! confirm card for a plan or a request a sender dictated. The answer to a
//! Slack look that could not read everything begins with the line that says so
//! ([`with_gap`]), whatever the model wrote. No text of the turn
//! is logged; it is in the thread file only, never in `ask-turns.jsonl`.
//! Test: `super::tests::check_turn_tests`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trusty_code::agent_loop::{AgentLoop, AgentLoopConfig, CompactionConfig, Transcript};
use trusty_code::provider::resolve_context_window;
use trusty_code::tools::ToolRegistry;

use super::ask_timing::{self, AskClock};
use super::prompt::{check_prompt, profile_time_line};
use super::{AskEngine, AskError, AskLimits, AskOutcome, ThreadRef, ThreadStore};
use super::{request_usage, step_timing, threads};
use crate::channels::slack_turn_text::gap_line;

impl AskEngine {
    /// Answer the check turn `question` in `thread`; settles it `done` or
    /// `failed`.
    /// Test: `super::tests::check_turn_tests::a_check_turn_offers_no_tool_and_runs_no_engine_read`,
    /// `super::tests::check_turn_tests::a_failed_check_turn_is_recorded_failed`.
    pub(super) async fn ask_check(
        &self,
        thread: &ThreadRef,
        question: &str,
        instructions: &str,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
        clock: &Arc<AskClock>,
    ) -> Result<AskOutcome, AskError> {
        let store = ThreadStore::for_home(&self.home);
        let open = match store.begin(thread, question, self.open_turns)? {
            threads::Begin::Answered(reply) => return Ok((reply, Vec::new(), Vec::new())),
            threads::Begin::Run(open) => open,
        };
        let text = open.text().to_string();
        let prompt = check_prompt(instructions, &text);
        let system = format!("{prompt}\n{}", profile_time_line());
        let usage = threads::thread_id(thread.origin, &thread.key);
        let run = self.check_reply(&system, &text, usage, limits, cancel, clock);
        match run.await {
            Ok(answer) => {
                let answer = with_gap(&text, answer);
                open.done(&answer)?;
                Ok((answer, Vec::new(), Vec::new()))
            }
            Err(e) => {
                if let Err(write) = open.failed(&e.to_string()) {
                    tracing::error!(error = %write, "ask: failed check turn not recorded");
                }
                Err(e)
            }
        }
    }

    /// The model's answer to `text` with no tool; never empty.
    async fn check_reply(
        &self,
        system: &str,
        text: &str,
        usage_thread: String,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
        clock: &Arc<AskClock>,
    ) -> Result<String, AskError> {
        let llm = self.llm_for(&limits)?;
        let usage_log = self.home.stores_dir().join("ask-usage.jsonl");
        let llm = request_usage::metered(llm, usage_log, usage_thread);
        let llm = ask_timing::wrap(llm, Arc::clone(clock));
        let config = AgentLoopConfig {
            max_turns: limits.max_turns,
            timeout_secs: limits.timeout_secs,
            compaction: CompactionConfig::for_context_window(resolve_context_window(&limits.model)),
            model: limits.model,
            ..AgentLoopConfig::default()
        };
        let agent = AgentLoop::new(config, llm, Arc::new(ToolRegistry::new()))
            .with_cancel_flag(cancel)
            .with_session_id(crate::handoff::architect::ask_thread_id(self.home.id()));
        let mut transcript = Transcript::seed(system, text);
        let mark = transcript.assistant_text_mark();
        let run = agent.run_with_transcript(&mut transcript, text);
        let output = step_timing::timed("model_loop", run).await?;
        // The last assistant text, as in a plain ask, but nothing is logged.
        let end = transcript.assistant_text_mark();
        let answer = match end > mark {
            true => transcript.assistant_text_since(end - 1),
            false => output.content,
        };
        let answer = plain_fences(answer.trim());
        if answer.trim().is_empty() {
            return Err(AskError::EmptyAnswer);
        }
        Ok(answer)
    }
}

/// `answer` under the line of the turn `text` that says what was not read.
///
/// Why: left to the model, a reply without it shows an incomplete report as a
/// complete one (#12800).
/// What: the line comes first, so a code fence the model left open cannot
/// take it in. A turn without a gap keeps its answer.
/// Test: `crate::plan::tests::check_slack_tick_tests::the_answer_names_the_gap_when_the_model_does_not`,
/// `super::tests::check_turn_tests::only_the_line_code_wrote_is_a_gap`.
fn with_gap(text: &str, answer: String) -> String {
    match gap_line(text) {
        Some(gap) => format!("{gap}\n\n{answer}"),
        None => answer,
    }
}

/// `reply` with the info string of every code fence removed.
///
/// Why: the chat page turns a fenced `schedule` or `ta-request` block into a
/// card that makes a plan on one click. A mail could dictate such a block.
/// What: a line that opens with three or more backticks or tildes, after any
/// spaces, quote or list marks, keeps those marks and the fence and loses the
/// rest. The block's text stays.
/// Test: `super::tests::check_turn_tests::a_dictated_plan_block_reaches_the_owner_as_plain_text`.
pub(super) fn plain_fences(reply: &str) -> String {
    let lines: Vec<String> = reply.lines().map(plain_fence).collect();
    lines.join("\n")
}

/// One line of [`plain_fences`].
fn plain_fence(line: &str) -> String {
    let marks = line.len()
        - line
            .trim_start_matches(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || matches!(c, '>' | '-' | '*' | '+' | '.')
            })
            .len();
    let rest = &line[marks..];
    for fence in ['`', '~'] {
        let after = rest.trim_start_matches(fence);
        let len = rest.len() - after.len();
        // A closed code span on one line ("```x```") is not a fence.
        if len >= 3 && !after.contains(fence) {
            return line[..marks + len].to_string();
        }
    }
    line.to_string()
}
