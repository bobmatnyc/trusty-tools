//! Tests for #11090: a legacy (`tm launch`) session follows a tmux rename by
//! its own pane. Hermetic: every tmux call goes to the in-memory
//! [`PaneTmux`]; no tmux binary runs.

use std::collections::HashSet;
use std::sync::Arc;

use crate::core::paths::FrameworkPaths;
use crate::core::session::{ControlModel, Session, SessionId, TmuxIdentity};
use crate::daemon::state::DaemonState;
use crate::session_manager::rename_follow_tests::{OTHER_SERVER, PaneTmux, SERVER};

/// A state under a scratch root, so a reap's pid-file removal stays there.
fn hermetic() -> (DaemonState, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = DaemonState::with_paths(&FrameworkPaths::under(dir.path()));
    (state, dir)
}

/// Register a launch session named `name` whose pane `pane` was captured on
/// `server`; `None` registers one with no identity.
fn launch(state: &DaemonState, name: &str, pane: Option<(&str, &str)>) -> SessionId {
    let mut s = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
    s.tmux_name = name.to_owned();
    s.tmux_identity = pane.map(|(pane_id, server)| TmuxIdentity {
        pane_id: pane_id.to_owned(),
        server: server.to_owned(),
        session_id: "$3".to_owned(),
    });
    let id = s.id;
    state.register_session(s);
    id
}

fn name_of(state: &DaemonState, id: SessionId) -> Option<String> {
    state.session(id).map(|s| s.tmux_name)
}

/// #11090 regression: `tmux rename-session -t tm-proj tm-renamed` keeps the
/// pane, so the reaper must follow the record to the new name and keep it.
/// Red before the follow pass: the reaper removed the live session.
/// Test: this function IS the test.
#[test]
fn a_renamed_launch_session_is_followed_not_reaped_11090() {
    let tmux = PaneTmux::new(&["tm-renamed"], &[("%5", SERVER, "tm-renamed")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));

    let result = state.reap_following_on(tmux.as_ref(), &HashSet::new());

    assert_eq!(result.reaped, 0, "a renamed live session is not reaped");
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-renamed"));
    let found = state
        .find_session("tm-renamed")
        .expect("resolves by new name");
    assert_eq!(found.id, id);
    assert!(tmux.mutations.lock().expect("lock").is_empty());
}

/// A dead pane (no identity answer) is never followed: the session is
/// reaped as before #11090.
/// Test: this function IS the test.
#[test]
fn a_dead_pane_is_never_followed_11090() {
    let tmux = PaneTmux::new(&["tm-other"], &[]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));

    assert!(
        state
            .follow_legacy_renames_on(tmux.as_ref(), &HashSet::new())
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
    assert_eq!(
        state
            .reap_following_on(tmux.as_ref(), &HashSet::new())
            .reaped,
        1
    );
}

/// A restarted server reused `%5` for another session: the identity names
/// another server instance, so the record is never followed into it.
/// Test: this function IS the test.
#[test]
fn a_pane_on_a_restarted_server_is_never_followed_11090() {
    let tmux = PaneTmux::new(&["tm-stranger"], &[("%5", OTHER_SERVER, "tm-stranger")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));

    assert!(
        state
            .follow_legacy_renames_on(tmux.as_ref(), &HashSet::new())
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
}

/// A session with no recorded identity (capture failed) is never followed.
/// Test: this function IS the test.
#[test]
fn a_session_with_no_identity_is_never_followed_11090() {
    let tmux = PaneTmux::new(&["tm-renamed"], &[("%5", SERVER, "tm-renamed")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", None);

    assert!(
        state
            .follow_legacy_renames_on(tmux.as_ref(), &HashSet::new())
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
}

/// A name a non-terminal managed record holds is never taken, read through
/// the state's own session manager.
/// Test: this function IS the test.
#[tokio::test]
async fn a_name_a_managed_record_holds_is_not_taken_11090() {
    let tmux = PaneTmux::new(&["tm-renamed"], &[("%5", SERVER, "tm-renamed")]);
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = crate::session_manager::SessionManager::new(dir.path(), tmux.clone())
        .await
        .expect("manager");
    let record = crate::session_manager::tests::make_active_test_record("tm-renamed", "t", "/tmp");
    mgr.store.write().await.upsert(record).await.expect("seed");
    let state = DaemonState::with_session_manager(Arc::new(mgr));
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));

    let managed = state.managed_names_for_follow().await;
    assert!(managed.contains("tm-renamed"), "{managed:?}");
    assert!(
        state
            .follow_legacy_renames_on(tmux.as_ref(), &managed)
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
}

/// A name another legacy record carries, on any server, is never taken.
/// Test: this function IS the test.
#[test]
fn a_name_another_launch_session_holds_is_not_taken_11090() {
    let tmux = PaneTmux::new(&["tm-renamed"], &[("%5", SERVER, "tm-renamed")]);
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));
    let mut other = Session::new(SessionId::new(), "/tmp/q", ControlModel::Tmux, None);
    other.tmux_name = "tm-renamed".to_owned();
    other.tmux_socket = Some(std::path::PathBuf::from("/nowhere/tm-ws-x"));
    state.register_session(other);

    assert!(
        state
            .follow_legacy_renames_on(tmux.as_ref(), &HashSet::new())
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
}

/// A workspace-server session is followed on its own server; the default
/// server, which holds a same-named session, is never asked about its pane.
/// Test: this function IS the test.
#[test]
fn a_renamed_workspace_launch_session_is_followed_on_its_own_server_11090() {
    let ws = PaneTmux::new(&["tm-renamed"], &[("%5", SERVER, "tm-renamed")]);
    let mut default = PaneTmux {
        sessions: vec!["tm-proj".to_owned()],
        ..PaneTmux::default()
    };
    default
        .servers
        .insert("tm-ws-proj".to_owned(), Arc::clone(&ws));
    let (state, dir) = hermetic();
    let mut s = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
    s.tmux_name = "tm-proj".to_owned();
    s.tmux_socket = Some(dir.path().join("tm-ws-proj"));
    s.tmux_identity = Some(TmuxIdentity {
        pane_id: "%5".into(),
        server: SERVER.into(),
        session_id: "$3".into(),
    });
    let id = s.id;
    state.register_session(s);

    let followed = state.follow_legacy_renames_on(&default, &HashSet::new());
    assert_eq!(followed.len(), 1, "{followed:?}");
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-renamed"));
}

/// A server that cannot be listed follows nothing and changes no record.
/// Test: this function IS the test.
#[test]
fn an_unlistable_server_follows_nothing_11090() {
    let tmux = PaneTmux {
        list_fails: true,
        panes: [(
            "%5".to_owned(),
            (SERVER.to_owned(), "tm-renamed".to_owned()),
        )]
        .into(),
        ..PaneTmux::default()
    };
    let (state, _dir) = hermetic();
    let id = launch(&state, "tm-proj", Some(("%5", SERVER)));

    assert!(
        state
            .follow_legacy_renames_on(&tmux, &HashSet::new())
            .is_empty()
    );
    assert_eq!(name_of(&state, id).as_deref(), Some("tm-proj"));
}
