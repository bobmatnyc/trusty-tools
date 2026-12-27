//! `Event::session_id` and `Event::kind`, split out of `events.rs` for the
//! 500-SLOC cap when #14139 widened the model-call events. A child module of
//! `events` (declared with `#[path]`), so the two `match`es stay next to the
//! enum they cover in every way but the file.
//! Test: `events::tests::kind_matches_serde_tag_for_every_variant`.

use super::Event;

impl Event {
    /// Return the event's `session_id` if it has one. Used by the SSE
    /// handler to filter the broadcast stream to a single task subscription.
    ///
    /// Why: Variants without a session (currently just `Ping`) must always
    /// pass the filter — losing keepalives would defeat their purpose.
    /// What: Returns `Some(&str)` for variants that carry a session, `None`
    /// for keepalives. The SSE filter treats `None` as "always include".
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Event::SessionStarted { session_id, .. }
            | Event::SessionDone { session_id, .. }
            | Event::SessionCancelled { session_id }
            | Event::SessionStatusChanged { session_id, .. }
            | Event::SessionInput { session_id, .. }
            | Event::ToolStarted { session_id, .. }
            | Event::ToolFinished { session_id, .. }
            | Event::ToolError { session_id, .. }
            | Event::SearchPerformed { session_id, .. }
            | Event::MemoryRecalled { session_id, .. }
            | Event::Log { session_id, .. }
            | Event::Progress { session_id, .. }
            | Event::Message { session_id, .. }
            | Event::PmThinking { session_id, .. }
            | Event::PmDelegating { session_id, .. }
            | Event::AgentSpawned { session_id, .. }
            | Event::AgentMessage { session_id, .. }
            | Event::AgentMessageDelta { session_id, .. }
            | Event::AgentDone { session_id, .. }
            | Event::AgentFailed { session_id, .. }
            | Event::ToolCalled { session_id, .. }
            | Event::ToolResult { session_id, .. }
            | Event::AstOperation { session_id, .. }
            | Event::PhaseStarted { session_id, .. }
            | Event::PhaseDone { session_id, .. }
            | Event::PhaseSkipped { session_id, .. }
            | Event::PersonaDetected { session_id, .. }
            | Event::LlmRequested { session_id, .. }
            | Event::LlmResponded { session_id, .. }
            | Event::AgentStarted { session_id, .. }
            | Event::ReportGenerated { session_id, .. }
            | Event::RecapGenerated { session_id, .. }
            | Event::IndexReadiness { session_id, .. }
            | Event::ContextBudget { session_id, .. }
            | Event::SessionAdded { session_id, .. }
            | Event::SessionActivityUpdate { session_id, .. }
            | Event::PermissionRequested { session_id, .. }
            | Event::PermissionResolved { session_id, .. }
            | Event::TodosChanged { session_id, .. } => Some(session_id),
            Event::WorkstreamActivationChanged { .. }
            | Event::WorkstreamStateInferred { .. }
            | Event::Ping => None,
        }
    }

    /// The stable `kind` string for this event — identical to the serde
    /// `"type"` tag `#[serde(tag = "type", rename_all = "snake_case")]`
    /// produces on the wire.
    ///
    /// Why (#2055): `SessionEventEnvelope` carries `kind` as a top-level
    /// field (vision spec's envelope requirement) so a client can filter/
    /// route on it without parsing into the nested `event` payload. Hand-
    /// written rather than derived from serde reflection (no such API exists
    /// without an extra dependency) — `kind_matches_serde_tag_for_every_variant`
    /// guards the two from drifting apart.
    /// What: Returns the exact snake_case tag string for every variant.
    /// Test: `kind_matches_serde_tag_for_every_variant`.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::SessionStarted { .. } => "session_started",
            Event::SessionDone { .. } => "session_done",
            Event::SessionCancelled { .. } => "session_cancelled",
            Event::SessionStatusChanged { .. } => "session_status_changed",
            Event::SessionInput { .. } => "session_input",
            Event::ToolStarted { .. } => "tool_started",
            Event::ToolFinished { .. } => "tool_finished",
            Event::ToolError { .. } => "tool_error",
            Event::SearchPerformed { .. } => "search_performed",
            Event::MemoryRecalled { .. } => "memory_recalled",
            Event::Log { .. } => "log",
            Event::Progress { .. } => "progress",
            Event::Message { .. } => "message",
            Event::PmThinking { .. } => "pm_thinking",
            Event::PmDelegating { .. } => "pm_delegating",
            Event::AgentSpawned { .. } => "agent_spawned",
            Event::AgentMessage { .. } => "agent_message",
            Event::AgentMessageDelta { .. } => "agent_message_delta",
            Event::AgentDone { .. } => "agent_done",
            Event::AgentFailed { .. } => "agent_failed",
            Event::ToolCalled { .. } => "tool_called",
            Event::ToolResult { .. } => "tool_result",
            Event::AstOperation { .. } => "ast_operation",
            Event::PhaseStarted { .. } => "phase_started",
            Event::PhaseDone { .. } => "phase_done",
            Event::PhaseSkipped { .. } => "phase_skipped",
            Event::PersonaDetected { .. } => "persona_detected",
            Event::LlmRequested { .. } => "llm_requested",
            Event::LlmResponded { .. } => "llm_responded",
            Event::AgentStarted { .. } => "agent_started",
            Event::ReportGenerated { .. } => "report_generated",
            Event::RecapGenerated { .. } => "recap_generated",
            Event::IndexReadiness { .. } => "index_readiness",
            Event::ContextBudget { .. } => "context_budget",
            Event::SessionAdded { .. } => "session_added",
            Event::SessionActivityUpdate { .. } => "session_activity_update",
            Event::WorkstreamActivationChanged { .. } => "workstream_activation_changed",
            Event::WorkstreamStateInferred { .. } => "workstream_state_inferred",
            Event::PermissionRequested { .. } => "permission_requested",
            Event::PermissionResolved { .. } => "permission_resolved",
            Event::TodosChanged { .. } => "todos_changed",
            Event::Ping => "ping",
        }
    }
}
