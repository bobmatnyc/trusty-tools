//! A tm-managed session id (#12518): one id for a tm pane across a tcode
//! restart.
//!
//! Why: tm exports `TM_MANAGED_SESSION_ID` into the pane that runs
//! `tcode run-task`, but tcode minted a fresh UUIDv4 for every session, so a
//! restarted daemon could never be told "this is the same session". The
//! design is `docs/design/tc-durable-session-design.md`, section 1.
//! What: the parse rule both sides share ([`parse_managed_session_id`](crate::session::managed_id::parse_managed_session_id)), the
//! client's env read ([`managed_session_id_from_env_value`](crate::session::managed_id::managed_session_id_from_env_value)) and echo check
//! ([`check_managed_echo`](crate::session::managed_id::check_managed_echo)), and the adopt guards `task.run` and
//! `session.create` run on a known id (`check_adopt_guards`). The daemon
//! never reads the env var: env tiers resolve in the client.
//! Test: `session::managed_id::tests::*`,
//! `task::protocol::tests::task_run_managed_session_id_survives_a_registry_restart`.

use crate::binding::ProjectBinding;
use crate::jsonrpc::RpcError;

use super::Session;

/// The env var tm exports into a managed pane (`trusty-mpm` `runtime/tcode.rs`).
pub const MANAGED_SESSION_ID_ENV: &str = "TM_MANAGED_SESSION_ID";

/// Why a managed session id was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ManagedSessionIdError {
    /// The value is not a UUID.
    #[error("managed_session_id `{raw}` is not a UUID")]
    NotUuid {
        /// The value as received.
        raw: String,
    },
    /// The daemon answered with a different session id than the one sent.
    #[error(
        "the daemon returned session `{returned}` but {MANAGED_SESSION_ID_ENV} is `{sent}`; \
         the daemon does not honour managed_session_id (too old?), so the run is not under \
         the managed id"
    )]
    EchoMismatch {
        /// The id this client sent.
        sent: String,
        /// The id the daemon returned.
        returned: String,
    },
}

/// Parse a managed session id into its canonical form.
///
/// Why: the id becomes a registry key and, from S2, a `tcsess:<id>` memory
/// tag, so only a UUID is accepted; both client and daemon use this one rule.
/// What: trims, parses as a UUID (any form `uuid` accepts), and returns the
/// lower-case hyphenated form.
/// Test: `session::managed_id::tests::parse_normalises_and_rejects`.
pub fn parse_managed_session_id(raw: &str) -> Result<String, ManagedSessionIdError> {
    uuid::Uuid::parse_str(raw.trim())
        .map(|id| id.hyphenated().to_string())
        .map_err(|_| ManagedSessionIdError::NotUuid {
            raw: raw.to_string(),
        })
}

/// Read a managed id from the value of [`MANAGED_SESSION_ID_ENV`].
///
/// Why: `tcode run-task` sends the pane's managed id; an unset or blank
/// variable means "not managed", which keeps today's behaviour.
/// What: `None` or blank gives `Ok(None)`; otherwise
/// [`parse_managed_session_id`].
/// Test: `cli::run_task::tests::managed_session_id_is_read_from_the_env_value`,
/// `cli::run_task::tests::managed_session_id_rejects_a_malformed_env_value`.
pub fn managed_session_id_from_env_value(
    raw: Option<&str>,
) -> Result<Option<String>, ManagedSessionIdError> {
    match raw {
        Some(value) if !value.trim().is_empty() => parse_managed_session_id(value).map(Some),
        _ => Ok(None),
    }
}

/// Refuse a daemon answer that is not under the managed id the client sent.
///
/// Why: an old daemon ignores the unknown field and mints a random id; the
/// pane would then run under an id tm does not know (rolling-deploy guard).
/// What: `sent: None` always passes; otherwise `returned` must equal `sent`.
/// Test: `cli::run_task::tests::run_task_fails_when_the_daemon_echoes_a_different_session_id`.
pub fn check_managed_echo(sent: Option<&str>, returned: &str) -> Result<(), ManagedSessionIdError> {
    match sent {
        Some(sent) if sent != returned => Err(ManagedSessionIdError::EchoMismatch {
            sent: sent.to_string(),
            returned: returned.to_string(),
        }),
        _ => Ok(()),
    }
}

/// Parse the optional `managed_session_id` request param of `method`.
/// A malformed value is `-32003 invalid_argument`.
/// Test: `task::protocol::tests::task_run_rejects_a_malformed_managed_session_id`.
pub(crate) fn parse_param(raw: Option<&str>, method: &str) -> Result<Option<String>, RpcError> {
    raw.map(|raw| {
        parse_managed_session_id(raw)
            .map_err(|e| RpcError::invalid_argument(format!("{method}: {e}")))
    })
    .transpose()
}

/// The agent shape a request states explicitly. An omitted flag states none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShapeRequest {
    /// The request does not state a shape.
    Unstated,
    /// `task.run` `no_delegate: true`: a single-agent run.
    Solo,
    /// `session.create` `delegate: true`: the delegating PM.
    Delegating,
}

/// The guards a reused or adopted session runs before a call may use it.
///
/// Why: a session's binding, workstream and agent shape are persisted at
/// creation and authoritative (PR #3189, DOC-48 §4.1, #8184); a call that ran
/// against different values would diverge from what `session.status` reports.
/// What: `project` (when the call named one) must restate the session's root;
/// `workstream_id` must restate its workstream; an explicitly stated shape must
/// match. `task.run`'s strict `session_id` arm and both managed-id arms share it.
/// Test: `task::protocol::tests::task_run_session_id_with_mismatched_project_is_rejected`,
/// `task::protocol::tests::task_run_no_delegate_against_a_delegating_session_is_rejected`,
/// `task::protocol::tests::task_run_managed_session_id_adopt_keeps_the_project_guard`,
/// `session::managed_id::tests::adopt_refuses_delegate_on_a_solo_session`.
pub(crate) fn check_adopt_guards(
    method: &str,
    existing: &Session,
    project: Option<&ProjectBinding>,
    workstream_id: Option<&str>,
    shape: ShapeRequest,
) -> Result<(), RpcError> {
    let id = &existing.id;
    // HIGH finding (code-critic, PR #3189): a session's persisted binding is
    // authoritative once created.
    if let Some(binding) = project
        && existing.binding.root() != binding.root()
    {
        return Err(RpcError::invalid_argument(format!(
            "{method}: project `{}` does not match session `{id}`'s existing binding \
             `{}` — a session's persisted binding is authoritative; project may only \
             restate it, not change it",
            binding
                .label()
                .unwrap_or_else(|| "<projectless>".to_string()),
            existing
                .binding
                .label()
                .unwrap_or_else(|| "<projectless>".to_string()),
        )));
    }
    // (Issue #3298, DOC-48 §4.1 AC-1.3) the workstream is authoritative too.
    crate::workstreams::protocol::check_workstream_immutable(
        existing.workstream_id,
        workstream_id,
        method,
    )?;
    // (#8184) the agent shape is immutable once set.
    match shape {
        ShapeRequest::Solo if !existing.no_delegate => Err(RpcError::invalid_argument(format!(
            "{method}: no_delegate does not match session `{id}`'s own delegating shape \
             — a session's agent shape is persisted at creation and authoritative; \
             create a session with `delegate: false` for a single-agent run"
        ))),
        ShapeRequest::Delegating if existing.no_delegate => {
            Err(RpcError::invalid_argument(format!(
                "{method}: delegate does not match session `{id}`'s own solo shape \
                 — a session's agent shape is persisted at creation and authoritative"
            )))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "managed_id_tests.rs"]
mod tests;
