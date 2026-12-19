//! What the loop does differently for a micro run (#13775).
//!
//! Why: a micro agent manages its own context, so it has to see how full the
//! context is, be able to drop old turns, and survive a context overflow. Its
//! run has no `finish_task`, so the way a reply ended decides whether the run
//! finished.
//! What: [`AgentLoop::apply_drop_request`] and [`AgentLoop::show_meter`] run at
//! a turn boundary, [`AgentLoop::chat_turn_fitting`] sends the turn, and
//! [`AgentLoop::check_ending`] judges a reply without a tool call. Each does
//! nothing more than the normal loop in every other mode.
//! Test: `task::micro_tests::context`.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use trusty_common::inference::BedrockError;

use super::{AgentLoop, AgentLoopError, DropFile, Transcript, compaction};
use crate::llm::charge::uncertain_calls;
use crate::llm::{ChatResponse, InferenceError, ToolDefinition, finish_reason};
use crate::mode::HarnessMode;
use crate::perf::PerfCollector;

/// The stop reasons of a finished reply: Converse's two, then the
/// OpenAI-compatible one, then Together's name for it.
///
/// `eos` is from Together's API reference as remembered; it was not checked.
const NORMAL_STOPS: [&str; 4] = ["end_turn", "stop_sequence", "stop", "eos"];

/// The stop reason Converse gives a reply that filled the context window.
const WINDOW_FULL: &str = "model_context_window_exceeded";

/// Parts of the messages that reject a request as too long, in lower case.
///
/// These are known from public reports of the providers' errors. None was
/// checked against a live provider.
const BEDROCK_TOO_LONG: [&str; 4] = [
    "input is too long",
    "prompt is too long",
    "exceed context limit",
    "too many input tokens",
];
const OPENAI_TOO_LONG: [&str; 4] = [
    "context_length_exceeded",
    "maximum context length",
    "prompt is too long",
    "exceed context limit",
];

/// What the model is told after an overflow removed its history.
const OVERFLOW_NOTICE: &str = "The conversation no longer fitted the model's context window, so \
the harness removed all earlier turns and their output. Files are as you left them. Continue \
with the task.";

/// How full a run's context is and how much of its time is gone.
///
/// What: `context_tokens` is an estimate, four characters to a token.
/// `context_window` is `None` for a model whose window is not listed.
/// Test: `task::micro_tests::context::the_result_has_context_and_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunMeter {
    pub context_tokens: usize,
    pub context_window: Option<usize>,
    pub elapsed_secs: u64,
    pub deadline_secs: u64,
}

impl fmt::Display for RunMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let window = self
            .context_window
            .map_or("unknown".to_string(), |window| window.to_string());
        write!(
            f,
            "context ~{} of {window} tokens, time {} of {} s",
            self.context_tokens, self.elapsed_secs, self.deadline_secs
        )
    }
}

impl AgentLoop {
    /// Let a micro agent drop turns through `file`; `None` leaves it off.
    pub(crate) fn with_drop_file(mut self, file: Option<DropFile>) -> Self {
        self.drop_file = file;
        self
    }

    /// The figures of a micro run that took `elapsed`; `None` in other modes.
    pub(crate) fn run_meter(&self, transcript: &Transcript, elapsed: Duration) -> Option<RunMeter> {
        (self.config.mode == HarnessMode::Micro).then(|| RunMeter {
            context_tokens: compaction::estimate_total_tokens(&transcript.to_messages()),
            context_window: crate::provider::known_context_window(&self.config.model),
            elapsed_secs: elapsed.as_secs(),
            deadline_secs: self.config.timeout_secs,
        })
    }

    /// Drop the turns the agent asked to drop and say what happened.
    ///
    /// What: the answer is for the model. The agent's note is quoted as one line
    /// of JSON, so no line of it can pass for the harness's own.
    /// Test: `task::micro_tests::context::dropped_turns_leave_the_conversation_and_stay_in_the_record`,
    /// `task::micro_tests::context::a_bad_drop_request_changes_nothing`.
    pub(super) fn apply_drop_request(&self, transcript: &mut Transcript) -> Option<String> {
        if self.config.mode == HarnessMode::Micro {
            transcript.summarize_as_user();
        }
        let request = self.drop_file.as_ref()?.take()?;
        let dropped = request.and_then(|request| {
            let count = transcript.drop_turns(&request.turns)?;
            Ok((count, request.note))
        });
        Some(match dropped {
            Ok((count, None)) => format!("[tcode] Turns dropped: {count}."),
            Ok((count, Some(note))) => format!(
                "[tcode] Turns dropped: {count}. Your note: {}",
                serde_json::Value::String(note)
            ),
            Err(reason) => format!("[tcode] Drop request refused, nothing changed: {reason}."),
        })
    }

    /// Put `notice` and the meter line at the end of the conversation, except
    /// before a run's first call.
    ///
    /// Why: the text becomes part of the last message and stays there, so every
    /// later request starts with the same bytes and the provider's cache holds.
    /// What: turns are numbered over the whole session; the turns used are the
    /// run's own.
    /// Test: `task::micro_tests::context::the_meter_is_the_last_line_of_every_later_request`,
    /// `task::micro_tests::context::an_unknown_figure_is_shown_as_unknown`,
    /// `task::micro_tests::context::failed_calls::a_failure_then_a_good_retry_leaves_the_totals_unknown`.
    pub(super) fn show_meter(
        &self,
        transcript: &mut Transcript,
        perf: &PerfCollector,
        turns_left: u32,
        notice: Option<String>,
    ) {
        let used = self.config.max_turns.saturating_sub(turns_left);
        let record = perf.build_record();
        let elapsed = Duration::from_millis(record.total_duration_ms);
        let Some(meter) = self.run_meter(transcript, elapsed).filter(|_| used > 0) else {
            return;
        };
        let totals = &record.totals;
        // #13793: a failed call that may have been charged is in no total.
        let complete = uncertain_calls() == 0;
        let tokens = if complete && perf.tokens_known() {
            format!(
                "tokens {} in, {} cache read, {} cache write, {} out",
                totals.prompt_tokens,
                totals.cache_read_tokens,
                totals.cache_creation_tokens,
                totals.completion_tokens
            )
        } else {
            "tokens unknown".to_string()
        };
        let cost = if complete && perf.cost_known() {
            format!("~${:.4}", totals.cost_usd)
        } else {
            "unknown".to_string()
        };
        let notice = notice.map(|notice| notice + "\n").unwrap_or_default();
        transcript.append_to_last(&format!(
            "{notice}[tcode] Turn {} ended: {used} of {} turns used; {meter}; {tokens}; cost \
             {cost}. To drop old turns: echo \"1 3-4\" > \"$TMPDIR/drop\"",
            transcript.turn_count(),
            self.config.max_turns,
        ));
    }

    /// Send one turn. In micro mode a context overflow compacts the history and
    /// the turn is sent once more.
    ///
    /// What: everything but the system and user messages is compacted. A second
    /// overflow of the same turn fails the run.
    /// Test: `task::micro_tests::context::an_overflow_compacts_the_history_and_retries_once`,
    /// `task::micro_tests::context::a_second_overflow_fails_the_run`,
    /// `task::micro_tests::context::an_unrelated_error_is_not_an_overflow`.
    pub(super) async fn chat_turn_fitting(
        &self,
        transcript: &mut Transcript,
        schemas: &[ToolDefinition],
        turn_id: &str,
        perf: &mut PerfCollector,
        turns_left: u32,
    ) -> Result<ChatResponse, AgentLoopError> {
        let request = self.build_request(transcript, schemas);
        let first = self.chat_turn_capped(request, turn_id, perf).await;
        if self.config.mode != HarnessMode::Micro || !is_overflow(&first) {
            return first;
        }
        tracing::warn!(
            model = %self.config.model,
            "the context window is full; compacting the whole history and retrying once"
        );
        transcript.compact_all();
        transcript.push_user(OVERFLOW_NOTICE);
        self.show_meter(transcript, perf, turns_left, None);
        let request = self.build_request(transcript, schemas);
        let retry_id = uuid::Uuid::new_v4().to_string();
        let second = self.chat_turn_capped(request, &retry_id, perf).await;
        if is_overflow(&second) {
            return Err(failed(
                "the task does not fit the model's context window, even without the earlier turns"
                    .to_string(),
            ));
        }
        second
    }

    /// Refuse to finish a micro run on a reply that did not stop normally.
    ///
    /// Why: a filtered, malformed or cut-off reply without a tool call looks
    /// like a final answer.
    /// Test: `task::micro_tests::context::an_abnormal_stop_fails_the_run`,
    /// `task::micro_tests::context::a_normal_stop_finishes_the_run`.
    pub(super) fn check_ending(&self, response: &ChatResponse) -> Result<(), AgentLoopError> {
        let reason = finish_reason(response);
        if self.config.mode != HarnessMode::Micro
            || reason.is_some_and(|reason| NORMAL_STOPS.contains(&reason))
        {
            return Ok(());
        }
        Err(failed(format!(
            "the model did not finish its reply (stop reason: {})",
            reason.unwrap_or("none given")
        )))
    }
}

fn failed(reason: String) -> AgentLoopError {
    AgentLoopError::Llm(InferenceError::Provider(reason))
}

/// Whether a turn failed because the conversation is longer than the window.
///
/// What: Bedrock must call it a `ValidationException`, and an OpenAI-compatible
/// provider a 400 or 413 (or status 0, an error inside a stream). Both must also
/// use one of the known phrases, because the same code covers every other
/// mistake in a request.
fn is_overflow(turn: &Result<ChatResponse, AgentLoopError>) -> bool {
    let (text, phrases) = match turn {
        Ok(response) => return finish_reason(response) == Some(WINDOW_FULL),
        Err(AgentLoopError::Llm(InferenceError::Bedrock(BedrockError::Api {
            code: Some(code),
            message,
            ..
        }))) if code == "ValidationException" => (message, &BEDROCK_TOO_LONG[..]),
        Err(AgentLoopError::Llm(InferenceError::Api {
            status: 0 | 400 | 413,
            body,
        })) => (body, &OPENAI_TOO_LONG[..]),
        Err(_) => return false,
    };
    let text = text.to_lowercase();
    phrases.iter().any(|phrase| text.contains(phrase))
}
