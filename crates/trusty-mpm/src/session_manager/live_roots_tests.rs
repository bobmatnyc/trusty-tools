//! Tests for the live-root census (#12224).
//!
//! Why: on 2026-11-29 a merged-branch cleanup removed `.worktrees/ta`, the
//! project root of the live session tm-ta. Each test below builds a fake
//! framework root or a private tmux server in a temp directory, so none of them
//! reads the operator's session store or reaches the shared tmux server.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::live_roots::{
    LiveRoot, pane_roots_of, parse_pane_listing, removal_refusal, session_roots,
};

/// The session id tm-ta carried in the incident.
const ID: &str = "6dd1dcd3-1e25-4e1c-9ba0-8fe379e420a7";

/// A repository-shaped temp tree with one worktree at `.worktrees/ta`.
fn worktree(dir: &TempDir) -> PathBuf {
    let root = dir.path().canonicalize().expect("canonical tempdir");
    let wt = root.join("repo/.worktrees/ta");
    std::fs::create_dir_all(&wt).expect("mkdir worktree");
    std::fs::write(wt.join(".git"), "gitdir: /nowhere\n").expect("write .git file");
    wt
}

/// Write a one-record store under `framework/session-manager/`.
fn store_with(framework: &Path, state: &str, workspace: &Path) {
    let dir = framework.join("session-manager");
    std::fs::create_dir_all(&dir).expect("mkdir store dir");
    let ws = serde_json::to_string(workspace).expect("path json");
    let json = format!(
        r#"{{"sessions":{{"{ID}":{{"id":"{ID}","task":"t","tmux_name":"tm-ta","cwd":{ws},"state":"{state}","created_at":"2026-11-29T16:00:00Z","workspace_path":{ws}}}}}}}"#
    );
    std::fs::write(dir.join("sessions.json"), json).expect("write store");
}

/// Criterion 1: a live session's project root refuses its own removal, and the
/// refusal names the session.
#[test]
fn a_live_sessions_project_root_refuses_its_removal_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let framework = dir.path().join("fw");
    store_with(&framework, "active", &wt);

    let roots = session_roots(&framework);
    let reason = removal_refusal(&wt, &roots).expect("a live root must refuse");
    assert!(reason.contains("tm-ta"), "names the session: {reason}");
    assert!(reason.contains(ID), "names the session id: {reason}");
    // Removing a directory that CONTAINS the root deletes it too.
    let parent = wt.parent().expect("parent");
    assert!(
        removal_refusal(parent, &roots).is_some(),
        "the container refuses"
    );
}

/// A tombstoned record's root no longer refuses, and a sibling tree never did.
#[test]
fn a_terminal_record_or_a_sibling_tree_does_not_refuse_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let framework = dir.path().join("fw");
    store_with(&framework, "active", &wt);
    let sibling = wt.with_file_name("other");
    std::fs::create_dir_all(&sibling).expect("mkdir sibling");
    assert_eq!(removal_refusal(&sibling, &session_roots(&framework)), None);

    store_with(&framework, "deleted", &wt);
    assert_eq!(removal_refusal(&wt, &session_roots(&framework)), None);
}

/// Fail closed: a store that exists but does not parse refuses every removal,
/// and an absent store holds no session.
#[test]
fn an_unreadable_store_fails_closed_and_a_missing_one_is_empty_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let framework = dir.path().join("fw");
    assert_eq!(
        session_roots(&framework).expect("missing store"),
        Vec::new()
    );

    let store = framework.join("session-manager");
    std::fs::create_dir_all(&store).expect("mkdir");
    std::fs::write(store.join("sessions.json"), "{not json").expect("write");
    let roots = session_roots(&framework);
    assert!(roots.is_err(), "a corrupt store is an error: {roots:?}");
    let reason = removal_refusal(&wt, &roots).expect("an error must refuse");
    assert!(reason.contains("could not establish"), "{reason}");
}

/// The pane listing parses one root per pane, and a line it cannot read is an
/// error rather than a skipped pane.
#[test]
fn a_pane_listing_parses_and_an_unreadable_line_fails_closed_12224() {
    let roots = parse_pane_listing("default", "tm-ta\t%3\t/repo/.worktrees/ta\n")
        .expect("one well-formed line");
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].path, PathBuf::from("/repo/.worktrees/ta"));
    assert!(roots[0].holder.to_string().contains("tm-ta"));
    assert!(roots[0].holder.to_string().contains("%3"));

    assert!(parse_pane_listing("default", "no tabs here\n").is_err());
    assert!(parse_pane_listing("default", "tm-ta\t%3\t\n").is_err());
    let failed: Result<Vec<LiveRoot>, String> = Err("tmux timed out".into());
    assert!(removal_refusal(Path::new("/repo/.worktrees/ta"), &failed).is_some());
}

/// Criterion 2: a real tmux pane standing in the worktree refuses its removal,
/// and the refusal names the pane's session. Runs on a private server, never
/// the shared default one.
#[test]
fn a_live_tmux_panes_cwd_refuses_its_removal_12224() {
    use crate::test_support::tmux_session::{
        PrivateTmuxServer, ScratchTmuxSession, reserved_session_name,
    };
    if !ScratchTmuxSession::tmux_available("tmux") {
        eprintln!("tmux is not installed; the pane probe has nothing to list");
        return;
    }
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let server = PrivateTmuxServer::new("tmux", "live-root-12224");
    let name = reserved_session_name("live-root-12224");
    let _pane = ScratchTmuxSession::spawn_in_on_socket(
        "tmux",
        Some(server.name()),
        &name,
        Some(&wt),
        "sleep 600",
    );
    let socket_dir = crate::core::tmux_server::ambient_socket_dir();

    let roots = pane_roots_of(&socket_dir, &[server.name().to_owned()]);
    let reason = removal_refusal(&wt, &roots).expect("a pane's cwd must refuse");
    assert!(reason.contains(&name), "names the pane's session: {reason}");
}
