//! Capture a legacy (`tm launch`) session's tmux identity (#11090).
//!
//! Why: the rename follow and the legacy rename trust a pane only on the
//! server instance it was read on (#9004). `tm launch` registers before tmux
//! creates the session, so the identity is read once the session exists: the
//! registration's capture task
//! ([`crate::daemon::services::session_service::spawn_pid_capture`]) waits for
//! it, bounded, then reads the identity ahead of its claude-pid search.
//! What: [`DaemonState::record_tmux_identity`] stores
//! [`crate::session_manager::pane_identity::capture`]'s answer only when all
//! three fields are read and the record still names the same session.
//! Test: `a_launch_session_records_its_pane_identity_11090`,
//! `an_unreadable_identity_is_never_stored_11090`,
//! `a_launch_registered_before_its_tmux_session_records_its_identity_11090`.

use crate::core::session::{SessionId, TmuxIdentity};
use crate::session_manager::ManagedTmuxDriver;
use crate::session_manager::pane_identity;

use super::core::DaemonState;

impl DaemonState {
    /// Read session `id`'s pane identity through `tmux` (the driver of the
    /// session's own server) and store it (#11090).
    ///
    /// What: `false`, storing nothing, when the session is gone, already has
    /// an identity, any field could not be read (fail closed), or the record's
    /// name or socket changed during the read.
    /// Test: `a_launch_session_records_its_pane_identity_11090`,
    /// `an_unreadable_identity_is_never_stored_11090`.
    pub(crate) fn record_tmux_identity(&self, id: SessionId, tmux: &dyn ManagedTmuxDriver) -> bool {
        let Some(before) = self.session(id).filter(|s| s.tmux_identity.is_none()) else {
            return false;
        };
        let (Some(pane_id), Some(server), Some(session_id)) =
            pane_identity::capture(tmux, &before.tmux_name)
        else {
            tracing::warn!(session = %before.tmux_name, "no tmux identity recorded; a rename of this session is not followed (#11090)");
            return false;
        };
        let Some(mut session) = self.sessions.get_mut(&id) else {
            return false;
        };
        if session.tmux_name != before.tmux_name
            || session.tmux_socket != before.tmux_socket
            || session.tmux_identity.is_some()
        {
            return false;
        }
        session.tmux_identity = Some(TmuxIdentity {
            pane_id,
            server,
            session_id,
        });
        true
    }

    /// [`Self::record_tmux_identity`] on the session's own server, through
    /// the real tmux; blocking, so callers run it off the executor (#11090).
    ///
    /// What: nothing is recorded when tmux is refused or absent, or the
    /// stored socket routes to no reachable server (never the default one).
    pub(crate) fn capture_tmux_identity(&self, id: SessionId) -> bool {
        let Some(session) = self.session(id) else {
            return false;
        };
        let Ok(driver) = crate::daemon::tmux::TmuxDriver::discover() else {
            return false;
        };
        let real = crate::session_manager::RealTmuxDriver::from_driver(driver);
        match crate::session_manager::tmux_route::route_to(
            &real,
            &session.tmux_name,
            session.tmux_socket.as_deref(),
        ) {
            Ok(routed) => self.record_tmux_identity(id, &*routed),
            Err(e) => {
                tracing::warn!(session = %session.tmux_name, "no tmux identity recorded: {e} (#11090)");
                false
            }
        }
    }
}
