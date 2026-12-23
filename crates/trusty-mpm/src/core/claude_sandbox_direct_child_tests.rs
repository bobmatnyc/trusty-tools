//! #12077 part A: the direct-child tmux check, from injected values only.

use std::path::Path;

use super::*;

/// The `$TMUX` value of a pane on the server at `socket`.
fn tmux_of(socket: &Path) -> String {
    format!("{},4242,3", socket.display())
}

/// #12077 part A: the socket is the field before the last two commas.
#[test]
fn tmux_env_socket_reads_the_socket_field_12077() {
    assert_eq!(tmux_env_socket(None), None);
    assert_eq!(tmux_env_socket(Some("")), None);
    assert_eq!(
        tmux_env_socket(Some("/tmp/tmux-501/default,123,0")),
        Some("/tmp/tmux-501/default")
    );
    assert_eq!(
        tmux_env_socket(Some("/tmp/a,b/sock,1,2")),
        Some("/tmp/a,b/sock")
    );
    // Malformed: returned whole, so it matches no socket.
    assert_eq!(tmux_env_socket(Some("/tmp/x,1")), Some("/tmp/x,1"));
}

/// #12077 part A: an opted-in PM whose `$TMUX` names another socket, or a
/// malformed value, is refused naming the workspace server.
#[test]
fn a_direct_child_off_the_workspace_server_is_refused_12077() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let expected = dir.join("tm-ws-demo-abc123");
    for tmux in [tmux_of(&dir.join("default")), "garbage".to_owned()] {
        let err =
            refuse_direct_child_off_workspace_server(true, SandboxRole::Pm, Some(&tmux), &expected)
                .expect_err("another server is refused");
        let text = err.to_string();
        assert!(text.contains("tm-ws-demo-abc123"), "{text}");
        assert!(text.contains("tmux -L tm-ws-demo-abc123"), "{text}");
        assert!(!text.contains("TM_WORKSPACE_TMUX"), "{text}");
    }
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).expect("mkdir");
    let server = crate::session_manager::launch_server::server_name_for(&workspace);
    let tmux = tmux_of(&dir.join("default"));
    let err = direct_child_tmux_check(true, SessionProfile::Pm, Some(&tmux), dir, &workspace)
        .expect_err("refused");
    assert_eq!(err.server, server);
}

/// #12077 part A controls: outside tmux, on the workspace socket (also
/// through a symlinked directory), not opted in, or the Architect.
#[test]
fn a_direct_child_on_the_workspace_server_or_outside_tmux_is_allowed_12077() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let real = std::fs::canonicalize(tmp.path()).expect("canonical");
    let link = real.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let expected = real.join("tm-ws-demo-abc123");
    let other = tmux_of(&real.join("default"));
    let cases: [(bool, SandboxRole, Option<String>); 6] = [
        (true, SandboxRole::Pm, None),
        (true, SandboxRole::Pm, Some(String::new())),
        (true, SandboxRole::Pm, Some(tmux_of(&expected))),
        (
            true,
            SandboxRole::Pm,
            Some(tmux_of(&link.join("tm-ws-demo-abc123"))),
        ),
        (false, SandboxRole::Pm, Some(other.clone())),
        (true, SandboxRole::Architect, Some(other)),
    ];
    for (opted_in, role, tmux) in cases {
        refuse_direct_child_off_workspace_server(opted_in, role, tmux.as_deref(), &expected)
            .unwrap_or_else(|e| panic!("{opted_in} {role:?} {tmux:?} is allowed: {e}"));
    }
}
