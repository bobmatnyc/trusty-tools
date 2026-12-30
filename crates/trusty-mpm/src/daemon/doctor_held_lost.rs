//! `tm doctor` row for a managed record the reaper holds on a lost tmux
//! server (#13883).
//!
//! Why: the reaper stops a record on a lost server only when its server
//! process is proven dead. A record with no such proof stays `Active` with
//! nothing but a daemon-log warning, so the operator cannot find it.
//! What: [`check_held_lost`], one read-only `held_lost_sessions` row over
//! [`tmux_route::held_lost_of`], which reads the reaper's own
//! [`tmux_route::gone_verdict`]. It writes nothing and signals no session.
//! Test: `doctor_held_lost_tests.rs`.

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::session_manager::SessionManager;
use crate::session_manager::tmux_route::{self, HeldLost};

/// The row's name.
pub(crate) const NAME: &str = "held_lost_sessions";

/// [`check_held_lost`] within [`crate::core::doctor_bounded::ROW_BUDGET`].
pub(crate) async fn bounded_row(mgr: &SessionManager) -> DoctorCheck {
    crate::core::doctor_bounded::bounded(NAME, check_held_lost(mgr)).await
}

/// Observe tmux as the reaper does and list every record it holds (#13883).
///
/// What: the default server's sessions, then
/// [`tmux_route::observe_for_reap`], off the async executor; then
/// [`held_lost_row`] over the manager's records. A failed tmux listing is the
/// row's `Warn`, never an empty list.
/// Test: `tm_session_stop_clears_a_held_record_and_the_doctor_row_13883`.
pub(crate) async fn check_held_lost(mgr: &SessionManager) -> DoctorCheck {
    let tmux = mgr.tmux.clone();
    let observed = tokio::task::spawn_blocking(move || {
        let default = tmux.list_sessions()?.into_iter().collect();
        Ok::<_, crate::session_manager::ManagedError>(tmux_route::observe_for_reap(
            tmux.as_ref(),
            default,
        ))
    })
    .await;
    let held = match observed {
        Ok(Ok(live)) => Ok(tmux_route::held_lost_of(&live, &mgr.list().await)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(format!("the tmux probe did not finish: {e}")),
    };
    held_lost_row(held)
}

/// The row for `held`: `Ok` when none, `Warn` naming each record, its reason
/// and its clearing command, `Warn` when tmux could not be observed.
/// Test: `the_doctor_row_names_each_held_record_and_its_command_13883`.
pub(crate) fn held_lost_row(held: Result<Vec<HeldLost>, String>) -> DoctorCheck {
    match held {
        Ok(held) if held.is_empty() => DoctorCheck::new(
            NAME,
            CheckStatus::Ok,
            "no managed session is held Active on a lost tmux server",
        ),
        Ok(held) => {
            let lines: Vec<String> = held.iter().map(HeldLost::describe).collect();
            DoctorCheck::new(
                NAME,
                CheckStatus::Warn,
                format!(
                    "{} managed session(s) held Active on a lost tmux server (#13883): {}",
                    held.len(),
                    lines.join("; ")
                ),
            )
        }
        Err(why) => DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!("tmux could not be observed, so held sessions are unchecked: {why}"),
        ),
    }
}

#[cfg(test)]
#[path = "doctor_held_lost_tests.rs"]
mod tests;
