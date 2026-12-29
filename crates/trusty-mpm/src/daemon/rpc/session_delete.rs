//! What `DELETE /sessions/{id}` does to tmux and the managed store (#14627).
//!
//! Why: a tmux name is reusable, so a stopped project row can carry the name of
//! a session that is live for another row. The delete killed by name and
//! decommissioned every managed record of that name, so deleting the stopped
//! row ended the other session and lost its record.
//! What: [`delete_row`] removes the row and ends only what belongs to it. A live
//! row whose session may still run is kept: it is the way back to the session.
//! Ownership is
//! [`pane_ownership`], the check every managed teardown uses (#8935, #9004);
//! idleness is the runtime reaper's own test.
//! Test: `session_delete_tests.rs`.
//!
//! [`delete_row`]: crate::daemon::rpc::session_delete::delete_row
//! [`pane_ownership`]: crate::session_manager::runtime_identity::pane_ownership

use std::sync::Arc;

use crate::client::Liveness;
use crate::client::http_client::launch_claim;
use crate::core::session::Session;
use crate::core::tmux_server::{PROBE_BUDGET, socket_answers};
use crate::daemon::error::DaemonError;
use crate::daemon::orphan_gc::ProcessTreeProbe;
use crate::daemon::runtime_reap::session_has_live_pane;
use crate::daemon::services::TmuxService;
use crate::daemon::state::DaemonState;
use crate::session_manager::decommission_force::ProvisioningDirt;
use crate::session_manager::runtime_identity::{
    PaneClaim, RuntimeOwnership, pane_ownership, runtime_ownership,
};
use crate::session_manager::tmux_route::route_to;
use crate::session_manager::{
    ManagedError, ManagedSessionState, ManagedTmuxDriver, SessionManager, SessionRecord,
};

/// Remove `row` from the registry and end what belongs to it.
///
/// What: a row that is not live is removed, then [`end_leftover_pane`] judges
/// its pane; no managed record is touched. So is a live row whose name
/// another session holds ([`name_taken`]), and nothing is ended. Any other live
/// row's session is ended by name, as before, and its managed twins are
/// decommissioned. `Ok` carries why a tmux session of the name was left
/// running, `None` when none was.
///
/// # Errors
///
/// [`DaemonError::TmuxUnavailable`] when a live row's session may still run
/// after the kill ([`end_session`]). Then nothing changed: the row and its
/// managed records stay, so the session can still be listed, attached and
/// stopped. A later delete removes the row once the session is gone.
/// [`DaemonError::SessionNotFound`] when the row vanished meanwhile.
///
/// Test: `delete_of_a_stopped_row_leaves_the_live_session_of_its_name_14627`,
/// `delete_of_the_live_row_ends_its_session_as_before_14627`,
/// `delete_of_a_live_row_whose_kill_fails_is_no_success_14627`.
pub(crate) async fn delete_row(
    state: &Arc<DaemonState>,
    row: &Session,
) -> Result<Option<String>, DaemonError> {
    let mgr = state.session_manager().await;
    let ownership = pane_ownership(&claim_of(row), mgr.tmux.as_ref());
    // #14627: the name of a row that is not live may be another session's.
    if Liveness::of_project(row.status) != Liveness::Live {
        take(state, row)?;
        return Ok(end_leftover_pane(state, &mgr, row, ownership).await);
    }
    if let Some(why) = name_taken(state, mgr.tmux.as_ref(), row, &ownership) {
        take(state, row)?;
        return Ok(Some(why));
    }
    // Judged before the kill: afterwards every record of the name reads absent.
    let twins = managed_twins(&mgr, row).await;
    end_session(row)?;
    take(state, row)?;
    decommission_twins(&mgr, &twins).await;
    Ok(None)
}

/// Take `row` out of the registry.
fn take(state: &DaemonState, row: &Session) -> Result<(), DaemonError> {
    match state.remove_session(row.id) {
        Some(_) => Ok(()),
        None => Err(DaemonError::SessionNotFound {
            id: row.id.0.to_string(),
        }),
    }
}

/// End the live `row`'s session by name, on its own server (#10101).
///
/// What: a failed or skipped kill is `Ok` only when the session is proven gone:
/// its server's socket refuses a connection, or `has-session` says so.
///
/// # Errors
///
/// [`DaemonError::TmuxUnavailable`] naming the reason and the row (#14627).
///
/// Test: `delete_of_a_live_row_on_an_unreachable_server_is_no_success_14627`,
/// `delete_of_a_live_row_whose_kill_fails_is_no_success_14627`,
/// `delete_of_a_live_row_while_tmux_does_not_answer_is_no_success_14627`,
/// `a_delete_the_host_floor_refuses_is_no_success_14627`,
/// `delete_of_a_live_row_whose_session_is_gone_succeeds_14627`.
fn end_session(row: &Session) -> Result<(), DaemonError> {
    let socket = row.tmux_socket.as_deref();
    let Err(why) = TmuxService::kill_on(&row.tmux_name, socket) else {
        return Ok(());
    };
    let no_server = socket.is_some_and(|s| socket_answers(s, PROBE_BUDGET) == Some(false));
    if no_server || launch_claim::liveness(socket, &row.tmux_name) == launch_claim::Liveness::Gone {
        return Ok(());
    }
    Err(DaemonError::TmuxUnavailable(format!(
        "session '{}' may still run: it could not be ended ({why}). Nothing was removed; \
         project session {} still leads to it",
        row.tmux_name, row.id.0
    )))
}

/// Why the session of the live `row`'s name is another one's, or `None`.
///
/// What: the row's own pane is `Foreign`, or the row recorded no pane that could
/// prove it and another live project row of the name and server proves the
/// session its own. A managed record is no such proof: it is normally the row's
/// twin (#1454).
/// Test: `delete_of_a_live_row_whose_name_was_taken_kills_nothing_14627`,
/// `delete_of_a_stale_live_row_spares_the_proven_owner_of_its_name_14627`.
fn name_taken(
    state: &DaemonState,
    tmux: &dyn ManagedTmuxDriver,
    row: &Session,
    ownership: &Result<RuntimeOwnership, ManagedError>,
) -> Option<String> {
    let name = &row.tmux_name;
    match ownership {
        Ok(foreign @ RuntimeOwnership::Foreign(_)) => foreign.left_running_note(name),
        // #14627: a row that only still says live is a dead row then.
        Ok(RuntimeOwnership::Unverifiable(_)) => state
            .list_sessions()
            .iter()
            .filter(|s| s.id != row.id && s.tmux_name == *name && s.tmux_socket == row.tmux_socket)
            .filter(|s| Liveness::of_project(s.status) == Liveness::Live)
            .find(|s| {
                matches!(
                    pane_ownership(&claim_of(s), tmux),
                    Ok(RuntimeOwnership::Owned { .. })
                )
            })
            .map(|s| {
                format!(
                    "tmux session '{name}' belongs to project session {}; it was left running",
                    s.id.0
                )
            }),
        _ => None,
    }
}

/// What `session` recorded about its own pane.
fn claim_of(session: &Session) -> PaneClaim<'_> {
    let identity = session.tmux_identity.as_ref();
    PaneClaim {
        name: &session.tmux_name,
        socket: session.tmux_socket.as_deref(),
        pane_id: identity.map(|i| i.pane_id.as_str()),
        server: identity.map(|i| i.server.as_str()),
    }
}

/// End the pane a stopped row left behind, when it is provably that row's
/// alone; otherwise the reason it stays (#14627).
///
/// What: only an `Owned` verdict with no [`other_claim`] is killed, by the `$N`
/// session id the verdict proved, never by name. A probe error keeps the pane.
/// Test: `delete_of_a_stopped_row_ends_the_pane_it_alone_owns_14627`,
/// `delete_of_a_stopped_row_keeps_a_pane_it_cannot_prove_14627`,
/// `delete_reports_a_leftover_pane_it_could_not_end_14627`.
async fn end_leftover_pane(
    state: &Arc<DaemonState>,
    mgr: &SessionManager,
    removed: &Session,
    ownership: Result<RuntimeOwnership, ManagedError>,
) -> Option<String> {
    let name = &removed.tmux_name;
    let (pane_id, session_id) = match ownership {
        Ok(RuntimeOwnership::Owned {
            pane_id,
            session_id,
        }) => (pane_id, session_id),
        Ok(RuntimeOwnership::Unverifiable(why)) => {
            return Some(format!(
                "{why}; it was left running; {}",
                end_by_hand(removed)
            ));
        }
        Ok(other) => return other.left_running_note(name),
        Err(e) => {
            return Some(format!(
                "tmux could not say whether session '{name}' runs ({e}); nothing was ended"
            ));
        }
    };
    let kept = |why: String| Some(format!("tmux session '{name}' was left running: {why}"));
    if let Some(why) = pane_in_use(mgr.tmux.as_ref(), removed, &pane_id) {
        return kept(format!("{why}; {}", end_by_hand(removed)));
    }
    if let Some(why) = other_claim(state, mgr, removed).await {
        return kept(why);
    }
    let routed = match route_to(mgr.tmux.as_ref(), name, removed.tmux_socket.as_deref()) {
        Ok(routed) => routed,
        Err(e) => return kept(e.to_string()),
    };
    match routed.kill_session_id(name, &session_id) {
        Ok(()) => None,
        Err(e) => kept(format!(
            "it could not be ended ({e}); {}",
            end_by_hand(removed)
        )),
    }
}

/// How a user looks at the session of `row`'s name and ends it. It names no
/// kill command: the session may be another one's.
/// Test: `the_note_of_a_kept_shell_names_a_way_to_end_it_14627`.
fn end_by_hand(row: &Session) -> String {
    let server = match &row.tmux_socket {
        Some(socket) => format!("-S '{}' ", socket.display()),
        None => String::new(),
    };
    format!(
        "look at it with `tmux {server}attach -t '={}'` and type `exit` there if it is not needed",
        row.tmux_name
    )
}

/// Who else may use the session holding `removed`'s own pane, or `None` when
/// nobody does (#14627).
///
/// What: a project row of the same name and server that is live or recorded the
/// same pane; a managed record of the same name and server that is not
/// terminal and may own the session. An unreadable managed store is a claim.
/// Test: `delete_of_a_stopped_row_keeps_a_pane_another_claims_14627`.
async fn other_claim(
    state: &Arc<DaemonState>,
    mgr: &SessionManager,
    removed: &Session,
) -> Option<String> {
    let tmux = mgr.tmux.as_ref();
    let row = state.list_sessions().into_iter().find(|s| {
        s.id != removed.id
            && s.tmux_name == removed.tmux_name
            && s.tmux_socket == removed.tmux_socket
            && (Liveness::of_project(s.status) == Liveness::Live
                || s.tmux_identity == removed.tmux_identity)
    });
    if let Some(row) = row {
        return Some(format!("project session {} may use it", row.id.0));
    }
    // Strict read: `SessionManager::list` hides an unreadable store.
    let records = match mgr.store.write().await.all().await {
        Ok(records) => records,
        Err(e) => return Some(format!("the managed session store cannot be read ({e})")),
    };
    records
        .iter()
        .filter(|r| shares_session(r, removed) && !r.state.is_terminal())
        .find(|r| {
            // A probe error is a claim too.
            !matches!(
                runtime_ownership(r, tmux),
                Ok(RuntimeOwnership::Absent | RuntimeOwnership::Foreign(_))
            )
        })
        .map(|r| format!("managed session {} may use it", r.id))
}

/// Why the session of `removed`'s pane is in use: anything but that one pane,
/// idle by the runtime reaper's test (#8241). `None` when it is idle.
/// Test: `delete_of_a_stopped_row_keeps_a_pane_it_cannot_prove_14627`.
fn pane_in_use(tmux: &dyn ManagedTmuxDriver, removed: &Session, pane_id: &str) -> Option<String> {
    let name = &removed.tmux_name;
    let panes = route_to(tmux, name, removed.tmux_socket.as_deref())
        .and_then(|routed| routed.session_panes(name));
    let panes = match panes {
        Ok(panes) => panes,
        Err(e) => return Some(format!("its panes could not be listed ({e})")),
    };
    let [only] = panes.as_slice() else {
        return Some("it does not hold exactly one pane".into());
    };
    if only.pane_id.as_deref() != Some(pane_id) || only.pane_pid.is_none() {
        return Some(format!("its pane could not be matched to {pane_id}"));
    }
    session_has_live_pane(name, &panes, &ProcessTreeProbe)
        .then(|| format!("a program still runs in its pane {pane_id}"))
}

/// Whether `record` names the tmux session name and server of `session`.
fn shares_session(record: &SessionRecord, session: &Session) -> bool {
    // #14627: one name on two servers is two sessions.
    record.tmux_name == session.tmux_name && record.tmux_socket == session.tmux_socket
}

/// The managed records of the live row `removed`: same name, same server, not
/// stopped, errored or terminal, and not proven to be of another session.
///
/// Why: the project registry and the managed store can both track one session
/// (#1454), so its record must not outlive it. A stopped or errored record can
/// still be resumed, and is not this session's (#14627).
/// Test: `delete_of_a_live_row_spares_records_that_are_not_its_own_14627`.
async fn managed_twins(mgr: &SessionManager, removed: &Session) -> Vec<SessionRecord> {
    let mut records = mgr.list().await;
    records.retain(|r| {
        shares_session(r, removed)
            && matches!(
                r.state,
                ManagedSessionState::Active | ManagedSessionState::Provisioning
            )
            && !matches!(
                runtime_ownership(r, mgr.tmux.as_ref()),
                Ok(RuntimeOwnership::Foreign(_))
            )
    });
    records
}

/// Decommission `twins`, best-effort: a failure is logged, and the row's
/// removal stands.
/// Test: `delete_of_the_live_row_ends_its_session_as_before_14627`,
/// `full_user_cycle`.
async fn decommission_twins(mgr: &SessionManager, twins: &[SessionRecord]) {
    for record in twins {
        let name = &record.tmux_name;
        match mgr
            .decommission_reporting(&record.id, None, ProvisioningDirt::Refuse)
            .await
        {
            // #8663: a workspace kept for its content is named, not dropped.
            Ok(report) => {
                if let Some(reason) = report.workspace_kept_reason {
                    tracing::warn!(
                        name = %name,
                        "delete reconcile: decommissioned the managed record but kept its \
                         workspace: {reason}"
                    );
                }
            }
            Err(e) => tracing::warn!(
                name = %name,
                "delete reconcile: decommission of managed record failed (may already be gone): {e}"
            ),
        }
    }
}
