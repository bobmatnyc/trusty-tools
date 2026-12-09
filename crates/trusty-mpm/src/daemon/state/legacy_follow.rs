//! Follow a tmux rename of a legacy (`tm launch`) session by its pane (#11090).
//!
//! Why: the legacy reaper keys on `Session::tmux_name`. A `tmux
//! rename-session` keeps the pane but leaves the record naming the old
//! session, so the reaper removed a live session and staled its agents, and
//! `tm sessions run`/send/capture targeted a name tmux no longer had.
//! What: [`DaemonState::follow_legacy_renames_on`] rewrites `tmux_name` for a
//! session whose recorded pane, on the recorded server instance, now sits in
//! another live session; [`DaemonState::reap_following_on`] runs it before
//! the reap. Nothing here renames, kills or signals a tmux session.
//! Test: `legacy_follow_tests.rs`.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use tracing::{info, warn};

use crate::core::session::{SessionHost, SessionId, TmuxIdentity};
use crate::session_manager::ManagedTmuxDriver;
use crate::session_manager::rename::validate_session_name;
use crate::session_manager::rename_follow::moved_session_name;
use crate::session_manager::tmux_route::{self, RoutedTmux};

use super::core::{DaemonState, ReapResult};

/// One legacy session whose own pane now sits under another tmux name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyDrift {
    /// The session.
    pub(crate) id: SessionId,
    /// The `tmux_name` the record carries.
    pub(crate) recorded: String,
    /// The live session that holds the record's pane now.
    pub(crate) current: String,
    /// The record's stored socket; `None` is the default server.
    pub(crate) tmux_socket: Option<PathBuf>,
    /// The identity the drift was read for.
    identity: TmuxIdentity,
}

/// A session the follow pass may read: tmux-hosted, unsettled, identified.
struct Candidate {
    id: SessionId,
    name: String,
    socket: Option<PathBuf>,
    identity: TmuxIdentity,
}

/// The drift of `c` against `live`, read on `tmux` (that server's driver).
fn drift_of(
    c: Candidate,
    live: &HashSet<String>,
    tmux: &dyn ManagedTmuxDriver,
) -> Option<LegacyDrift> {
    let current = moved_session_name(&c.identity.pane_id, &c.identity.server, &c.name, live, tmux)?;
    Some(LegacyDrift {
        id: c.id,
        recorded: c.name,
        current,
        tmux_socket: c.socket,
        identity: c.identity,
    })
}

/// The drifts of `candidates`, each read on its own server.
///
/// What: one listing per server. A server that cannot be routed to, listed,
/// or probed within [`crate::core::tmux_server::PROBE_BUDGET`] yields no drift
/// for its sessions: they are left as they are, and the reaper judges them as
/// it did before #11090. The default server is never asked for a workspace
/// session.
/// Test: `a_renamed_workspace_launch_session_is_followed_on_its_own_server_11090`,
/// `an_unlistable_server_follows_nothing_11090`.
fn legacy_drifts(tmux: &dyn ManagedTmuxDriver, candidates: Vec<Candidate>) -> Vec<LegacyDrift> {
    use crate::core::tmux_server::{PROBE_BUDGET, bounded_probe};
    let mut by_server: BTreeMap<Option<PathBuf>, Vec<Candidate>> = BTreeMap::new();
    for c in candidates {
        by_server.entry(c.socket.clone()).or_default().push(c);
    }
    let mut drifts = Vec::new();
    for (socket, group) in by_server {
        let Some(socket) = socket else {
            match tmux.list_sessions() {
                Ok(names) => {
                    let live: HashSet<String> = names.into_iter().collect();
                    drifts.extend(group.into_iter().filter_map(|c| drift_of(c, &live, tmux)));
                }
                Err(e) => {
                    warn!("legacy rename follow skipped: tmux could not be listed ({e}) (#11090)")
                }
            }
            continue;
        };
        let name = group.first().map(|c| c.name.clone()).unwrap_or_default();
        let driver = match tmux_route::route_to(tmux, &name, Some(&socket)) {
            Ok(RoutedTmux::Named(driver)) => driver,
            Ok(RoutedTmux::Default(_)) => continue,
            Err(e) => {
                warn!(
                    "legacy rename follow skipped for {}: {e} (#11090)",
                    socket.display()
                );
                continue;
            }
        };
        let probe = bounded_probe(&socket, PROBE_BUDGET, move || {
            let live: HashSet<String> = driver.list_sessions()?.into_iter().collect();
            Ok::<_, crate::session_manager::ManagedError>(
                group
                    .into_iter()
                    .filter_map(|c| drift_of(c, &live, driver.as_ref()))
                    .collect::<Vec<_>>(),
            )
        });
        match probe {
            Some(Ok(found)) => drifts.extend(found),
            Some(Err(e)) => warn!(
                "legacy rename follow skipped for {}: listing failed ({e}) (#11090)",
                socket.display()
            ),
            None => warn!(
                "legacy rename follow skipped for {}: no answer in time (#11090)",
                socket.display()
            ),
        }
    }
    drifts
}

impl DaemonState {
    /// Rewrite `tmux_name` for each legacy session whose pane moved to
    /// another tmux name (#11090).
    ///
    /// Why: see the module doc.
    /// What: reads the drift of every tmux-hosted session that is not settled
    /// (#8980) and records a [`TmuxIdentity`] (one without is never
    /// followed), through [`legacy_drifts`]. A drift is applied only when the
    /// new name passes [`validate_session_name`] and no other legacy record,
    /// on any server, and no name in `managed_held` holds it; and only while
    /// the record still carries the recorded name, socket and identity.
    /// Returns the drifts applied.
    /// Test: `a_renamed_launch_session_is_followed_not_reaped_11090`,
    /// `a_dead_pane_is_never_followed_11090`,
    /// `a_pane_on_a_restarted_server_is_never_followed_11090`,
    /// `a_name_a_managed_record_holds_is_not_taken_11090`,
    /// `a_name_another_launch_session_holds_is_not_taken_11090`.
    pub(crate) fn follow_legacy_renames_on(
        &self,
        tmux: &dyn ManagedTmuxDriver,
        managed_held: &HashSet<String>,
    ) -> Vec<LegacyDrift> {
        let candidates: Vec<Candidate> = self
            .sessions
            .iter()
            .filter(|e| e.value().origin == SessionHost::Tmux)
            .filter(|e| !self.session_claudes.is_settled(*e.key()))
            .filter_map(|e| {
                let s = e.value();
                Some(Candidate {
                    id: s.id,
                    name: s.tmux_name.clone(),
                    socket: s.tmux_socket.clone(),
                    identity: s.tmux_identity.clone()?,
                })
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut followed = Vec::new();
        for drift in legacy_drifts(tmux, candidates) {
            if validate_session_name(&drift.current).as_deref() != Ok(drift.current.as_str()) {
                warn!(name = %drift.current, "legacy rename follow: tmux name is not one tm can target; record left as is (#11090)");
                continue;
            }
            if managed_held.contains(&drift.current)
                || self.legacy_name_held(&drift.current, drift.id)
            {
                warn!(name = %drift.current, "legacy rename follow: another record holds the tmux name; record left as is (#11090)");
                continue;
            }
            let Some(mut session) = self.sessions.get_mut(&drift.id) else {
                continue;
            };
            if session.tmux_name != drift.recorded
                || session.tmux_socket != drift.tmux_socket
                || session.tmux_identity.as_ref() != Some(&drift.identity)
            {
                continue;
            }
            session.tmux_name = drift.current.clone();
            drop(session);
            info!(id = ?drift.id, from = %drift.recorded, to = %drift.current, "legacy rename follow: record now carries the tmux session's current name (#11090)");
            followed.push(drift);
        }
        followed
    }

    /// Whether a legacy record other than `except` carries `name`, on any
    /// server.
    pub(crate) fn legacy_name_held(&self, name: &str, except: SessionId) -> bool {
        self.sessions
            .iter()
            .any(|e| *e.key() != except && e.value().tmux_name == name)
    }

    /// [`Self::follow_legacy_renames_on`] over `tmux`, then the reap
    /// (#11090).
    ///
    /// Why: the reaper lists names after the follow, so a renamed session is
    /// judged under the name tmux uses.
    /// Test: `a_renamed_launch_session_is_followed_not_reaped_11090`.
    pub(crate) fn reap_following_on(
        &self,
        tmux: &dyn ManagedTmuxDriver,
        managed_held: &HashSet<String>,
    ) -> ReapResult {
        self.follow_legacy_renames_on(tmux, managed_held);
        self.reap_dead_sessions_on(tmux)
    }

    /// The names non-terminal managed records hold, read only when a legacy
    /// session records a tmux identity (else empty: no follow will run).
    /// Test: `a_name_a_managed_record_holds_is_not_taken_11090`.
    pub(crate) async fn managed_names_for_follow(&self) -> HashSet<String> {
        if !self
            .sessions
            .iter()
            .any(|e| e.value().tmux_identity.is_some())
        {
            return HashSet::new();
        }
        self.managed_held_names().await
    }

    /// The names non-terminal managed records hold, on any server (#11090).
    pub(crate) async fn managed_held_names(&self) -> HashSet<String> {
        self.session_manager()
            .await
            .list()
            .await
            .into_iter()
            .filter(|r| !r.state.is_terminal())
            .map(|r| r.tmux_name)
            .collect()
    }
}

#[cfg(test)]
#[path = "legacy_follow_tests.rs"]
mod tests;
