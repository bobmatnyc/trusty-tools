//! POST /api/v1/sessions/managed/{id}/settle (#13708).
//!
//! Why: a launch that meets an `Active` record holding its name asks the
//! daemon to judge that record now instead of waiting for the next reap tick.
//! What: [`router`] registers the route; [`settle_core`] is its body, also
//! served over the socket as `mpm.managed.settle`. It only ever marks a record
//! whose tmux session is proven gone; no tmux session is created or killed.
//! Test: `session_manager/tmux_gone_tests.rs`; `managed_settle_parity`.

use std::sync::Arc;

use axum::{
    Router,
    extract::{Path as AxumPath, State},
    response::IntoResponse,
    routing::post,
};

use super::summary::{parse_id, record_to_summary};
use crate::daemon::rpc::managed::outcome::RouteOutcome;
use crate::daemon::state::DaemonState;
use crate::session_manager::ManagedError;

/// Build the settle sub-router, merged into the daemon router by `api.rs`.
pub fn router() -> Router<Arc<DaemonState>> {
    Router::new().route("/api/v1/sessions/managed/{id}/settle", post(settle_route))
}

/// POST /api/v1/sessions/managed/{id}/settle — a thin wrapper over `settle_core`.
pub async fn settle_route(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id_str): AxumPath<String>,
) -> impl IntoResponse {
    settle_core(&state, &id_str).await
}

/// Answer 200 with the `stopped` summary when the session is proven gone.
///
/// What: [`DaemonState::settle_dead_managed_session`]; 404 for an unknown id,
/// 409 for a session not proven gone, 503 when tmux cannot be read, 500 for a
/// store failure. Every non-200 leaves the record unchanged.
/// Test: `a_failed_tmux_probe_never_frees_the_name_13708`.
pub(crate) async fn settle_core(state: &Arc<DaemonState>, id_str: &str) -> RouteOutcome {
    let id = match parse_id(id_str) {
        Ok(id) => id,
        Err((code, msg)) => return RouteOutcome::text(code.as_u16(), msg),
    };
    match state.settle_dead_managed_session(&id).await {
        Ok(record) => RouteOutcome::ok(&record_to_summary(&record)),
        Err(ManagedError::SessionNotFound(_)) => {
            RouteOutcome::text(404, format!("session {id_str} not found"))
        }
        Err(ManagedError::InvalidState(_, why)) => RouteOutcome::text(409, why),
        Err(e @ ManagedError::ResumeInFlight(_)) => RouteOutcome::text(409, e.to_string()),
        Err(e @ ManagedError::TmuxUnavailable(_)) => RouteOutcome::text(503, e.to_string()),
        Err(e) => RouteOutcome::text(500, e.to_string()),
    }
}
