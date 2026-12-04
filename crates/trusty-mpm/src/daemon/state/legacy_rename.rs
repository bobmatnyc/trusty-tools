//! Rename a legacy (`tm launch`) session: its record and its tmux session
//! (#11090).
//!
//! Why: `tm sessions rename` reached managed records only, so a launch
//! session answered "managed session … not found".
//! What: [`DaemonState::rename_legacy_session_on`] applies the managed
//! route's rules (`SessionManager::rename`) to a legacy record: the shared
//! name validator, auto-suffix on a taken name, a tmux rename by the `$N` id
//! of the session whose pane the record captured on the recorded server, and
//! a record-only rename when the live name belongs to another pane.
//! Test: `legacy_rename_tests.rs`.

use std::collections::HashSet;

use crate::core::session::Session;
use crate::daemon::error::DaemonError;
use crate::session_manager::rename::validate_session_name;
use crate::session_manager::{ManagedTmuxDriver, SessionManager};

use super::core::DaemonState;

/// Whether the live session named `name` on `tmux` is `session`'s own: its
/// `$N` id when the recorded pane, on the recorded server, sits in it.
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] when ownership cannot be proved: no
/// recorded identity, or an unreadable one. Nothing is renamed then.
fn owned_session_id(
    session: &Session,
    tmux: &dyn ManagedTmuxDriver,
) -> Result<Option<String>, DaemonError> {
    let refuse = |why: String| {
        DaemonError::InvalidRequest(format!(
            "refusing to rename '{}': {why}; nothing was renamed",
            session.tmux_name
        ))
    };
    let Some(recorded) = session.tmux_identity.as_ref() else {
        return Err(refuse(
            "the session records no tmux pane identity, so its tmux session cannot be proved \
             its own"
                .into(),
        ));
    };
    let live = tmux
        .pane_identity(&recorded.pane_id)
        .map_err(|e| refuse(format!("its pane identity could not be read ({e})")))?;
    let own = live.server == recorded.server
        && live.pane_id == recorded.pane_id
        && live.session_name == session.tmux_name;
    Ok(own.then_some(live.session_id))
}

impl DaemonState {
    /// Rename legacy session `key` (id or name) to `new_name` through `tmux`,
    /// the driver the session's own server is reached by (#11090).
    ///
    /// Why: see the module doc.
    /// What: resolves `key`, validates `new_name` with
    /// [`validate_session_name`], and returns the session unchanged for its
    /// current name. Otherwise lists its server and, when its name is live,
    /// proves ownership ([`owned_session_id`]). The name is auto-suffixed
    /// against the server's live names, every other legacy record and
    /// `managed_held`, as the managed route does (#3692). An owned live
    /// session is renamed by `$N` id; the record is then rewritten only if it
    /// still carries the old name and socket, else the tmux rename is rolled
    /// back. A live name that is not its own renames the record only.
    ///
    /// # Errors
    ///
    /// [`DaemonError::SessionNotFound`] for an unknown key;
    /// [`DaemonError::InvalidRequest`] for an invalid name, an unproved
    /// ownership, or a record changed during the rename;
    /// [`DaemonError::TmuxUnavailable`] when the server cannot be reached,
    /// listed or renamed.
    ///
    /// Test: `a_launch_session_is_renamed_with_its_tmux_session_11090`,
    /// `a_taken_name_is_auto_suffixed_11090`,
    /// `a_session_with_no_identity_is_not_renamed_in_tmux_11090`,
    /// `an_invalid_name_is_refused_before_tmux_11090`.
    pub(crate) fn rename_legacy_session_on(
        &self,
        key: &str,
        new_name: &str,
        tmux: &dyn ManagedTmuxDriver,
        managed_held: &HashSet<String>,
    ) -> Result<Session, DaemonError> {
        let session = self
            .find_session(key)
            .ok_or_else(|| DaemonError::SessionNotFound { id: key.to_owned() })?;
        let new_name = validate_session_name(new_name).map_err(DaemonError::InvalidRequest)?;
        if session.tmux_name == new_name {
            return Ok(session);
        }
        let unreachable =
            |e: crate::session_manager::ManagedError| DaemonError::TmuxUnavailable(e.to_string());
        let routed = crate::session_manager::tmux_route::route_to(
            tmux,
            &session.tmux_name,
            session.tmux_socket.as_deref(),
        )
        .map_err(unreachable)?;
        let live: HashSet<String> = routed
            .list_sessions()
            .map_err(unreachable)?
            .into_iter()
            .collect();
        let name_live = live.contains(&session.tmux_name);
        let owned = if name_live {
            owned_session_id(&session, &*routed)?
        } else {
            None
        };
        let mut taken: HashSet<String> = live;
        taken.extend(managed_held.iter().cloned());
        taken.extend(
            self.sessions
                .iter()
                .filter(|e| *e.key() != session.id)
                .map(|e| e.value().tmux_name.clone()),
        );
        taken.remove(&session.tmux_name);
        let new_name = SessionManager::dedupe_name_against(&new_name, &taken);
        let old = session.tmux_name.clone();
        if let Some(sid) = &owned {
            routed
                .rename_session_id(&old, sid, &new_name)
                .map_err(unreachable)?;
        } else if name_live {
            tracing::warn!(name = %old, "legacy rename: the live tmux session of this name is not this record's own pane; renaming the record only (#11090)");
        }
        let applied = self.sessions.get_mut(&session.id).map(|mut s| {
            let same = s.tmux_name == old && s.tmux_socket == session.tmux_socket;
            if same {
                s.tmux_name = new_name.clone();
            }
            (same, s.clone())
        });
        match (applied, owned) {
            (Some((true, renamed)), _) => Ok(renamed),
            (_, Some(sid)) => {
                let undo = routed.rename_session_id(&new_name, &sid, &old);
                Err(DaemonError::InvalidRequest(match undo {
                    Ok(()) => format!(
                        "session '{old}' changed while tmux was being renamed; the tmux rename \
                         was rolled back — retry the rename"
                    ),
                    Err(e) => format!(
                        "rename half-applied: tmux is now '{new_name}' but the record still says \
                         '{old}', and the rollback failed ({e})"
                    ),
                }))
            }
            (_, None) => Err(DaemonError::InvalidRequest(format!(
                "session '{old}' changed during the rename; nothing was renamed — retry"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "legacy_rename_tests.rs"]
mod tests;
