//! The client boundary a handoff dispatches through (#11650, slice 3c).
//!
//! Why: tests must never reach a real tm daemon or tcode, so the two targets
//! sit behind small traits; the flow in `super` only sees [`TmClient`] and
//! [`TcClient`].
//! What:
//! - [`CallError`] — every failure says whether anything could have reached
//!   the target ([`CallError::Unknown`]) or not ([`CallError::NotSent`]).
//! - [`StdioTm`] — trusty-mpm through `tm serve --stdio`, the MCP bridge the
//!   `dispatch_task` tool already drives with [`StdioMcpClient`]
//!   (`session_new`, `session_activity`, `session_send`).
//! - [`connect_stdio`] — spawn and handshake one stdio MCP server (#12453 M22).
//! - [`UdsTc`] — trusty-code's `task.run` on the running `tcode serve`
//!   daemon's socket, with trusty-code's own [`UdsRpcClient`]. No daemon is
//!   started here; a missing daemon is a `NotSent` failure.
//! - #13648: tc `task.run` carries the handoff's `managed_session_id`, and
//!   [`TcClient::session_exists`] reads the session before a replay:
//!   `session.status`, then `session.create` in the handoff's project when
//!   tcode's boot project does not hold it. Only the replay calls
//!   `session.create`; a status, result or finish read never creates a
//!   session (`super::status::read_tc`). See #13648
//! - #12797: the cancel calls — tm `session_stop` ([`StdioTm::session_stop`])
//!   and tc `session.cancel` ([`UdsTc::session_cancel`]).
//!
//! Test: `super::tests::client_tests` for the result decoding; the flow
//! through fakes in `super::tests::flow_tests`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use trusty_code::tui_client::EngineError;
use trusty_code::tui_client::uds_rpc::UdsRpcClient;
use trusty_common::uds::rpc::UdsRpcError;

use crate::plugins::stdio_mcp::StdioMcpClient;

/// A failed call to a handoff target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// Nothing reached the target, or the target refused the request.
    NotSent(String),
    /// The request may have reached the target; its effect is not known.
    Unknown(String),
}

/// What tm reports about a recorded durable session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmSessionState {
    /// Provisioning or active: the task can be sent into it.
    Live,
    /// The record is gone, decommissioned or deleted. It cannot come back.
    Gone { reason: String },
    /// Stopped or errored: the record still exists and is resumable.
    Parked { state: String },
}

/// The tm (trusty-mpm) operations a handoff needs.
#[async_trait]
pub trait TmClient: Send + Sync {
    /// Create a durable managed session in `repo` that starts on `task`;
    /// returns its managed session id.
    async fn session_new(&self, repo: &Path, task: &str) -> Result<String, CallError>;
    /// Read a recorded session's state. Read-only.
    async fn session_state(&self, id: &str) -> Result<TmSessionState, CallError>;
    /// Send `text` into session `id`, submitted with Enter.
    async fn session_send(&self, id: &str, text: &str) -> Result<(), CallError>;
}

/// The tc (trusty-code) operations a handoff needs.
#[async_trait]
pub trait TcClient: Send + Sync {
    /// Call `task.run`, with `managed_session_id` when given (#13648);
    /// returns the `session_id` it answers with.
    async fn task_run(
        &self,
        task: &str,
        project: Option<&Path>,
        managed_session_id: Option<&str>,
    ) -> Result<String, CallError>;
    /// #13648: whether tcode holds a run under managed session `id`, live or
    /// restored from trusty-memory in `project`. Called before a replay only;
    /// a session it finds empty is run by the replay's `task.run` under the
    /// same id. Sends no run, so every failure is `NotSent`.
    async fn session_exists(
        &self,
        id: &str,
        project: Option<&Path>,
        task: &str,
    ) -> Result<bool, CallError>;
}

/// tcode's `session_not_found` code (`trusty_code::jsonrpc::error`).
pub(crate) const TC_SESSION_NOT_FOUND: i32 = -32007;

/// tcode's retryable `session_restore_unavailable` code: trusty-memory could
/// not be read, so a managed session was neither restored nor minted (#12518).
const TC_RESTORE_UNAVAILABLE: i32 = -32011;

/// tcode's status word for a session that has never run.
const TC_CREATED: &str = "created";

/// #13648: whether a `session.status` answer holds a run. Only `created`
/// does not; an answer with no status word counts as a run, so it is never
/// run a second time.
/// Test: `super::tests::restart_tests::with_no_record_a_status_read_sends_nothing_more_and_the_replay_runs_once`.
fn has_run(session: &Value) -> bool {
    session.get("status").and_then(Value::as_str) != Some(TC_CREATED)
}

/// #13648: whether a `session.create` answer, sent after `session.status`
/// missed, is a session tcode just minted: `running`, as real tcode's mint
/// replies, or `created`. A restored session is never either. An answer
/// with no status word is not a mint, so it is never run a second time.
/// Test: `super::tests::restart_tests::a_read_then_an_allowed_retry_of_an_outcome_unknown_key_runs_the_task_once`.
fn just_minted(session: &Value) -> bool {
    matches!(
        session.get("status").and_then(Value::as_str),
        Some("running" | TC_CREATED)
    )
}

/// #13648: the refusal text for tcode's `-32011`, naming the retry.
fn memory_refusal(method: &str, message: &str) -> CallError {
    CallError::NotSent(format!(
        "not dispatched: tcode {method} refused because trusty-memory is unavailable \
         (retryable {TC_RESTORE_UNAVAILABLE}: {message}); retry with the same key"
    ))
}

/// trusty-mpm over `tm serve --stdio`, spawned on first use.
pub struct StdioTm {
    program: String,
    client: Mutex<Option<StdioMcpClient>>,
}

impl StdioTm {
    /// A client that runs `program serve --stdio` (normally `tm`) when first
    /// called. Construction spawns nothing.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            client: Mutex::new(None),
        }
    }

    /// Call one tm tool. A failure before the request is written is
    /// `NotSent`; a JSON-RPC error answer is `NotSent`; anything else after
    /// the write (timeout, EOF) is `Unknown`.
    // #12797: crate-visible for the read-only `--status` call.
    pub(super) async fn call(&self, tool: &str, args: Value) -> Result<ToolAnswer, CallError> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            *guard = Some(connect_stdio(&self.program, &["serve", "--stdio"], "tm").await?);
        }
        let Some(client) = guard.as_mut() else {
            return Err(CallError::NotSent("tm client unavailable".into()));
        };
        match client.call_tool(tool, args).await {
            Ok(result) => Ok(ToolAnswer::from_result(&result)),
            // `extract_result` renders a JSON-RPC error object this way.
            Err(e) if e.to_string().starts_with("JSON-RPC error") => {
                Err(CallError::NotSent(format!("tm {tool}: {e:#}")))
            }
            Err(e) => Err(CallError::Unknown(format!("tm {tool}: {e:#}"))),
        }
    }
}

impl StdioTm {
    /// Stop tm session `id` with `session_stop`.
    ///
    /// Why: #12797 — the cancel of a tm handoff. tm keeps the session's
    /// record and workspace, so it stays resumable with `tm session resume`.
    /// What: a tool error answer is `NotSent`; any JSON answer is a stop.
    /// Test: `handoff_cancel_stops_a_tm_session_once` (`tests/handoff_cli.rs`).
    pub(crate) async fn session_stop(&self, id: &str) -> Result<(), CallError> {
        match self
            .call("session_stop", json!({ "session_id": id }))
            .await?
        {
            ToolAnswer::Error(text) => Err(CallError::NotSent(format!("tm session_stop: {text}"))),
            ToolAnswer::Json(_) => Ok(()),
        }
    }
}

/// Spawn `program args…` and complete the MCP handshake; every failure is
/// `NotSent`, since no tool call was written.
// #12453 M22: shared by the tm and Architect clients.
pub(crate) async fn connect_stdio(
    program: &str,
    args: &[&str],
    label: &str,
) -> Result<StdioMcpClient, CallError> {
    let mut client = StdioMcpClient::spawn(program, args, env!("CARGO_PKG_NAME"))
        .await
        .map_err(|e| {
            CallError::NotSent(format!(
                "cannot start `{program} {}`: {e:#}",
                args.join(" ")
            ))
        })?;
    client
        .initialize()
        .await
        .map_err(|e| CallError::NotSent(format!("{label} MCP handshake failed: {e:#}")))?;
    Ok(client)
}

#[async_trait]
impl TmClient for StdioTm {
    async fn session_new(&self, repo: &Path, task: &str) -> Result<String, CallError> {
        let args = json!({
            "repo_url": repo.display().to_string(),
            "ref": "HEAD",
            "task": task,
            "ephemeral": false,
        });
        match self.call("session_new", args).await? {
            ToolAnswer::Error(text) => Err(CallError::NotSent(format!("tm session_new: {text}"))),
            ToolAnswer::Json(v) => v
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(CallError::Unknown(
                    "tm session_new answered without a session id".into(),
                )),
        }
    }

    async fn session_state(&self, id: &str) -> Result<TmSessionState, CallError> {
        let args = json!({ "session_id": id, "lines": 1 });
        let answer = match self.call("session_activity", args).await {
            // A read: no side effect can be in doubt.
            Err(CallError::Unknown(e)) => return Err(CallError::NotSent(e)),
            other => other?,
        };
        Ok(decode_session_state(answer)?)
    }

    async fn session_send(&self, id: &str, text: &str) -> Result<(), CallError> {
        let args = json!({ "session_id": id, "text": text });
        match self.call("session_send", args).await? {
            ToolAnswer::Error(text) => Err(CallError::NotSent(format!("tm session_send: {text}"))),
            ToolAnswer::Json(v) => match v.get("sent").and_then(Value::as_bool) {
                Some(true) => Ok(()),
                _ => Err(CallError::Unknown(format!(
                    "tm session_send did not confirm submission (submit_state {})",
                    v.get("submit_state").unwrap_or(&Value::Null)
                ))),
            },
        }
    }
}

/// One decoded MCP `tools/call` result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ToolAnswer {
    /// `isError: true`; the first text frame.
    Error(String),
    /// The first text frame parsed as JSON (`Null` when it is not JSON).
    Json(Value),
}

impl ToolAnswer {
    /// Decode `{"content":[{"type":"text","text":…}],"isError":…}`.
    /// Test: `super::tests::client_tests::tool_answers_decode`.
    pub(crate) fn from_result(result: &Value) -> Self {
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Self::Error(text.to_string());
        }
        Self::Json(serde_json::from_str(text).unwrap_or(Value::Null))
    }
}

/// Map a `session_activity` answer onto a [`TmSessionState`].
///
/// What: tm's "session not found" error, and the terminal states
/// `decommissioned` and `deleted`, are [`TmSessionState::Gone`]; `stopped`
/// and `errored` are [`TmSessionState::Parked`]; any other state is live. Any
/// other error is `NotSent`.
/// Test: `super::tests::client_tests::session_states_decode`.
pub(crate) fn decode_session_state(answer: ToolAnswer) -> Result<TmSessionState, CallError> {
    match answer {
        // trusty-mpm `ManagedError::SessionNotFound` renders this way.
        ToolAnswer::Error(text) if text.starts_with("session not found") => {
            Ok(TmSessionState::Gone { reason: text })
        }
        ToolAnswer::Error(text) => Err(CallError::NotSent(format!("tm session_activity: {text}"))),
        ToolAnswer::Json(v) => match v.get("state").and_then(Value::as_str) {
            Some(s @ ("decommissioned" | "deleted")) => Ok(TmSessionState::Gone {
                reason: format!("tm reports the session {s}"),
            }),
            Some(s @ ("stopped" | "errored")) => Ok(TmSessionState::Parked {
                state: s.to_string(),
            }),
            Some(_) => Ok(TmSessionState::Live),
            None => Err(CallError::NotSent(
                "tm session_activity answered without a state".into(),
            )),
        },
    }
}

/// trusty-code's `task.run` over the `tcode serve` socket.
pub struct UdsTc {
    /// The socket, or why it could not be resolved; the error is returned by
    /// the first call, so a tm handoff never fails on it.
    socket: Result<PathBuf, CallError>,
}

impl UdsTc {
    /// A client for `socket`.
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: Ok(socket.into()),
        }
    }

    /// A client for the shared `tcode serve` socket
    /// (`trusty_code::serve::uds::socket_path`). Dials nothing.
    pub fn shared() -> Self {
        Self {
            socket: trusty_code::serve::uds::socket_path()
                .map_err(|e| CallError::NotSent(format!("cannot resolve the tcode socket: {e:#}"))),
        }
    }

    /// The socket, or why it could not be resolved.
    // #12797: `--status` reads `session.status` on the same socket.
    pub(super) fn socket(&self) -> Result<std::path::PathBuf, CallError> {
        self.socket.clone()
    }

    /// Cancel tc session `id` with `session.cancel`.
    ///
    /// Why: #12797 — the cancel of a tc handoff.
    /// What: tcode answers once the run has stopped; errors classify as
    /// [`classify_tc_call`] does.
    /// Test: `handoff_cancel_stops_a_tc_handoff_once_and_reconciles` (`tests/handoff_cli.rs`).
    pub(crate) async fn session_cancel(&self, id: &str) -> Result<(), CallError> {
        let client = UdsRpcClient::new(self.socket.clone()?);
        client
            .call("session.cancel", json!({ "session_id": id }))
            .await
            .map(|_| ())
            .map_err(|e| classify_tc_call("session.cancel", e))
    }
}

#[async_trait]
impl TcClient for UdsTc {
    async fn task_run(
        &self,
        task: &str,
        project: Option<&Path>,
        managed_session_id: Option<&str>,
    ) -> Result<String, CallError> {
        let mut params = json!({ "task_description": task });
        if let Some(project) = project {
            params["project"] = json!(project.display().to_string());
        }
        // #13648: tcode keeps a durable record, result included, only for a
        // managed id, so the handle survives a tcode restart.
        if let Some(id) = managed_session_id {
            params["managed_session_id"] = json!(id);
        }
        let client = UdsRpcClient::new(self.socket.clone()?);
        match client.call("task.run", params).await {
            Ok(v) => v
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(CallError::Unknown(
                    "tcode task.run answered without a session_id".into(),
                )),
            Err(EngineError::Rpc {
                code: TC_RESTORE_UNAVAILABLE,
                message,
                ..
            }) => Err(memory_refusal("task.run", &message)),
            Err(e) => Err(classify_tc_call("task.run", e)),
        }
    }

    async fn session_exists(
        &self,
        id: &str,
        project: Option<&Path>,
        task: &str,
    ) -> Result<bool, CallError> {
        self.replay_lookup(id, project, task).await
    }
}

impl UdsTc {
    /// Whether tcode holds a run under managed session `id`, read before a
    /// replay of a key that is not dispatched. The replay path only: a
    /// `--status`/`--result` read or the runner's finish read never calls
    /// this (`super::status::read_tc`). See #13648
    ///
    /// Why: #13648 — after a restart tcode restores a `session.*` id only
    /// from its boot project's store, while `task.run` looks a managed id up
    /// in the request's project. A replay that read `session.status` alone
    /// would miss a run finished in the handoff's project and start a
    /// second one on it.
    /// What: `session.status`; an answer holds a run unless it is `created`.
    /// On `-32007`, `session.create` with `managed_session_id: id`, the
    /// handoff's `project` and `task`, and `delegate: true` — the delegating
    /// shape ta's `task.run` mints, which the replay's `task.run` then
    /// adopts. After the status miss, tcode answers either a session it
    /// restored from that project's store, whose status is terminal (a
    /// non-terminal one is restored as `failed`), or one it just minted,
    /// which real tcode moves to `running` before it replies. Only the mint
    /// holds no run. `-32011` is the retryable memory refusal; any other
    /// failure is `NotSent`, as no run was asked for. An answer under
    /// another id is `NotSent`: that tcode does not honour the managed id.
    /// Test: `super::tests::restart_tests::a_finished_run_survives_a_restart_in_another_project_and_never_runs_twice`,
    /// `super::tests::restart_tests::a_read_then_an_allowed_retry_of_an_outcome_unknown_key_runs_the_task_once`,
    /// `super::tests::restart_tests::another_status_error_is_not_sent_and_runs_nothing`,
    /// `super::tests::client_tests::uds_tc_reads_a_managed_session_and_names_a_memory_refusal`.
    async fn replay_lookup(
        &self,
        id: &str,
        project: Option<&Path>,
        task: &str,
    ) -> Result<bool, CallError> {
        let client = UdsRpcClient::new(self.socket.clone()?);
        match client
            .call("session.status", json!({ "session_id": id }))
            .await
        {
            Ok(session) => return Ok(has_run(&session)),
            Err(EngineError::Rpc {
                code: TC_SESSION_NOT_FOUND,
                ..
            }) => {}
            Err(EngineError::Rpc {
                code: TC_RESTORE_UNAVAILABLE,
                message,
                ..
            }) => return Err(memory_refusal("session.status", &message)),
            // A read: no side effect can be in doubt.
            Err(e) => return Err(CallError::NotSent(format!("tcode session.status: {e}"))),
        }
        let mut params = json!({ "task": task, "managed_session_id": id, "delegate": true });
        if let Some(project) = project {
            params["project"] = json!(project.display().to_string());
        }
        // Only the replay mints here, and its `task.run` follows at once
        // under the same id; a read never calls `session.create`.
        // See #13648
        let session = match client.call("session.create", params).await {
            Ok(session) => session,
            Err(EngineError::Rpc {
                code: TC_RESTORE_UNAVAILABLE,
                message,
                ..
            }) => return Err(memory_refusal("session.create", &message)),
            Err(e) => return Err(CallError::NotSent(format!("tcode session.create: {e}"))),
        };
        match session.get("id").and_then(Value::as_str) {
            Some(answered) if answered == id => Ok(!just_minted(&session)),
            answered => Err(CallError::NotSent(format!(
                "tcode session.create answered session `{}`, not managed session `{id}`; \
                 this tcode does not honour managed_session_id (too old?)",
                answered.unwrap_or("<none>")
            ))),
        }
    }
}

/// `NotSent` for a dial or encode failure and for the daemon's own error
/// answer; `Unknown` for a failure after the request may have been written.
/// #12797: `method` names the call in the text, so `session.cancel` shares it.
/// Test: `super::tests::client_tests::tc_errors_classify`.
pub(crate) fn classify_tc_call(method: &str, e: EngineError) -> CallError {
    let text = e.to_string();
    match e {
        EngineError::Rpc { .. } => CallError::NotSent(format!("tcode {method}: {text}")),
        EngineError::Transport { source, .. }
            if matches!(
                *source,
                UdsRpcError::Dial { .. } | UdsRpcError::Encode { .. }
            ) =>
        {
            CallError::NotSent(format!("tcode {method}: {text}"))
        }
        _ => CallError::Unknown(format!("tcode {method}: {text}")),
    }
}
