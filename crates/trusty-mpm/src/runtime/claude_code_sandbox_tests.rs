//! Tests for the managed launch's sandbox step (#12077 AC3), kept out of
//! `claude_code_tests.rs` for its SLOC budget.

/// #12077 AC3: a managed spawn, resume or relaunch that opted in without
/// `TM_WORKSPACE_TMUX=1` is refused naming the workspace tmux server, and
/// writes nothing; with `1` it gets its payload.
#[test]
fn a_managed_launch_refuses_an_opt_in_off_the_workspace_server_12077() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonical");
    let (ws, home, config) = (root.join("ws"), root.join("home"), root.join("cfg"));
    for dir in [&ws, &home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let pm = crate::core::session_profile::SessionProfile::Pm;
    let server = crate::session_manager::launch_server::server_name_for(&ws);
    for tmux in [None, Some("0")] {
        let err = super::managed_sandbox_at(&ws, Some(&home), tmux, &config, pm, true)
            .expect_err("an opt-in off the workspace server is refused");
        let text = err.to_string();
        assert!(text.contains("TM_WORKSPACE_TMUX"), "{text}");
        assert!(text.contains(&server), "{text}");
    }
    assert!(!ws.join(".claude").exists(), "no project write");
    assert!(!config.exists(), "no user-tier write");
    let payload = super::managed_sandbox_at(&ws, Some(&home), Some("1"), &config, pm, true)
        .expect("on the workspace server");
    assert!(payload.is_some());
}
