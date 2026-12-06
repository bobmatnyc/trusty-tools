//! A reply cut off at its output-token limit is an error, not a turn (#12738).
//!
//! Why: an Ergo PM reply stopped at `max_tokens` before it emitted its
//! delegation. The loop saw no tool call, took the cut-off text as the final
//! answer, and the run ended "finished" with no error. One run emitted the
//! tool-call JSON as truncated plain text instead.
//! What: [`AgentLoop::chat_turn_capped`] runs one turn through
//! `chat_turn`. A reply whose stop reason is `max_tokens` (Bedrock Converse)
//! or `length` (OpenAI dialect) is logged at `warn` with the role, model and
//! token counts, dropped from the transcript, and re-sent once with the limit
//! raised by `crate::provider::output_limit::raised_max_tokens`. A cut-off
//! tool call cannot be resumed by a "continue" message, so the retry asks for
//! the whole reply again with more room. A second cut-off reply fails the turn
//! with `AgentLoopError::Llm`, which every caller maps to a failed run.
//! Test: `agent_loop::tests::output_cap::*`.

use super::{AgentLoop, AgentLoopError, accrue_usage};
use crate::llm::{ChatRequest, ChatResponse, InferenceError, finish_reason};
use crate::perf::PerfCollector;

/// Whether `response` stopped because it reached its output-token limit.
///
/// What: the first choice's wire stop reason is `max_tokens` (Bedrock
/// Converse, lowercased) or `length` (OpenAI dialect).
/// Test: `agent_loop::tests::output_cap::max_tokens_stop_is_retried_once_with_a_raised_limit`.
pub(crate) fn stopped_at_output_cap(response: &ChatResponse) -> bool {
    matches!(finish_reason(response), Some("max_tokens" | "length"))
}

impl AgentLoop {
    /// One turn whose reply is never a cut-off one.
    ///
    /// Why: see the module docs; the turn must not end "finished" on a reply
    /// the model did not complete.
    /// What: issues `request` through `chat_turn` and accrues its usage. On an
    /// output-cap stop, warns, then re-sends once with the raised limit under a
    /// fresh turn id (the first attempt's streamed text is a closed bubble).
    /// Usage of both attempts is accrued. A second output-cap stop returns
    /// `AgentLoopError::Llm(InferenceError::Provider(..))` naming the role,
    /// model, limit and completion tokens.
    /// Test: `agent_loop::tests::output_cap::max_tokens_stop_is_retried_once_with_a_raised_limit`,
    /// `agent_loop::tests::output_cap::max_tokens_twice_fails_the_turn`.
    pub(super) async fn chat_turn_capped(
        &self,
        mut request: ChatRequest,
        turn_id: &str,
        perf: &mut PerfCollector,
    ) -> Result<ChatResponse, AgentLoopError> {
        let limit = request.max_tokens.unwrap_or(self.config.max_tokens);
        let first = self.chat_turn(&request, turn_id).await?;
        accrue_usage(perf, &self.config.model, &first);
        if !stopped_at_output_cap(&first) {
            return Ok(first);
        }
        let raised = crate::provider::output_limit::raised_max_tokens(&request.model, limit);
        self.warn_output_cap(&request.model, limit, &first, "retrying once");
        request.max_tokens = Some(raised);
        let retry_turn_id = uuid::Uuid::new_v4().to_string();
        let second = self.chat_turn(&request, &retry_turn_id).await?;
        accrue_usage(perf, &self.config.model, &second);
        if !stopped_at_output_cap(&second) {
            return Ok(second);
        }
        self.warn_output_cap(&request.model, raised, &second, "failing the turn");
        Err(AgentLoopError::Llm(InferenceError::Provider(format!(
            "reply cut off at the output-token limit twice (role={}, model={}, \
             max_tokens={raised}, completion_tokens={})",
            self.agent_name(),
            request.model,
            second.usage().completion_tokens,
        ))))
    }

    /// Log one output-cap stop with the role, model and token counts.
    fn warn_output_cap(&self, model: &str, limit: u32, response: &ChatResponse, action: &str) {
        tracing::warn!(
            role = self.agent_name(),
            model,
            max_tokens = limit,
            completion_tokens = response.usage().completion_tokens,
            stop_reason = finish_reason(response).unwrap_or(""),
            action,
            "model reply stopped at the output-token limit"
        );
    }
}
