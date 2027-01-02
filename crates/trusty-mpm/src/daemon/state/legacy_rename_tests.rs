//! Tests for #11090: renaming a legacy (`tm launch`) session, and capturing
//! the tmux identity the rename and the follow rely on. Hermetic: tmux is
//! [`Renaming`], an in-memory driver over [`PaneTmux`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::core::paths::FrameworkPaths;
use crate::core::session::{ControlModel, Session, SessionId, TmuxIdentity};
use crate::daemon::error::DaemonError;
use crate::daemon::state::DaemonState;
use crate::session_manager::pane_identity::PaneIdentity;
use crate::session_manager::rename_follow_tests::{PaneTmux, SERVER};
use crate::session_manager::{ManagedError, ManagedTmuxDriver};

/// [`PaneTmux`] that also answers a session's pane id and records each
/// rename-by-id it is asked for.
struct Renaming {
    inner: Arc<PaneTmux>,
    renames: Mutex<Vec<String>>,
}

impl Renaming {
    fn new(sessions: &[&str], panes: &[(&str, &str, &str)]) -> Self {
        Self {
            inner: PaneTmux::new(sessions, panes),
            renames: Mutex::new(Vec::new()),
        }
    }

    fn renames(&self) -> Vec<String> {
        self.renames.lock().expect("lock").clone()
    }
}

impl ManagedTmuxDriver for Renaming {
    fn create_session(&self, n: &str, w: &str) -> Result<(), ManagedError> {
        self.inner.create_session(n, w)
    }
    fn kill_session(&self, n: &str) -> Result<(), ManagedError> {
        self.inner.kill_session(n)
    }
    fn send_line(&self, n: &str, t: &str) -> Result<(), ManagedError> {
        self.inner.send_line(n, t)
    }
    fn capture(&self, n: &str, l: usize) -> Result<String, ManagedError> {
        self.inner.capture(n, l)
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        self.inner.list_sessions()
    }
    fn get_pane_id(&self, name: &str) -> Option<String> {
        self.inner
            .panes
            .iter()
            .find(|(_, (_, s))| s == name)
            .map(|(p, _)| p.clone())
    }
    fn pane_identity(&self, pane_id: &str) -> Result<PaneIdentity, ManagedError> {
        self.inner.pane_identity(pane_id)
    }
    fn rename_session_id(&self, name: &str, id: &str, new: &str) -> Result<(), ManagedError> {
        self.renames
            .lock()
            .expect("lock")
            .push(format!("{id} {name} -> {new}"));
        Ok(())
    }
}

fn hermetic() -> (DaemonState, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = DaemonState::with_paths(&FrameworkPaths::under(dir.path()));
    (state, dir)
}

fn launch(state: &DaemonState, name: &str, identity: bool) -> SessionId {
    let mut s = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
    s.tmux_name = name.to_owned();
    s.tmux_identity = identity.then(|| TmuxIdentity {
        pane_id: "%5".into(),
        server: SERVER.into(),
        session_id: "$7".into(),
    });
    let id = s.id;
    state.register_session(s);
    id
}

/// `tm sessions rename tm-repoa tm-api`: the tmux session is renamed by the
/// `$N` id of the pane the record captured, and the record carries the name.
/// Test: this function IS the test.
#[test]
fn a_launch_session_is_renamed_with_its_tmux_session_11090() {
    let tmux = Renaming::new(&["tm-repoa"], &[("%5", SERVER, "tm-repoa")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-repoa", true);

    let renamed = state
        .rename_legacy_session_on("tm-repoa", "tm-api", &tmux, &HashSet::new())
        .expect("renamed");

    assert_eq!(renamed.tmux_name, "tm-api");
    assert_eq!(tmux.renames(), vec!["$7 tm-repoa -> tm-api".to_owned()]);
    assert_eq!(state.find_session("tm-api").expect("new name").id, id);
    assert!(state.find_session("tm-repoa").is_err());
}

/// A name a managed record or another launch session holds is auto-suffixed,
/// as the managed route does (#3692).
/// Test: this function IS the test.
#[test]
fn a_taken_name_is_auto_suffixed_11090() {
    let tmux = Renaming::new(&["tm-repoa"], &[("%5", SERVER, "tm-repoa")]);
    let (state, _dir) = hermetic();
    launch(&state, "tm-repoa", true);
    launch(&state, "tm-api-02", false);
    let managed: HashSet<String> = ["tm-api".to_owned()].into();

    let renamed = state
        .rename_legacy_session_on("tm-repoa", "tm-api", &tmux, &managed)
        .expect("renamed");

    assert_eq!(renamed.tmux_name, "tm-api-03");
}

/// A live session the record cannot prove its own (no identity) is never
/// renamed in tmux, and the record keeps its name.
/// Test: this function IS the test.
#[test]
fn a_session_with_no_identity_is_not_renamed_in_tmux_11090() {
    let tmux = Renaming::new(&["tm-repoa"], &[("%5", SERVER, "tm-repoa")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-repoa", false);

    let err = state
        .rename_legacy_session_on("tm-repoa", "tm-api", &tmux, &HashSet::new())
        .expect_err("refused");

    assert!(matches!(err, DaemonError::InvalidRequest(_)), "{err:?}");
    assert!(tmux.renames().is_empty());
    assert_eq!(
        state.session(id).map(|s| s.tmux_name).as_deref(),
        Some("tm-repoa")
    );
}

/// An invalid name or an unknown session is refused before any tmux call.
/// Test: this function IS the test.
#[test]
fn an_invalid_name_is_refused_before_tmux_11090() {
    let tmux = Renaming::new(&["tm-repoa"], &[("%5", SERVER, "tm-repoa")]);
    let (state, _dir) = hermetic();
    launch(&state, "tm-repoa", true);

    let bad = state.rename_legacy_session_on("tm-repoa", "a b", &tmux, &HashSet::new());
    assert!(
        matches!(bad, Err(DaemonError::InvalidRequest(_))),
        "{bad:?}"
    );
    let unknown = state.rename_legacy_session_on("tm-nope", "tm-x", &tmux, &HashSet::new());
    assert!(
        matches!(unknown, Err(DaemonError::SessionNotFound { .. })),
        "{unknown:?}"
    );
    assert!(tmux.renames().is_empty());
    assert_eq!(
        tmux.inner.lists.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

/// The daemon records the pane, server instance and `$N` of a launch
/// session once its tmux session exists.
/// Test: this function IS the test.
#[test]
fn a_launch_session_records_its_pane_identity_11090() {
    let tmux = Renaming::new(&["tm-repoa"], &[("%5", SERVER, "tm-repoa")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-repoa", false);

    assert!(state.record_tmux_identity(id, &tmux));
    assert_eq!(
        state.session(id).and_then(|s| s.tmux_identity),
        Some(TmuxIdentity {
            pane_id: "%5".into(),
            server: SERVER.into(),
            session_id: "$7".into(),
        })
    );
}

/// Fail closed: a session whose pane cannot be read stores no identity, so
/// it is never followed.
/// Test: this function IS the test.
#[test]
fn an_unreadable_identity_is_never_stored_11090() {
    let tmux = Renaming::new(&["tm-other"], &[]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-repoa", false);

    assert!(!state.record_tmux_identity(id, &tmux));
    assert_eq!(state.session(id).and_then(|s| s.tmux_identity), None);
}
