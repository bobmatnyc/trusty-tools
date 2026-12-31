//! Transport-neutral bodies for the legacy session registry, hook ingestion,
//! and the polled event feeds.
//!
//! Why (#6288 slice 3): every route in the `/sessions*` registry family, the
//! `/hooks` relay, and the two `/events/poll` legs is now reachable two ways —
//! `daemon::api`'s axum handler and [`super::sessions_legacy`]'s JSON-RPC
//! method. Two transports over one route must not become two implementations of
//! it: the moment a fix lands in one copy and not the other, a caller's answer
//! depends on which socket it happened to dial. So the body lives here exactly
//! once and both transports call in. Slice 2's [`super::core_ops`] made the same
//! move for the health/doctor/tmux families; this file copies that shape.
//!
//! What: one function per route, taking `&Arc<DaemonState>` plus the route's own
//! decoded arguments and returning the response type the HTTP handler used to
//! build. Nothing here names an HTTP type — no `Json`, no `StatusCode`, no
//! extractor — and nothing names a JSON-RPC type either. Failures are
//! [`DaemonError`], which both transports already know how to render
//! (`IntoResponse` for HTTP, `From<DaemonError> for RpcError` for the socket).
//!
//! Why these bodies MOVED rather than staying in `api.rs` behind a sibling
//! wrapper: `api.rs` sits on a frozen 1176-SLOC ratchet budget, and fourteen
//! extra wrappers would have pushed it over. The split ships in the PR that
//! forces it, per the SLOC-cap rule.
//!
//! ## Best-effort steps are best-effort on BOTH transports
//!
//! Three routes here do work that is deliberately allowed to fail without
//! failing the call: the tmux kill and managed-store reconcile behind
//! [`remove_session`], the pause-file write behind [`pause_session`], and the
//! tmux `send-keys` behind [`send_command`] (which reports a failed send as
//! `sent: false`, #10101). Each is handled exactly where it always was —
//! inside this one body — so the socket inherits the HTTP contract rather
//! than a second, laxer one. The failure branches that
//! DO error (an unknown id, a stopped session, an overseer block) error on both
//! transports for the same reason, because there is one `?` to hit.
//!
//! Test: `parity_sessions_list_agrees_across_transports`,
//! `parity_sessions_delete_agrees_across_transports`,
//! `parity_sessions_pause_leaves_the_same_state_on_both_transports`,
//! `parity_hooks_ingest_leaves_the_same_event_log_on_both_transports` — and the
//! rest of the `parity_*` set in `sessions_legacy_tests.rs`, which drives every
//! body here through BOTH transports and compares the answers and the state
//! each left behind.
//!
//! [`super::sessions_legacy`]: crate::daemon::rpc::sessions_legacy
//! [`super::core_ops`]: crate::daemon::rpc::core_ops
//! [`DaemonError`]: crate::daemon::error::DaemonError
//! [`remove_session`]: crate::daemon::rpc::sessions_legacy_ops::remove_session
//! [`pause_session`]: crate::daemon::rpc::sessions_legacy_ops::pause_session
//! [`send_command`]: crate::daemon::rpc::sessions_legacy_ops::send_command

use std::sync::Arc;

use crate::core::compress::CompressionLevel;
use crate::core::hook::HookEvent;
use crate::core::session::{ControlModel, Session, SessionId, SessionStatus};
use crate::daemon::api::session_start_correlation::{correlate_session_start, handle_session_end};
use crate::daemon::api::types::{
    CommandResponse, DiscoverResponse, EventsResponse, HookAcceptedResponse, OutputResponse,
    PauseResponse, ReapResponse, RegisterSessionResponse, RemoveSessionResponse,
    RenameSessionResponse, ResumeResponse, SessionsResponse, SetPidResponse,
};
use crate::daemon::api::{HookPost, RegisterSession, SessionQuery};
use crate::daemon::error::DaemonError;
use crate::daemon::services::{HookDecision, HookService, SessionService, TmuxService};
use crate::daemon::state::DaemonState;

/// Parse a UUID string into a [`SessionId`].
///
/// Why here rather than in `api.rs`: every caller is a body in this file, and
/// the refusal has to be identical on both transports — `InvalidRequest` renders
/// as HTTP 400 and as `CODE_INVALID_PARAMS` on the socket.
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] when `raw` is not a UUID.
///
/// Test: `parity_get_session_malformed_id_agrees_across_transports`.
pub fn parse_id(raw: &str) -> Result<SessionId, DaemonError> {
    uuid::Uuid::parse_str(raw)
        .map(SessionId)
        .map_err(|_| DaemonError::InvalidRequest(format!("malformed session id: {raw}")))
}

/// Result of applying an optional compression level to captured output.
///
/// Why: the command and output endpoints share the same compress-then-return
/// shape; bundling the text and stats lets one helper produce both.
/// What: the (possibly compressed) text, the byte stats, and the level as a
/// lowercase wire string (`None` when no compression was applied).
/// Test: `apply_compression_off_is_passthrough`, `apply_compression_summarise`.
pub struct CompressedOutput {
    /// The output text after compression (or unchanged when off).
    pub text: String,
    /// Byte counts before and after compression.
    pub stats: crate::core::compress::CompressionStats,
    /// Lowercase wire name of the level applied, or `None` when uncompressed.
    pub level_label: Option<String>,
}

/// Apply an optional compression level to captured pane output.
///
/// Why: [`send_command`] and [`get_output`] both accept an optional compression
/// level; doing the compress-or-passthrough decision once keeps them identical.
/// What: when `level` is `Some`, runs `compress_output` and records the level's
/// lowercase label; when `None`, returns the raw text with empty stats and no
/// label.
/// Test: `apply_compression_off_is_passthrough`, `apply_compression_summarise`.
pub fn apply_compression(level: Option<CompressionLevel>, raw: &str) -> CompressedOutput {
    match level {
        Some(level) => {
            let (text, stats) = crate::core::compress::compress_output(raw, level);
            CompressedOutput {
                text,
                stats,
                level_label: Some(compression_level_label(level)),
            }
        }
        None => CompressedOutput {
            text: raw.to_string(),
            stats: crate::core::compress::CompressionStats::default(),
            level_label: None,
        },
    }
}

/// Lowercase wire name for a [`CompressionLevel`].
///
/// Why: API responses report the applied level as a stable lowercase string,
/// matching the `snake_case` serde representation of the enum.
/// Test: `compress_level_label_matches_serde`.
pub fn compression_level_label(level: CompressionLevel) -> String {
    match level {
        CompressionLevel::Off => "off",
        CompressionLevel::Trim => "trim",
        CompressionLevel::Summarise => "summarise",
        CompressionLevel::Caveman => "caveman",
    }
    .to_string()
}

/// Default trailing-line count for a pane capture.
// #9162: `pub(crate)` so the managed output route shares the default.
pub(crate) fn default_output_lines() -> u32 {
    50
}

/// Snapshot of managed sessions, optionally project-scoped (`GET /sessions`,
/// `mpm.sessions.list`).
///
/// Test: `parity_sessions_list_agrees_across_transports`.
pub fn list_sessions(state: &Arc<DaemonState>, query: SessionQuery) -> SessionsResponse {
    let sessions = match query.project {
        Some(path) => state.list_sessions_for_project(&path),
        None => state.list_sessions(),
    };
    SessionsResponse { sessions }
}

/// Register a managed session, optionally spawning it (`POST /sessions`,
/// `mpm.sessions.register`; also `POST /api/v1/sessions/connect`,
/// `mpm.sessions.connect`).
///
/// Why spawn happens BEFORE the registry write: a failed spawn must leave the
/// registry untouched, so a refused call never leaves a half-created session
/// visible to a later list. That ordering is the contract, and it is one
/// ordering for both transports because there is one body.
///
/// # Errors
///
/// [`DaemonError`] when `workdir` was supplied and the tmux spawn failed —
/// `claude` or tmux missing (HTTP 422 / `CODE_UNPROCESSABLE`), or the tmux
/// command itself failing (HTTP 500 / `CODE_INTERNAL_ERROR`).
/// [`DaemonError::InvalidRequest`] when `tmux_socket` is combined with
/// `workdir` (#10101).
///
/// #10368: once registered, the session's `workdir` (else `project_path`)
/// checkout is registered as a project; a failure there is logged at warn and
/// never fails the call.
///
/// Test: `parity_sessions_register_agrees_across_transports`,
/// `register_and_remove_session`,
/// `a_registration_records_the_workspace_server_socket_10101`,
/// `a_socket_with_spawn_mode_is_refused_10101`,
/// `a_registered_session_registers_its_checkout_as_a_project`,
/// `a_failed_registry_write_leaves_the_session_registered_and_warns`.
pub async fn register_session(
    state: &Arc<DaemonState>,
    body: RegisterSession,
) -> Result<RegisterSessionResponse, DaemonError> {
    // #10101: spawn mode creates on the default server, so a socket naming
    // another server would record the wrong one.
    if body.workdir.is_some() && body.tmux_socket.is_some() {
        return Err(DaemonError::InvalidRequest(
            "`tmux_socket` names a session the caller created; it cannot be combined with \
             `workdir`, which spawns on the default tmux server"
                .into(),
        ));
    }
    // Derive the tmux name from the project directory (`tm-<folder>`) so the
    // registry name matches the folder-based session the CLI creates. A
    // caller-supplied `name` always wins; otherwise fall back to the UUID name.
    let project_dir = body.project_path.as_deref();
    let mut session = Session::new(
        SessionId::new(),
        body.project.clone(),
        ControlModel::Tmux,
        project_dir,
    );
    session.project_path = body.project_path.clone();
    if let Some(name) = body.name.as_deref().filter(|n| !n.is_empty()) {
        session.tmux_name = name.to_string();
    }
    if let Some(workdir) = body.workdir.as_deref() {
        // Mirror the workdir onto the session record so the dashboard and the
        // reaper see the spawn directory, not the project label. The
        // `Session::workdir` field is the per-session working directory; the
        // `project` field is a label / association.
        session.workdir = workdir.to_string_lossy().into_owned();
    }

    // Spawn mode: create the tmux host and start `claude` *before* the session
    // is registered, so a refusal leaves the registry untouched.
    if let Some(workdir) = body.workdir.as_deref() {
        TmuxService::spawn_claude(&session.tmux_name, workdir)?;
        // The session is now actively running `claude`; mark it Active so the
        // dashboard reflects reality rather than the default `Starting` state.
        session.status = SessionStatus::Active;
    }

    // #10101: a CLI launch names the workspace server it creates the PM on.
    session.tmux_socket = body.tmux_socket.clone();
    let id = session.id;
    let tmux_name = session.tmux_name.clone();
    // #10368: a session start registers its checkout, whichever client sent it.
    let checkout = body.workdir.clone().or_else(|| body.project_path.clone());
    state.register_session(session);
    if let Some(dir) = checkout {
        let _ = crate::daemon::session_project::register_seen_session_project(
            state.framework_root(),
            &dir,
        )
        .await;
    }

    // Discover the `claude` PID inside the registered tmux pane in the
    // background so the reaper can monitor process liveness. This is the
    // daemon-side counterpart of the CLI's post-launch PID capture; it does not
    // block the response, and a failure is logged, never fatal.
    crate::daemon::services::session_service::spawn_pid_capture(
        Arc::clone(state),
        id,
        tmux_name.clone(),
        body.tmux_socket, // #10101: on the session's own server
    );

    Ok(RegisterSessionResponse {
        id,
        name: tmux_name,
    })
}

/// One session's detail (`GET /sessions/{id}`, `mpm.sessions.get`).
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] for a malformed id,
/// [`DaemonError::SessionNotFound`] for an unknown one.
///
/// Test: `parity_get_session_agrees_across_transports`,
/// `parity_get_session_unknown_id_agrees_across_transports`.
pub fn get_session(state: &Arc<DaemonState>, id: &str) -> Result<Session, DaemonError> {
    let session_id = parse_id(id)?;
    state
        .session(session_id)
        .ok_or_else(|| DaemonError::SessionNotFound { id: id.to_string() })
}

/// Deregister a session AND kill its tmux host (`DELETE /sessions/{id}`,
/// `mpm.sessions.delete`).
///
/// Why the teardown is best-effort: the registry removal having succeeded is the
/// contract the caller relies on, and the tmux host may already be gone. The
/// kill and the managed-store reconcile are logged and swallowed — on BOTH
/// transports, because they are swallowed here rather than in either handler.
///
/// Why `key` rather than a UUID: `stop` accepts the friendly `tm-<adj>-<noun>`
/// name the daemon prints on start, exactly as pause / resume / command /
/// output do (#7834).
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] when neither the UUID nor the friendly name
/// resolves; [`DaemonError::Unprocessable`] when several live sessions share the
/// name, before anything is removed or decommissioned (#14104).
///
/// Test: `remove_session_by_name_removes_legacy_registry_record`,
/// `remove_session_by_id_still_removes_legacy_registry_record`,
/// `remove_session_unknown_name_is_404`,
/// `parity_sessions_delete_agrees_across_transports`.
pub async fn remove_session(
    state: &Arc<DaemonState>,
    key: &str,
) -> Result<RemoveSessionResponse, DaemonError> {
    // #7834: resolve by UUID *or* `tmux_name` — a legacy-registry record's name
    // used to fail `parse_id` here and surface as a 400 while `session info`
    // resolved the same name.
    let target = SessionService::new(state).resolve(key)?;
    let removed = state
        .remove_session(target.id)
        .ok_or_else(|| DaemonError::SessionNotFound {
            id: key.to_string(),
        })?;

    let tmux_name = removed.tmux_name.clone();
    // #10101: on the session's own server, never a same-named default one.
    TmuxService::kill_best_effort_on(&tmux_name, removed.tmux_socket.as_deref());
    reconcile_managed_store_on_delete(state, &tmux_name).await;

    Ok(RemoveSessionResponse {
        removed: key.to_string(),
    })
}

/// Decommission any SessionManager record that shares `tmux_name`, best-effort.
///
/// Why: the legacy `DaemonState` registry and the `SessionManager` store are two
/// registries that can both track a session under the same tmux name. A delete
/// against the legacy registry must not leave the managed store pointing at a
/// now-dead tmux host, or the orphan-GC and `ls` would show a phantom (#1454).
/// What: lists the managed store, finds records whose `tmux_name` matches and
/// that are not already terminal (Stopped/Decommissioned), and decommissions
/// each. Every step is best-effort: a store-read or decommission failure is
/// logged to stderr via `tracing` and swallowed so the delete still succeeds.
/// Idempotent — already-terminal records are skipped.
/// Test: exercised by `full_user_cycle`; the managed-store decommission path
/// itself is unit-tested in `session_manager::tests`.
async fn reconcile_managed_store_on_delete(state: &Arc<DaemonState>, tmux_name: &str) {
    let mgr = state.session_manager().await;
    for record in mgr.list().await {
        if record.tmux_name != tmux_name {
            continue;
        }
        if matches!(
            record.state,
            crate::session_manager::ManagedSessionState::Stopped
                | crate::session_manager::ManagedSessionState::Decommissioned
        ) {
            continue;
        }
        let policy = crate::session_manager::decommission_force::ProvisioningDirt::Refuse;
        match mgr.decommission_reporting(&record.id, None, policy).await {
            // #8663: a workspace kept for its content is named, not dropped.
            Ok(report) => {
                if let Some(reason) = report.workspace_kept_reason {
                    tracing::warn!(
                        name = %tmux_name,
                        "delete reconcile: decommissioned the managed record but kept its \
                         workspace: {reason}"
                    );
                }
            }
            Err(e) => tracing::warn!(
                name = %tmux_name,
                "delete reconcile: decommission of managed record failed (may already be gone): {e}"
            ),
        }
    }
}

/// Reap registry entries with no live tmux session (`DELETE /sessions/dead`,
/// `mpm.sessions.reap`).
///
/// Test: `parity_sessions_reap_agrees_across_transports`.
pub async fn reap_sessions(state: &Arc<DaemonState>) -> ReapResponse {
    let result = SessionService::new(state).reap().await;
    ReapResponse {
        removed: result.reaped,
        stopped: result.stopped,
    }
}

/// Record the OS-level `claude` process PID (`PATCH /sessions/{id}/pid`,
/// `mpm.sessions.set_pid`).
///
/// Why (#8980): a dead pid on a session's record reads as "owner gone" to the
/// delegation repair (`delegation_repair::owner_liveness`) and to the reaper,
/// which then stales that session's live delegations. Neither transport
/// proves who sends this, so a caller may set the pid only of a session the
/// daemon registered for a launcher (`POST /sessions`), never of one a
/// `SessionStart` announced or one that owns delegation records — no
/// legitimate caller writes those.
/// What: the refusal check, then `DaemonState::set_session_pid`.
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] for a malformed id, for any session while
/// the session-claude registry is sealed (naming the seal), and for a session
/// announced by a `SessionStart` or naming delegation records;
/// [`DaemonError::SessionNotFound`] for an unknown one.
///
/// Test: `parity_sessions_set_pid_agrees_across_transports`,
/// `parity_sessions_set_pid_unknown_agrees_across_transports`,
/// `set_pid_cannot_make_an_announced_owner_read_gone_8980`,
/// `set_pid_refuses_a_session_that_owns_delegations_8980`,
/// `a_sealed_registry_refuses_set_pid_8980`.
pub fn set_session_pid(
    state: &Arc<DaemonState>,
    id: &str,
    pid: u32,
) -> Result<SetPidResponse, DaemonError> {
    let session = parse_id(id)?;
    // #8980: a sealed registry cannot tell an announced id from a launcher's,
    // so it refuses every pid, and says why.
    if let Some(why) = state.session_claudes().sealed() {
        return Err(DaemonError::InvalidRequest(format!(
            "session {id}: the session-claude registry is sealed, so no claude pid is \
             caller-settable until it is fixed and the daemon restarts: {why} (#8980)"
        )));
    }
    let announced = state.session_claudes().is_settled(session);
    if announced || state.all_delegations().iter().any(|d| d.session == session) {
        return Err(DaemonError::InvalidRequest(format!(
            "session {id} was announced by a SessionStart hook or owns delegation records; its \
             claude pid is not caller-settable, since a pid that reads as exited ends the \
             session's delegations (#8980)"
        )));
    }
    if state.set_session_pid(session, pid) {
        Ok(SetPidResponse {
            session_id: id.to_string(),
            pid,
        })
    } else {
        Err(DaemonError::SessionNotFound { id: id.to_string() })
    }
}

/// Auto-discover Claude Code sessions (`POST /sessions/discover`,
/// `mpm.sessions.discover`).
///
/// Test: `parity_sessions_discover_agrees_across_transports`.
pub async fn discover_sessions(state: &Arc<DaemonState>) -> DiscoverResponse {
    let result = crate::daemon::discovery::discover_all(state).await;
    DiscoverResponse {
        discovered: result.adopted,
        sessions: result.sessions,
        skipped: result.skipped,
    }
}

/// The bounded ring buffer of recent hook events (`GET /events/poll`,
/// `mpm.events.poll`).
///
/// Test: `parity_events_poll_agrees_across_transports`.
pub fn recent_events(state: &Arc<DaemonState>) -> EventsResponse {
    EventsResponse {
        events: state.recent_hook_events(),
    }
}

/// The daemon's own recent events (`GET /events/daemon/poll`,
/// `mpm.events.daemon_poll`), e.g. `ci_transition` (#12049).
///
/// Test: `a_watch_transition_is_readable_where_tm_events_reads_12049`.
pub fn recent_daemon_events(
    state: &Arc<DaemonState>,
) -> crate::daemon::api::types::DaemonEventsResponse {
    crate::daemon::api::types::DaemonEventsResponse {
        events: state.action_events().recent_daemon_events(),
    }
}

/// One session's slice of the ring buffer (`GET /sessions/{id}/events/poll`,
/// `mpm.sessions.events_poll`).
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] for a malformed id.
///
/// Test: `parity_session_events_poll_agrees_across_transports`.
pub fn session_events(state: &Arc<DaemonState>, id: &str) -> Result<EventsResponse, DaemonError> {
    let session = parse_id(id)?;
    Ok(EventsResponse {
        events: state.hook_events_for(session),
    })
}

/// Pause a session, saving its state for resume (`POST /sessions/{id}/pause`,
/// `mpm.sessions.pause`).
///
/// Why the pause-file write does not fail the call: the in-memory status flip is
/// the contract, and a disk failure is logged inside `SessionService::pause`.
/// Both transports inherit that single decision.
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] when neither the UUID nor the friendly name
/// resolves.
///
/// Test: `parity_sessions_pause_leaves_the_same_state_on_both_transports`,
/// `pause_then_resume_round_trips`.
pub fn pause_session(
    state: &Arc<DaemonState>,
    id: &str,
    summary: Option<String>,
) -> Result<PauseResponse, DaemonError> {
    let result = SessionService::new(state).pause(id, summary)?;
    Ok(PauseResponse {
        paused: true,
        session_id: result.session_id,
        summary: result.summary,
    })
}

/// Resume a previously-paused session (`POST /sessions/{id}/resume`,
/// `mpm.sessions.resume`).
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] for an unknown session,
/// [`DaemonError::SessionNotActive`] when it is not paused (HTTP 409 /
/// `CODE_CONFLICT`).
///
/// Test: `parity_sessions_resume_leaves_the_same_state_on_both_transports`,
/// `parity_sessions_resume_unpaused_agrees_across_transports`.
pub fn resume_session(state: &Arc<DaemonState>, id: &str) -> Result<ResumeResponse, DaemonError> {
    SessionService::new(state).resume(id)?;
    Ok(ResumeResponse { resumed: true })
}

/// Send a command into a session's tmux pane (`POST /sessions/{id}/command`,
/// `mpm.sessions.command`).
///
/// Why the tmux write does not fail the call but the state check does: a
/// `Stopped` session is refused before anything is sent (`SessionNotActive`,
/// HTTP 409 / `CODE_CONFLICT`), while a tmux failure after that point answers
/// `sent: false` with `send_error` naming why (#10101), and the caller still
/// gets whatever the pane held. One body, so one policy.
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] for an unknown session,
/// [`DaemonError::SessionNotActive`] for a stopped one.
///
/// Test: `parity_sessions_command_leaves_the_same_state_on_both_transports`,
/// `parity_sessions_command_stopped_agrees_across_transports`.
pub async fn send_command(
    state: &Arc<DaemonState>,
    id: &str,
    command: &str,
    compress: Option<CompressionLevel>,
) -> Result<CommandResponse, DaemonError> {
    let session = SessionService::new(state).command_target(id)?;
    // #10101: a line that reached no pane answers `sent: false` and says why.
    let delivery = TmuxService::send_command(&session, command);

    if delivery.is_ok() {
        // Give the pane a moment to render the command's output before capturing.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let raw = TmuxService::capture(&session, 100);
    let compressed = apply_compression(compress, &raw);

    Ok(CommandResponse {
        sent: delivery.is_ok(),
        send_error: delivery.err(),
        output: compressed.text,
        original_bytes: compressed.stats.original_bytes,
        compressed_bytes: compressed.stats.compressed_bytes,
        compress_level: compressed.level_label,
    })
}

/// Capture the current tmux pane output (`GET /sessions/{id}/output` and its
/// `/pane` alias; `mpm.sessions.output` and `mpm.sessions.pane`).
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] for an unknown session.
///
/// Test: `parity_sessions_output_agrees_across_transports`,
/// `parity_sessions_pane_matches_output_on_both_transports`.
pub fn get_output(
    state: &Arc<DaemonState>,
    id: &str,
    lines: Option<u32>,
    compress: Option<CompressionLevel>,
) -> Result<OutputResponse, DaemonError> {
    let session = SessionService::new(state).resolve(id)?;
    let lines = lines.unwrap_or_else(default_output_lines);
    let raw = TmuxService::capture(&session, lines);
    let compressed = apply_compression(compress, &raw);
    Ok(OutputResponse {
        output: compressed.text,
        lines,
        original_bytes: compressed.stats.original_bytes,
        compressed_bytes: compressed.stats.compressed_bytes,
        compress_level: compressed.level_label,
        // #8407: callers must not parse escapes to tell a suggestion from a draft.
        input_box: TmuxService::input_box(&session),
    })
}

/// `mpm.hooks.ingest`: [`ingest_hook`], plus the #8531 binding and the
/// #8980 owner-proven `SessionEnd`.
///
/// Why: only the socket names the sending process, so only a socket
/// `SessionStart` can record which `claude` owns the session it announces —
/// the identity a delegation repair later compares its caller against — and
/// only a socket `SessionEnd` can prove it came from that `claude`.
/// What: on `SessionStart` with a well-formed id,
/// `delegation_repair_caller::bind_announcing_claude` over `peer`. On
/// `SessionEnd`, `stale_on_owner_session_end` over `peer`, which stales the
/// session's live delegations only for its own bound `claude`. A failure of
/// either is logged and never fails the hook. Then [`ingest_hook`], which
/// records an id still unbound as unproven (refused as a repair owner, for
/// good) and stales no delegation.
/// Test: `the_bound_owner_ends_its_own_record_over_the_socket_8531`,
/// `tm_hook_session_start_8531::a_session_start_over_the_socket_binds_its_claude`,
/// `a_socket_session_end_from_a_sibling_leaves_the_owners_records_live_8980`,
/// `tm_hook_session_end_8980::the_owners_session_end_over_the_socket_stales_its_records`.
pub async fn ingest_hook_from_socket(
    state: &Arc<DaemonState>,
    post: HookPost,
    peer: Option<trusty_common::uds::server::RequestPeer>,
) -> Result<HookAcceptedResponse, DaemonError> {
    use crate::daemon::services::delegation_repair_caller::bind_announcing_claude;
    let bind = |held: Arc<DaemonState>, session, peer| async move {
        bind_announcing_claude(&held, session, peer).await
    };
    ingest_hook_from_socket_with(state, post, peer, bind).await
}

/// [`ingest_hook_from_socket`] over an injected `SessionStart` bind (#8984).
///
/// Test: `the_socket_bind_runs_inside_its_in_flight_guard_8984`.
pub(crate) async fn ingest_hook_from_socket_with<B, F>(
    state: &Arc<DaemonState>,
    post: HookPost,
    peer: Option<trusty_common::uds::server::RequestPeer>,
    bind: B,
) -> Result<HookAcceptedResponse, DaemonError>
where
    B: FnOnce(
        Arc<DaemonState>,
        SessionId,
        crate::daemon::services::delegation_repair_caller::RepairPeer,
    ) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    use crate::daemon::services::delegation_repair_caller::{
        RepairPeer, stale_on_owner_session_end,
    };
    // #8531: bind before ingest, from the kernel's peer; HTTP never binds.
    // #8984: the bind is in flight until the ingest below settles the id, so
    // a concurrent later event does not settle it first.
    let start = (post.event == HookEvent::SessionStart)
        .then(|| parse_id(&post.session_id).ok())
        .flatten();
    let _in_flight = start.map(|session| state.session_claudes().begin_bind(session));
    if let Some(session) = start
        && let Err(e) = bind(Arc::clone(state), session, RepairPeer::from_socket(peer)).await
    {
        tracing::warn!(session_id = %session.0, "SessionStart left the session unbound: {e}");
    }
    // #8980: a SessionEnd stales live records only from the owner's claude.
    if post.event == HookEvent::SessionEnd
        && let Ok(session) = parse_id(&post.session_id)
        && let Err(e) =
            stale_on_owner_session_end(state, session, RepairPeer::from_socket(peer)).await
    {
        tracing::warn!(
            session_id = %session.0,
            "SessionEnd left the session's live delegations as they were (#8980): {e}"
        );
    }
    ingest_hook(state, post).await
}

/// Ingest one Claude Code hook event (`POST /hooks`, `mpm.hooks.ingest`).
///
/// Why this is the write that matters most: it is how a claude session announces
/// itself (a `SessionStart` for an unknown id auto-registers it), how the
/// managed store learns a session ended, and how the overseer gets its veto. All
/// three effects land here, so both transports produce them or neither does.
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] for a malformed session id, and
/// [`DaemonError::OverseerBlocked`] when the overseer vetoes the event (HTTP 403
/// / `CODE_FORBIDDEN`) — a refusal, never a warning-and-continue.
/// [`DaemonError::Internal`] when a `SessionStart`'s channel-taint re-apply
/// fails (#8433 D09), after the event is otherwise ingested.
///
/// #8984: an in-session event for an id with no recorded announcement
/// settles it as unproven, unless a socket `SessionStart` bind of it is in
/// flight; a failed settle is logged at WARN and never fails the hook.
///
/// Test: `parity_hooks_ingest_leaves_the_same_event_log_on_both_transports`,
/// `parity_hooks_ingest_malformed_id_agrees_across_transports`,
/// `a_forged_session_start_after_another_event_binds_nothing_8984`,
/// `an_in_flight_session_start_still_binds_8984`,
/// `a_headless_run_is_recorded_and_ends_stopped_9879`,
/// `a_headless_session_end_without_a_record_leaves_no_mark_9879`,
/// `a_session_start_records_the_payload_cwd_as_its_workdir_13910`,
/// `a_newer_session_from_the_same_claude_supersedes_the_older_13910`.
pub async fn ingest_hook(
    state: &Arc<DaemonState>,
    post: HookPost,
) -> Result<HookAcceptedResponse, DaemonError> {
    let session = parse_id(&post.session_id)?;
    // #9010: a recent event holds a settled session off the reaper.
    state.session_claudes().note_event(session);

    // #8531: the first SessionStart decides an id's binding on either
    // transport. One that bound no claude (HTTP, or a socket bind that
    // failed) leaves the id unproven, never open to a later announcer.
    // #8980: settled BEFORE the record below exists, so `set_session_pid`
    // never sees an announced session's record unsettled.
    if post.event == HookEvent::SessionStart {
        let held = Arc::clone(state);
        let settled = tokio::task::spawn_blocking(move || held.settle_unproven_session(session))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        if let Err(e) = settled {
            tracing::warn!(session_id = %session.0, "SessionStart not recorded as unproven: {e}");
        }
    }
    // #8984: an id whose SessionStart never reached the daemon is settled by
    // its first in-session event, so a later forged SessionStart binds nothing.
    if post.event.follows_session_start() && !state.session_claudes().is_settled(session) {
        let held = Arc::clone(state);
        let settled =
            tokio::task::spawn_blocking(move || held.session_claudes().settle_after_event(session))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
        match settled {
            Ok(true) => tracing::warn!(
                session_id = %session.0,
                event = ?post.event,
                "no SessionStart was seen for this session; it is settled as unproven (#8984)"
            ),
            Ok(false) => {}
            Err(e) => tracing::warn!(
                session_id = %session.0,
                "the session could not be recorded as unproven (#8984): {e}"
            ),
        }
    }

    // Auto-register on SessionStart if not already known. This is how a claude
    // session connects itself to the daemon: its first hook event registers it
    // using the incoming UUID, so discovery and `POST /sessions` are not the
    // only ways a session enters state.
    // #9879 AC4: a `tm prompt` run is registered like any session; only the
    // cwd correlation and the managed SessionEnd below skip it.
    let headless = crate::core::headless_prompt::payload_is_headless(&post.payload);
    if post.event == HookEvent::SessionStart && state.session(session).is_none() {
        // #13910: the record's workdir is the session's canonical folder.
        let workdir = session_start_workdir(&post.payload);
        let mut new_session = Session::new(session, workdir, ControlModel::Tmux, None);
        new_session.status = SessionStatus::Active;
        state.register_session(new_session);
        tracing::info!("auto-registered session on SessionStart: {session:?}");
        // #13910: the same claude's earlier ids are superseded, never deleted.
        let marked = state.supersede_prior_sessions(session);
        if marked > 0 {
            tracing::info!("SessionStart {session:?} superseded {marked} earlier session(s)");
        }
    }

    // #1744: correlate Claude session id → managed session on SessionStart;
    // immediately mark the managed session Stopped on SessionEnd.
    // #8433 (D09): a failed channel-taint re-apply fails this call below.
    let mut taint = Ok(());
    if post.event == HookEvent::SessionStart {
        taint = correlate_session_start(state, &post.session_id, &post.payload).await;
    }
    if post.event == HookEvent::SessionEnd && !headless {
        handle_session_end(state, &post.session_id).await;
    }
    // #9879 AC4: a print-mode run has ended for good, so its record reads
    // Stopped now rather than Active until the reaper removes it.
    if post.event == HookEvent::SessionEnd && headless {
        // #9879 AC4: the settled reaper keeps this Stopped record; an id with
        // no record gets no mark.
        if state.update_session(&session, |s| s.status = SessionStatus::Stopped) {
            state.session_claudes().note_finished_headless(session);
        }
    }

    // #2621 (code-critic MEDIUM): the idle-park surface+auto-nudge dispatch
    // lives inside `HookService::process` (daemon/services/hook_service.rs).
    // #11674: the stop's join keys, read before `process` consumes the payload.
    let stop_keys = matches!(
        post.event,
        HookEvent::SubagentStop | HookEvent::SubagentStopFailure
    )
    .then(|| crate::daemon::services::subagent_task_binding::stop_keys(&post.payload));
    let decision = HookService::new(Arc::clone(state)).process(session, post.event, post.payload);
    let task_binding = stop_keys.map(|(agent_id, tool_use_id)| {
        crate::daemon::services::subagent_task_binding::stop_binding(
            state,
            session,
            agent_id.as_deref(),
            tool_use_id.as_deref(),
        )
    });
    taint.map_err(DaemonError::Internal)?;
    match decision {
        HookDecision::Block { reason } => Err(DaemonError::OverseerBlocked { reason }),
        _ => Ok(HookAcceptedResponse {
            accepted: post.event,
            task_binding,
        }),
    }
}

/// The workdir a `SessionStart`-registered record carries (#13910).
///
/// Why: a blank workdir grouped the record under no folder, though the hook
/// payload names the directory the session runs in.
/// What: `session_cwd`, the folder Claude Code reported to `tm hook`,
/// canonicalized, when it is an absolute path to an existing directory. Else
/// the non-blank `cwd` (the hook process's folder), canonicalized as
/// `correlate_session_start` does (`/tmp` and `/private/tmp` agree on macOS);
/// the raw `cwd` when it cannot be canonicalized; "" when the payload has none.
/// Test: `a_session_start_records_the_payload_cwd_as_its_workdir_13910`,
/// `a_hook_session_start_lists_the_payload_cwd_as_its_workdir_13910`.
fn session_start_workdir(payload: &serde_json::Value) -> String {
    let reported = payload["session_cwd"]
        .as_str()
        .map(std::path::Path::new)
        .filter(|dir| dir.is_absolute())
        .and_then(|dir| std::fs::canonicalize(dir).ok())
        .filter(|dir| dir.is_dir());
    if let Some(dir) = reported {
        return dir.to_string_lossy().into_owned();
    }
    match payload["cwd"].as_str() {
        Some(cwd) if !cwd.trim().is_empty() => std::fs::canonicalize(cwd)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| cwd.to_string()),
        _ => String::new(),
    }
}

/// Rename a legacy session and its tmux session (`PATCH /sessions/{id}/name`,
/// `mpm.sessions.rename`, #11090).
///
/// Why: `tm sessions rename` of a `tm launch` session had no route.
/// What: resolves `id` (UUID or name) and validates `name` before any tmux
/// call, then runs `DaemonState::rename_legacy_session_on` through the real
/// tmux off the executor, against the non-terminal managed names.
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`], [`DaemonError::InvalidRequest`] (an
/// invalid name or an unproved ownership), [`DaemonError::TmuxUnavailable`]
/// (tmux refused, absent or failing), [`DaemonError::Internal`] (the
/// blocking task failed).
///
/// Test: `parity_sessions_rename_unknown_agrees_across_transports`,
/// `parity_sessions_rename_invalid_name_agrees_across_transports`.
pub async fn rename_session(
    state: &Arc<DaemonState>,
    id: &str,
    name: &str,
) -> Result<RenameSessionResponse, DaemonError> {
    let target = SessionService::new(state).resolve(id)?;
    crate::session_manager::rename::validate_session_name(name)
        .map_err(DaemonError::InvalidRequest)?;
    let managed = state.managed_held_names().await;
    let (state, key, name) = (Arc::clone(state), target.id.0.to_string(), name.to_owned());
    let renamed = tokio::task::spawn_blocking(move || {
        let driver = crate::daemon::tmux::TmuxDriver::discover()
            .map_err(|e| DaemonError::TmuxUnavailable(e.to_string()))?;
        let real = crate::session_manager::RealTmuxDriver::from_driver(driver);
        state.rename_legacy_session_on(&key, &name, &real, &managed)
    })
    .await
    .map_err(|e| DaemonError::Internal(format!("rename task failed: {e}")))??;
    Ok(RenameSessionResponse {
        id: renamed.id.0.to_string(),
        name: renamed.tmux_name,
    })
}
