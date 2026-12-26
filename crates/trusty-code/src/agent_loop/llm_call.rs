//! Model-call events for every call an agent loop makes (#14139).
//!
//! Why: `Event::LlmRequested`/`LlmResponded` were defined and never emitted,
//! so a run recorded no per-call model, latency or outcome. Every model call
//! of the PM and of each delegated agent goes through
//! `AgentLoop::chat_turn`, so that is the one place to observe them.
//! What: [`LlmCallProbe`] reports the start of one call to the loop's
//! `ToolEventSink` and exactly one end: a response, a failure, or (on drop,
//! when the call future is cancelled) a failure. The sink hooks are
//! synchronous and return nothing, so a report can never block or fail the
//! call. [`LlmCallOutcome`] applies the unknown rule: a call that reported
//! neither input nor output tokens has all four counts unknown, and a cache
//! count of 0 is unknown. (#14139) A call dropped before it ended is counted
//! as cut off (`llm::charge::note_cut_off_call`).
//! Test: `agent_loop::tests::llm_call_events::*`.

use std::sync::Arc;
use std::time::Instant;

use super::{AgentLoop, ToolEventSink};
use crate::llm::{ChatRequest, ChatResponse};
use crate::run_result::{CallResult, Figure};

/// One model call, as a `ToolEventSink` sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmCall {
    /// The calling loop's agent name.
    pub agent: String,
    /// The calling loop's stable per-spawn id.
    pub agent_id: String,
    /// A UUID v4 per call; pairs the start with the end.
    pub call_id: String,
    /// The requested model slug.
    pub model: String,
}

/// How one model call ended.
#[derive(Debug, Clone, PartialEq)]
pub struct LlmCallOutcome {
    /// The provider-reported model, else the requested slug.
    pub model: String,
    pub prompt_tokens: Figure<u32>,
    pub completion_tokens: Figure<u32>,
    pub cache_read_tokens: Figure<u32>,
    pub cache_write_tokens: Figure<u32>,
    pub latency_ms: u64,
    pub result: CallResult,
}

impl LlmCallOutcome {
    /// The outcome of a call that returned `response`.
    ///
    /// Test: `agent_loop::tests::llm_call_events::a_call_without_usage_reports_unknown_counts`,
    /// `agent_loop::tests::llm_call_events::a_counted_call_without_cache_counts_reports_them_unknown`.
    fn answered(response: &ChatResponse, requested: &str, latency_ms: u64) -> Self {
        let usage = crate::llm::token_usage(response);
        // #14139: the shared usage type stores a missing count as 0.
        let counted = usage.is_counted();
        let figure = |count: u32| {
            if counted {
                Figure::Known(count)
            } else {
                Figure::Unknown
            }
        };
        // #14139: it stores a missing cache count as 0 too, so a cache 0 is unknown.
        let cache = |count: u32| {
            if count == 0 {
                Figure::Unknown
            } else {
                figure(count)
            }
        };
        Self {
            model: crate::llm::resolved_model(response, requested).to_string(),
            prompt_tokens: figure(usage.prompt_tokens),
            completion_tokens: figure(usage.completion_tokens),
            cache_read_tokens: cache(usage.cache_read_tokens),
            cache_write_tokens: cache(usage.cache_creation_tokens),
            latency_ms,
            result: CallResult::Ok,
        }
    }

    /// The outcome of a call that failed or was cancelled.
    fn failed(requested: &str, latency_ms: u64) -> Self {
        Self {
            model: requested.to_string(),
            prompt_tokens: Figure::Unknown,
            completion_tokens: Figure::Unknown,
            cache_read_tokens: Figure::Unknown,
            cache_write_tokens: Figure::Unknown,
            latency_ms,
            result: CallResult::Failed,
        }
    }
}

/// Reports one model call's start at creation and its end exactly once.
///
/// Why: a call ends in several places (each retry arm, a mid-stream error, a
/// cancelled future); a guard whose `Drop` reports a failure means no exit
/// path can leave a started call without its end.
/// What: see the module docs. With no sink attached it reports nothing.
/// Test: `agent_loop::tests::llm_call_events::a_failed_call_is_responded_as_failed`,
/// `agent_loop::tests::llm_call_events::each_retry_attempt_is_its_own_call`.
pub(super) struct LlmCallProbe {
    sink: Option<Arc<dyn ToolEventSink>>,
    call: LlmCall,
    started: Instant,
    ended: bool,
}

impl LlmCallProbe {
    /// End the call: `Some` with the response it returned, `None` on failure.
    pub(super) fn end(mut self, response: Option<&ChatResponse>) {
        self.report(response);
    }

    fn report(&mut self, response: Option<&ChatResponse>) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        let Some(sink) = &self.sink else {
            return;
        };
        let latency_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let outcome = match response {
            Some(response) => LlmCallOutcome::answered(response, &self.call.model, latency_ms),
            None => LlmCallOutcome::failed(&self.call.model, latency_ms),
        };
        sink.llm_responded(&self.call, &outcome);
    }
}

impl Drop for LlmCallProbe {
    fn drop(&mut self) {
        // A call future dropped mid-flight ended without an answer. #14139: only
        // the deadline drops one (a cancel waits), so its usage is unknown.
        if !self.ended {
            crate::llm::charge::note_cut_off_call();
        }
        self.report(None);
    }
}

impl AgentLoop {
    /// Start one model call for `request`, reporting it to this loop's sink.
    pub(super) fn llm_call_probe(&self, request: &ChatRequest) -> LlmCallProbe {
        let call = LlmCall {
            agent: self.agent_name().to_string(),
            agent_id: self.agent_id_str().to_string(),
            call_id: uuid::Uuid::new_v4().to_string(),
            model: request.model.clone(),
        };
        if let Some(sink) = &self.sink {
            sink.llm_requested(&call);
        }
        LlmCallProbe {
            sink: self.sink.clone(),
            call,
            started: Instant::now(),
            ended: false,
        }
    }
}
