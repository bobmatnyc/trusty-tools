//! Tests for the `resume_breaker` doctor row (#14317).
//!
//! Why: the row exists so a counter that stops every automatic resume is
//! visible, with the sessions it holds. Each test pins one verdict.
//! What: corrupt, healthy, absent, and a read-only directory.
//! Test: this file is the test module.

use std::path::PathBuf;

use super::*;

/// A session the daemon would resume by itself: `stopped`, no stop cause.
const HELD: &str = "aaaaaaaa-1111-2222-3333-444444444444";
/// A running session: nothing to resume.
const RUNNING: &str = "bbbbbbbb-1111-2222-3333-444444444444";

/// A framework root whose `session-manager/` holds `sessions.json` with one
/// held and one running record, and `counter` as the counter file when given.
/// Returns the root and the counter's path.
fn fixture(dir: &tempfile::TempDir, counter: Option<&str>) -> (PathBuf, PathBuf) {
    let data_dir = dir.path().join("session-manager");
    std::fs::create_dir_all(&data_dir).expect("create the data dir");
    let record = |id: &str, name: &str, state: &str| {
        format!(
            r#""{id}":{{"id":"{id}","task":"t","tmux_name":"{name}","cwd":"/tmp","state":"{state}","created_at":"2026-12-31T09:00:00Z"}}"#
        )
    };
    let sessions = format!(
        r#"{{"sessions":{{{},{}}}}}"#,
        record(HELD, "tm-held", "stopped"),
        record(RUNNING, "tm-running", "active")
    );
    std::fs::write(data_dir.join("sessions.json"), sessions).expect("write sessions.json");
    let path = data_dir.join(ResumeBreakerStore::FILE_NAME);
    if let Some(body) = counter {
        std::fs::write(&path, body).expect("write the counter");
    }
    (dir.path().to_path_buf(), path)
}

/// Assert `check` warns, names the counter file and the failure, and lists
/// only the held session with its hand-resume command.
fn assert_warns(check: &DoctorCheck, failure: &str) {
    assert_eq!(check.name, "resume_breaker");
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    let message = &check.message;
    assert!(message.contains(ResumeBreakerStore::FILE_NAME), "{message}");
    assert!(message.contains(failure), "{message}");
    assert!(message.contains("1 session(s)"), "{message}");
    assert!(
        message.contains(&format!("tm-held: `tm session resume {HELD}`")),
        "{message}"
    );
    assert!(!message.contains(RUNNING), "{message}");
}

/// #14317: a corrupt counter warns and names the sessions it holds.
///
/// Test: this is the test. On main it does not compile: `check_resume_breaker`
/// does not exist.
#[test]
fn a_corrupt_resume_counter_warns_and_names_the_held_sessions_14317() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, path) = fixture(&dir, Some("{ not json"));
    let check = check_resume_breaker(&root);
    assert_warns(&check, "cannot be parsed");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the counter"),
        "{ not json",
        "the probe never writes the counter"
    );
}

/// #14317: a counter the daemon reads is healthy.
///
/// Test: this is the test.
#[test]
fn a_healthy_resume_counter_is_ok_14317() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, _) = fixture(&dir, Some("{}"));
    let check = check_resume_breaker(&root);
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(check.message.contains("reads cleanly"), "{}", check.message);
}

/// #14317: no counter yet is healthy, and the probe creates none.
///
/// Test: this is the test.
#[test]
fn an_absent_resume_counter_is_ok_14317() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, path) = fixture(&dir, None);
    let check = check_resume_breaker(&root);
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("no resume counter yet"),
        "{}",
        check.message
    );
    assert!(!path.exists(), "the probe never creates the counter");
}

/// #14317: a readable counter in a directory this user cannot write warns,
/// since the daemon's stamp cannot be kept.
///
/// Test: this is the test.
#[test]
fn a_read_only_counter_directory_warns_14317() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, path) = fixture(&dir, Some("{}"));
    let data_dir = path.parent().expect("data dir");
    let read_only = crate::session_manager::worktree_git_fixture::deny_writes(data_dir);
    let check = check_resume_breaker(&root);
    drop(read_only);
    assert_warns(&check, "cannot be written");
}
