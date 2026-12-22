//! A tm or tc proposal binds only an isolated coding directory (#12453).
//!
//! Why: the owner ruled that every assistant may reach Trusty Code, each
//! through its own project directory. These tests use temp directories only,
//! never the real `$HOME`.

use std::path::Path;

use super::super::Target;
use super::super::approvals::{ApprovalError, Approvals, propose};
use super::super::isolation::{ProjectDirRefusal, check_isolated_under};
use super::home;
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// Point `home`'s `project_dir` at `dir`.
fn set_project(home: &AssistantHome, dir: &Path) {
    let body = format!("id = \"assistant\"\nproject_dir = \"{}\"\n", dir.display());
    std::fs::write(home.config_path(), body).expect("config");
}

/// A second instance, `ada`, beside `home`, whose `project_dir` is `dir`.
fn sibling_with_project(home: &AssistantHome, dir: &Path) {
    let root = home.path().parent().expect("assistants root");
    let ada = AssistantHome::under(root, AssistantInstanceId::new("ada").expect("id"));
    std::fs::create_dir_all(ada.path()).expect("ada home");
    let body = format!("id = \"ada\"\nproject_dir = \"{}\"\n", dir.display());
    std::fs::write(ada.config_path(), body).expect("ada config");
}

/// `propose` is refused as not isolated, naming `want`, and records nothing.
async fn refused_as_not_isolated(home: &AssistantHome, want: &str) {
    // See #12453: the instance home stands in for the user home.
    let err = propose(home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect_err("a project_dir that is not isolated is refused");
    let text = err.to_string();
    assert!(text.contains("cannot hand work off"), "{text}");
    assert!(text.contains(want), "{text}");
    assert!(!Approvals::path_for(home).exists());
}

/// Why: #12453 — a project_dir that does not exist binds nothing.
/// Test: itself.
#[tokio::test]
async fn isolated_refuses_a_missing_project_dir() {
    let (root, home) = home();
    set_project(&home, &root.path().join("gone"));
    refused_as_not_isolated(&home, "is not usable").await;
}

/// Why: #12453 — a project_dir that is a file is not a directory.
/// Test: itself.
#[tokio::test]
async fn isolated_refuses_a_project_dir_that_is_a_file() {
    let (_root, home) = home();
    let outside = tempfile::tempdir().expect("outside");
    let file = outside.path().join("notes.txt");
    std::fs::write(&file, "x").expect("file");
    set_project(&home, &file);
    refused_as_not_isolated(&home, "is not a directory").await;
}

/// Why: #12453 — two assistants may not share one coding directory, even
/// when the two configs spell it differently.
/// Test: itself.
#[tokio::test]
async fn isolated_refuses_a_project_dir_another_assistant_uses() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir(project.path().join("sub")).expect("sub");
    set_project(&home, project.path());
    sibling_with_project(&home, &project.path().join("sub").join(".."));
    refused_as_not_isolated(&home, "assistant `ada`").await;
}

/// Why: #12453 — an existing directory no other assistant uses is accepted,
/// and the proposal records the path as configured.
/// Test: itself.
#[tokio::test]
async fn isolated_accepts_a_distinct_existing_directory() {
    let (_root, home) = home();
    let (project, other) = (
        tempfile::tempdir().expect("p"),
        tempfile::tempdir().expect("o"),
    );
    set_project(&home, project.path());
    sibling_with_project(&home, other.path());
    let report = propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("an isolated project_dir is accepted");
    assert_eq!(report.project_dir.as_deref(), Some(project.path()));
}

/// Why: #12453 — the user home is the caller's argument; one that is not
/// known, or does not resolve, refuses the check instead of passing it.
/// Test: itself.
#[tokio::test]
async fn an_unresolvable_user_home_is_refused() {
    let (root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, project.path());
    let missing = root.path().join("no-such-home");
    for user_home in [None, Some(missing.as_path())] {
        let err = propose(&home, user_home, Target::Tc, Some("k"), "build it")
            .await
            .expect_err("an unresolvable user home is refused");
        assert!(
            matches!(
                err,
                ApprovalError::ProjectDirNotIsolated {
                    reason: ProjectDirRefusal::Unchecked { .. },
                    ..
                }
            ),
            "{user_home:?}: {err:?}"
        );
        assert!(!Approvals::path_for(&home).exists());
    }
}

/// Why: #12453 — the user's home is not a coding directory. A temp
/// directory stands in for `$HOME`.
/// Test: itself.
#[test]
fn isolated_refuses_the_users_home() {
    let (_root, home) = home();
    let user = tempfile::tempdir().expect("user home");
    let err = check_isolated_under(&home, user.path(), Some(user.path())).expect_err("home");
    assert!(matches!(err, ProjectDirRefusal::HomeOrParent(_)), "{err:?}");
}

/// Why: #12453 — a directory that contains the user's home is refused too.
/// Test: itself.
#[test]
fn isolated_refuses_a_parent_of_the_users_home() {
    let (_root, home) = home();
    let parent = tempfile::tempdir().expect("parent");
    let user = parent.path().join("owner");
    std::fs::create_dir(&user).expect("user home");
    let err = check_isolated_under(&home, parent.path(), Some(&user)).expect_err("parent");
    assert!(matches!(err, ProjectDirRefusal::HomeOrParent(_)), "{err:?}");
    check_isolated_under(&home, &user.join(".."), Some(&user)).expect_err("parent via ..");
}

/// Why: #12453 — a directory inside the user's home, used by no other
/// assistant, is accepted.
/// Test: itself.
#[test]
fn isolated_accepts_a_directory_inside_the_users_home() {
    let (_root, home) = home();
    let user = tempfile::tempdir().expect("user home");
    let project = user.path().join("code");
    std::fs::create_dir(&project).expect("project");
    check_isolated_under(&home, &project, Some(user.path())).expect("isolated");
}
