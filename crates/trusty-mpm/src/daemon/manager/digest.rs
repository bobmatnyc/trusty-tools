//! `GET /api/v1/manager/digest` — LLM-authored portfolio narrative (WI-3, #2580).
//!
//! Why: DOC-36 §3.2 gives `tm manager` a digest endpoint that turns the
//! deterministic `/manager/status` rollup into a concise prose narrative — "what's
//! going on right now" — via the unified `trusty_common::inference` adapter (§3.3).
//! Two invariants make it safe and honest: (1) the LLM is fed the SAME
//! deterministic snapshot `aggregate_portfolio_status` produces (reused, never
//! re-derived — DOC-36 §5), and the response returns those deterministic totals
//! alongside the prose so a consumer NEVER depends on the model for numbers; (2)
//! when no provider is configured — or the single call fails — it degrades to a
//! clearly-marked deterministic templated narrative and a typed 503/502, never a
//! panic (DOC-16 D1 "one LLM call per operation, deterministic fallback on
//! failure"; §4 degrade bar). It never mutates a record (§2.1 read-only boundary).
//! What: [`DigestScope`]/[`parse_scope`], the [`deterministic_narrative`] fallback
//! templater, the LLM [`build_digest_messages`] prompt, [`DigestResponse`], and the
//! [`manager_digest_route`] handler.
//! Test: `parse_scope_variants`, `deterministic_narrative_marks_fallback`,
//! `build_digest_messages_grounds_on_snapshot` in `digest_tests.rs`; HTTP happy /
//! degrade / project-scope coverage in `tests/manager_inference.rs`.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use trusty_common::inference::{ChatMessage, ChatRequest};

use super::digest_budget::{effective_budget, estimate_tokens, fit_user_message};
use super::inference::MANAGER_TEMPERATURE;
use super::status::{PortfolioStatusResponse, load_portfolio_status, rollup_of};
use crate::daemon::error::DaemonError;
use crate::daemon::state::DaemonState;

/// `generated_by` marker for a genuine LLM-authored narrative.
const GENERATED_BY_LLM: &str = "llm";
/// `generated_by` marker for the deterministic templated fallback.
const GENERATED_BY_FALLBACK: &str = "deterministic_fallback";

/// Ceiling on the digest's single chat call (#13490).
///
/// Why: the call had no bound, so a stalled provider held the request open
/// forever; a local model legitimately takes about 90 s. 120 s sits below the
/// client's 130 s `CHAT_REQUEST_TIMEOUT`, so the daemon answers its own 502
/// fallback before the client hangs up.
/// What: wraps `adapter.chat` in [`tokio::time::timeout`]; an elapsed bound is a
/// failed call — [`DigestOutcome::Failed`], error `inference_failed`.
/// Test: `a_stalled_provider_degrades_to_the_failed_fallback_13490`.
pub const DIGEST_CHAT_TIMEOUT: Duration = Duration::from_secs(120);

/// `max_tokens` on the digest's single chat call (#13490).
///
/// Why: at the shared 900-token cap a local thinking model spent every token
/// reasoning over a 13k-token snapshot and wrote no narrative.
/// What: 4096 covers that reasoning plus ~300 narrative tokens with headroom;
/// the other manager calls keep `MANAGER_MAX_TOKENS`.
/// Test: `the_digest_requests_the_thinking_budget_13490`.
pub const DIGEST_MAX_TOKENS: u32 = 4096;

/// Query parameters for `GET /api/v1/manager/digest`.
///
/// Why: DOC-36 §3.2 scopes the digest to `portfolio` or `project:<name>`; a typed
/// query keeps the parse in one place.
/// What: the optional raw `scope` string, parsed by [`parse_scope`].
/// Test: `parse_scope_variants`.
#[derive(Debug, Deserialize)]
pub struct DigestQuery {
    /// Raw scope selector (`portfolio` | `project:<name>`); defaults to portfolio.
    pub scope: Option<String>,
}

/// The resolved digest scope.
///
/// Why: distinguishes the whole-portfolio narrative from a single-project one so
/// the handler can 404 an unknown project and narrow the snapshot accordingly.
/// What: [`Self::Portfolio`] or [`Self::Project`] carrying the project name.
/// Test: `parse_scope_variants`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestScope {
    /// The whole portfolio.
    Portfolio,
    /// One named project.
    Project(String),
}

impl DigestScope {
    /// A stable label for the response `scope` field.
    fn label(&self) -> String {
        match self {
            Self::Portfolio => "portfolio".to_string(),
            Self::Project(name) => format!("project:{name}"),
        }
    }
}

/// Parse the raw `scope` query value into a [`DigestScope`].
///
/// Why: the endpoint accepts exactly `portfolio` (or absent) and `project:<name>`;
/// anything else is a client error, surfaced as a 400 rather than a silent
/// portfolio fallback.
/// What: `None`/empty/`"portfolio"` → [`DigestScope::Portfolio`]; `"project:<name>"`
/// with a non-empty name → [`DigestScope::Project`]; otherwise `Err(message)`.
/// Test: `parse_scope_variants`.
pub fn parse_scope(raw: Option<&str>) -> Result<DigestScope, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("portfolio") => Ok(DigestScope::Portfolio),
        Some(other) => {
            if let Some(name) = other.strip_prefix("project:") {
                let name = name.trim();
                if name.is_empty() {
                    return Err("scope 'project:' requires a project name".to_string());
                }
                Ok(DigestScope::Project(name.to_string()))
            } else {
                Err(format!(
                    "invalid scope '{other}'; expected 'portfolio' or 'project:<name>'"
                ))
            }
        }
    }
}

/// Response body for `GET /api/v1/manager/digest`.
///
/// Why: DOC-36 §3.2 + #2580 require the response to carry BOTH the narrative and
/// the deterministic totals it was derived from, and to mark clearly whether the
/// prose is LLM-authored or the deterministic fallback. Consumers read `status`
/// for authoritative numbers and never depend on the model for counts.
/// What: the resolved `scope`, a `generated_by` marker, the optional `model` (LLM
/// path only), the `narrative` prose, the deterministic `status` snapshot, and —
/// on degrade — a typed `error` code + actionable `message`.
/// Test: HTTP coverage in `tests/manager_inference.rs`.
#[derive(Debug, Serialize)]
pub struct DigestResponse {
    /// The resolved scope label (`portfolio` | `project:<name>`).
    pub scope: String,
    /// `"llm"` when model-authored, `"deterministic_fallback"` otherwise.
    pub generated_by: &'static str,
    /// The model slug that authored the narrative (LLM path only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The narrative prose (LLM-authored or the deterministic templated fallback).
    pub narrative: String,
    /// The deterministic rollup the narrative was derived from — authoritative
    /// numbers, independent of the model.
    pub status: PortfolioStatusResponse,
    /// Typed error code on degrade (`inference_unavailable` | `inference_failed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Actionable operator message on degrade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Build a clearly-marked deterministic narrative from the status snapshot.
///
/// Why: the DOC-16 D1 fallback — a templated bullet list from `/status`, used
/// verbatim when no provider is configured or the call fails. It must be
/// self-evidently NOT model prose (so a reader never mistakes it for reasoning)
/// while still conveying the headline portfolio state.
/// What: renders a fixed-format bullet list of the session / Deliverable /
/// Milestone histograms and the most-recent activity, prefixed with an explicit
/// "deterministic fallback" marker line.
/// Test: `deterministic_narrative_marks_fallback`.
pub fn deterministic_narrative(scope: &str, status: &PortfolioStatusResponse) -> String {
    let t = &status.totals;
    let last = status
        .totals
        .last_activity_at
        .map(|ts| ts.to_rfc3339())
        .unwrap_or_else(|| "none".to_string());
    format!(
        "[deterministic fallback — no inference provider configured] {scope} rollup:\n\
         - Projects: {projects}\n\
         - Sessions: {active} active, {provisioning} provisioning, {stopped} stopped, \
         {errored} errored ({sessions_total} total)\n\
         - Deliverables: {in_progress} in progress, {blocked} blocked, {complete} complete, \
         {delivered} delivered, {shipped} shipped ({deliverables_total} total)\n\
         - Milestones: {m_in_progress} in progress, {m_complete} complete, {m_shipped} shipped \
         ({milestones_total} total)\n\
         - Most recent activity: {last}",
        projects = status.project_count,
        active = t.sessions.active,
        provisioning = t.sessions.provisioning,
        stopped = t.sessions.stopped,
        errored = t.sessions.errored,
        sessions_total = t.sessions.total,
        in_progress = t.deliverables.in_progress,
        blocked = t.deliverables.blocked,
        complete = t.deliverables.complete,
        delivered = t.deliverables.delivered,
        shipped = t.deliverables.shipped,
        deliverables_total = t.deliverables.total,
        m_in_progress = t.milestones.in_progress,
        m_complete = t.milestones.complete,
        m_shipped = t.milestones.shipped,
        milestones_total = t.milestones.total,
    )
}

/// Build the LLM prompt for the digest: a grounded system persona + the snapshot.
///
/// Why: the narrative must be grounded strictly in the supplied deterministic
/// snapshot (no invented state), so the system message pins the read-only
/// portfolio-manager persona and the user message carries the snapshot as JSON.
/// Keeping this a pure function makes the prompt testable without a live model and
/// keeps the handler thin.
/// What: returns a two-message history — a system instruction and a user message
/// embedding the scope label plus the compact-JSON [`PortfolioStatusResponse`],
/// trimmed by [`fit_user_message`] so the whole prompt fits `budget_tokens`.
/// Test: `build_digest_messages_grounds_on_snapshot`,
/// `an_oversize_portfolio_fits_the_budget_with_a_dropped_line_13624`.
pub fn build_digest_messages(
    scope: &str,
    status: &PortfolioStatusResponse,
    budget_tokens: usize,
) -> Vec<ChatMessage> {
    let system = "You are the read-only portfolio manager for a software developer running \
         many coding sessions across multiple projects. Given a deterministic status \
         snapshot, write a concise (3-6 sentence) plain-prose narrative of what is going \
         on right now: what has momentum, what is blocked or needs attention, and where \
         activity is concentrated. Use ONLY the numbers in the snapshot — never invent \
         projects, sessions, or counts. Do not use bullet lists or headings; write flowing \
         prose. Do not suggest mutating actions.";
    // #13624: cap the prompt; the snapshot was uncapped pretty JSON.
    let user = fit_user_message(scope, status, system.len(), budget_tokens);
    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

/// `GET /api/v1/manager/digest?scope=portfolio|project:<name>` handler.
///
/// Why: the curl-first (§4) digest surface. It composes the deterministic rollup,
/// narrows it to scope, and asks the configured adapter for one grounded
/// narrative — degrading to the deterministic templated fallback (clearly marked)
/// with a typed status code whenever inference is unavailable or fails.
/// What: parses `scope` (400 on malformed), loads the snapshot via
/// [`load_portfolio_status`], narrows to a single project (404 if unknown) or the
/// whole portfolio, then resolves the inference seam: on success issues ONE
/// [`trusty_common::inference::InferenceAdapter::chat`] and returns 200 with the
/// prose + snapshot; on no-provider returns 503 + fallback; on an empty/failed
/// call returns 502 + fallback. Never logs prompt/response text (privacy).
/// Test: HTTP coverage in `tests/manager_inference.rs`.
pub async fn manager_digest_route(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<DigestQuery>,
) -> impl IntoResponse {
    // #6288: the body is shared with `mpm.manager.digest`. The status this
    // route renders comes from the outcome, so 200/503/502 are unchanged.
    match digest_op(&state, query).await {
        Ok(outcome) => (outcome.http_status(), Json(outcome.into_body())).into_response(),
        // These three have always been plain-text bodies; `detail` keeps them so.
        Err(e) => (e.status(), e.detail()).into_response(),
    }
}

/// What one digest call produced, and how the two transports render it.
///
/// Why this is an OUTCOME rather than three `Result` arms: the 503 and 502 legs
/// are not empty refusals — each carries a complete [`DigestResponse`] with the
/// deterministic narrative and the full rollup, which is the entire point of
/// DOC-16 D1's degrade contract. A JSON-RPC error frame is `{code, message}`
/// and cannot carry a body, so turning those two into RPC errors would DROP the
/// numbers the caller asked for. Over the socket all three are results, and the
/// `error` field already on [`DigestResponse`] (`None` /
/// `"inference_unavailable"` / `"inference_failed"`) is what distinguishes
/// them — the same field an HTTP caller reads. Only the three genuinely empty
/// refusals (bad scope, unknown project, store read failed) are errors, and
/// those are [`DaemonError`]s on both transports.
/// Test: `parity_manager_digest_agrees_across_transports` drives the
/// no-provider leg through both transports and compares the whole body.
#[derive(Debug)]
pub enum DigestOutcome {
    /// A provider answered; `generated_by` is the LLM (HTTP 200).
    Generated(DigestResponse),
    /// No provider is configured; the deterministic fallback (HTTP 503).
    Unavailable(DigestResponse),
    /// A configured provider was called and failed; the fallback (HTTP 502).
    Failed(DigestResponse),
}

impl DigestOutcome {
    /// The status the HTTP route answers with, unchanged from before #6288.
    fn http_status(&self) -> StatusCode {
        match self {
            Self::Generated(_) => StatusCode::OK,
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Failed(_) => StatusCode::BAD_GATEWAY,
        }
    }

    /// The body, which is identical on both transports.
    pub fn into_body(self) -> DigestResponse {
        match self {
            Self::Generated(b) | Self::Unavailable(b) | Self::Failed(b) => b,
        }
    }
}

/// [`manager_digest_route`]'s body, with no transport in it (#6288 slice 5).
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] on a malformed `scope`;
/// [`DaemonError::NotFound`] when a project scope names no registered project;
/// [`DaemonError::Internal`] when a store read fails.
///
/// Test: `parity_manager_digest_agrees_across_transports`,
/// `rpc_manager_digest_rejects_a_malformed_scope`,
/// `rpc_manager_digest_unknown_project_is_not_found`,
/// `a_200_project_portfolio_gets_an_llm_digest_13624`,
/// `a_failed_digest_call_logs_the_prompt_size_13624`,
/// `a_32k_context_clamps_the_budget_and_trims_the_prompt_13738`.
pub async fn digest_op(
    state: &Arc<DaemonState>,
    query: DigestQuery,
) -> Result<DigestOutcome, DaemonError> {
    let scope = parse_scope(query.scope.as_deref()).map_err(DaemonError::InvalidRequest)?;

    let full = load_portfolio_status(state).await?;

    // Narrow to scope, reusing the per-project rollups verbatim (never re-derived).
    let scoped = match &scope {
        DigestScope::Portfolio => full,
        DigestScope::Project(name) => {
            match full.projects.iter().find(|p| &p.project_name == name) {
                Some(p) => rollup_of(vec![p.clone()]),
                None => {
                    return Err(DaemonError::NotFound(format!(
                        "project '{name}' is not registered"
                    )));
                }
            }
        }
    };

    let scope_label = scope.label();

    // Resolve a live adapter; no provider → deterministic fallback (503).
    let (model, adapter) = match state.manager_state().inference().resolve_for_digest() {
        Ok(pair) => pair,
        Err(unavailable) => {
            return Ok(DigestOutcome::Unavailable(DigestResponse {
                scope: scope_label.clone(),
                generated_by: GENERATED_BY_FALLBACK,
                model: None,
                narrative: deterministic_narrative(&scope_label, &scoped),
                status: scoped,
                error: Some("inference_unavailable".to_string()),
                message: Some(unavailable.to_string()),
            }));
        }
    };

    // Issue exactly ONE chat call; any failure degrades to the fallback (502).
    // #13738: never above the digest model's context minus the reply's max_tokens.
    let budget = effective_budget(
        state.manager_state().digest_prompt_budget_tokens(),
        adapter.context_window(&model),
        DIGEST_MAX_TOKENS as usize,
    );
    let messages = build_digest_messages(&scope_label, &scoped, budget);
    // #13624 AC4: measured once so a failed call can log the size it sent.
    let prompt_bytes: usize = messages
        .iter()
        .map(|m| m.content.as_deref().unwrap_or_default().len())
        .sum();
    let mut request = ChatRequest::new(model.clone(), messages);
    request.max_tokens = Some(DIGEST_MAX_TOKENS);
    request.temperature = Some(MANAGER_TEMPERATURE);

    // #13490: bound the call; a stalled provider degrades to the 502 fallback.
    match tokio::time::timeout(DIGEST_CHAT_TIMEOUT, adapter.chat(&request)).await {
        Ok(Ok(response)) => match response.first_text().filter(|t| !t.trim().is_empty()) {
            Some(narrative) => Ok(DigestOutcome::Generated(DigestResponse {
                scope: scope_label,
                generated_by: GENERATED_BY_LLM,
                model: Some(model),
                narrative,
                status: scoped,
                error: None,
                message: None,
            })),
            None => {
                // #13490: name the cause (e.g. `length`); never the response text.
                let finish_reason = response
                    .choices
                    .first()
                    .and_then(|c| c.finish_reason.as_deref())
                    .unwrap_or("none");
                tracing::warn!(
                    finish_reason = %finish_reason,
                    "manager digest got an empty narrative; using the deterministic fallback"
                );
                Ok(digest_call_failed(
                    scope_label,
                    scoped,
                    "provider returned an empty narrative",
                ))
            }
        },
        Ok(Err(e)) => {
            // #13624 AC4: the prompt size and budget tell a context overflow
            // apart from a transport or provider failure.
            tracing::warn!(
                prompt_bytes,
                prompt_tokens_est = estimate_tokens(prompt_bytes),
                budget_tokens = budget,
                "manager digest inference call failed: {e}"
            );
            Ok(digest_call_failed(
                scope_label,
                scoped,
                "inference call failed",
            ))
        }
        Err(_elapsed) => {
            tracing::warn!("manager digest inference call exceeded {DIGEST_CHAT_TIMEOUT:?}");
            Ok(digest_call_failed(
                scope_label,
                scoped,
                "inference call timed out",
            ))
        }
    }
}

/// Build the 502 degrade response when the adapter is present but the call fails.
///
/// Why: DOC-16 D1's "deterministic fallback on failure" — a configured provider
/// that errors (network, upstream 5xx, empty body) must still return the numbers
/// and a clearly-marked deterministic narrative, distinct (502) from the
/// no-provider 503 case.
/// What: renders a [`DigestResponse`] with the fallback narrative + an
/// `inference_failed` error code, as [`DigestOutcome::Failed`] — which the HTTP
/// route still answers with `502` (#6288 moved the status out of this function
/// and onto the outcome; the body is byte-identical).
/// Test: HTTP coverage in `tests/manager_inference.rs`.
fn digest_call_failed(
    scope_label: String,
    status: PortfolioStatusResponse,
    reason: &str,
) -> DigestOutcome {
    DigestOutcome::Failed(DigestResponse {
        scope: scope_label.clone(),
        generated_by: GENERATED_BY_FALLBACK,
        model: None,
        narrative: deterministic_narrative(&scope_label, &status),
        status,
        error: Some("inference_failed".to_string()),
        message: Some(format!(
            "{reason}; returning the deterministic rollup — see GET /api/v1/manager/status"
        )),
    })
}

#[cfg(test)]
#[path = "digest_tests.rs"]
mod tests;
