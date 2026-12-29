//! What `DELETE /sessions/{id}` does to tmux and the managed store (#14627).
//!
//! Why: a tmux name is reusable, so a stopped project row can carry the name of
//! a session that is live for another row. The delete killed by name and
//! decommissioned every managed record of that name, so deleting the stopped
//! row ended the other session and lost its record.
//! What: [`end_runtime`] ends only what belongs to the removed row. Ownership is
//! [`pane_ownership`], the check every managed teardown uses (#8935, #9004);
//! idleness is the runtime reaper's own test.
//! Test: `session_delete_tests.rs`.
//!
//! [`end_runtime`]: crate::daemon::rpc::session_delete::end_runtime
//! [`pane_ownership`]: crate::session_manager::runtime_identity::pane_ownership

use std::sync::Arc;

use crate::client::Liveness;
use crate::core::session::Session;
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

/// End the tmux runtime of `removed`, a row already out of the registry.
///
/// What: a row that is not live goes to [`end_leftover_pane`] and touches no
/// managed record. A live row ends its session by name, as before, and its
/// managed twins are decommissioned; when its recorded pane proves that
/// another session holds the name, nothing is ended. Returns why a tmux session
/// of the name was left running, `None` when none was.
/// Test: `delete_of_a_stopped_row_leaves_the_live_session_of_its_name_14627`,
/// `delete_of_the_live_row_ends_its_session_as_before_14627`,
/// `delete_of_a_live_row_whose_name_was_taken_kills_nothing_14627`.
pub(crate) async fn end_runtime(state: &Arc<DaemonState>, removed: &Session) -> Option<String> {
    let mgr = state.session_manager().await;
    let tmux = mgr.tmux.as_ref();
    let ownership = pane_ownership(&claim_of(removed), tmux);
    // #14627: the name of a row that is not live may be another session's.
    if Liveness::of_project(removed.status) != Liveness::Live {
        return end_leftover_pane(state, &mgr, removed, ownership).await;
    }
    if let Ok(foreign @ RuntimeOwnership::Foreign(_)) = &ownership {
        return foreign.left_running_note(&removed.tmux_name);
    }
    // Judged before the kill: afterwards every record of the name reads absent.
    let twins = managed_twins(&mgr, removed).await;
    // #10101: on the session's own server, never a same-named default one.
    TmuxService::kill_best_effort_on(&removed.tmux_name, removed.tmux_socket.as_deref());
    decommission_twins(&mgr, &twins).await;
    None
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
        Ok(other) => return other.left_running_note(name),
        Err(e) => {
            return Some(format!(
                "tmux could not say whether session '{name}' runs ({e}); nothing was ended"
            ));
        }
    };
    let kept = |why: String| Some(format!("tmux session '{name}' was left running: {why}"));
    if let Some(why) = other_claim(state, mgr, removed, &pane_id).await {
        return kept(why);
    }
    let routed = match route_to(mgr.tmux.as_ref(), name, removed.tmux_socket.as_deref()) {
        Ok(routed) => routed,
        Err(e) => return kept(e.to_string()),
    };
    match routed.kill_session_id(name, &session_id) {
        Ok(()) => None,
        Err(e) => kept(format!("it could not be ended ({e})")),
    }
}

/// Why the session holding `removed`'s own pane is not that row's alone, or
/// `None` when it is (#14627).
///
/// What: a second pane, a program in the pane or an unreadable pane list; a
/// project row of the same name and server that is live or recorded the same
/// pane; a managed record of the same name and server that is not terminal and
/// may own the session. An unreadable managed store is a claim.
/// Test: `delete_of_a_stopped_row_keeps_a_pane_another_claims_14627`,
/// `delete_of_a_stopped_row_keeps_a_pane_it_cannot_prove_14627`.
async fn other_claim(
    state: &Arc<DaemonState>,
    mgr: &SessionManager,
    removed: &Session,
    pane_id: &str,
) -> Option<String> {
    let tmux = mgr.tmux.as_ref();
    if let Some(why) = pane_in_use(tmux, removed, pane_id) {
        return Some(why);
    }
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
