//! Tests for the project-folder test and the stages it gates (#13727).
//!
//! Test: this file is the tests.

// The env lock is held across the awaits on purpose; see `project_setup::tests`.
#![allow(clippy::await_holding_lock)]

use std::path::Path;

use serde_json::json;
use trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV;
use trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV;
use trusty_common::uds::server::RpcError;
use trusty_common::PalaceCreatePlanError;

use super::*;
use crate::commands::ensure::identity::{
    palace_name_for,
    tests::{git_project, write_pin},
};
use crate::commands::ensure::project_setup::run_stages;
use crate::commands::ensure::report::StageOutcome;
use crate::commands::test_support::{
    clear_env, search_stub, set_env, stub_memory_socket, tools_state_dir, SeenCalls, ENV_TEST_LOCK,
};

/// Run both stages in `root` against two serving stub daemons; return the
/// outcomes and every method the daemons were asked, search first.
async fn stages_with_daemons(root: &Path, home: Option<&Path>) -> (Vec<StageOutcome>, Vec<String>) {
    let _g = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (searched, search) = search_stub("search.index.create", Ok(json!({"created": true}))).await;
    let remembered = SeenCalls::default();
    let recorder = std::sync::Arc::clone(&remembered);
    let memory = stub_memory_socket(move |method: &str, params| {
        recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((method.to_owned(), params));
        let create = method == "palace_create";
        Box::pin(async move {
            if create {
                Ok(json!({}))
            } else {
                Err(RpcError::new(
                    trusty_common::memory_rpc::CODE_NOT_FOUND,
                    "palace not found",
                ))
            }
        })
    })
    .await;
    set_env(TRUSTY_SEARCH_SOCKET_ENV, search.socket());
    set_env(TRUSTY_MEMORY_SOCKET_ENV, memory.socket());
    let (_, out) = run_stages(root, home).await;
    clear_env(&[TRUSTY_SEARCH_SOCKET_ENV, TRUSTY_MEMORY_SOCKET_ENV]);
    let mut calls = Vec::new();
    for seen in [&searched, &remembered] {
        let seen = seen.lock().unwrap_or_else(|e| e.into_inner());
        calls.extend(seen.iter().map(|(m, _)| m.clone()));
    }
    (out, calls)
}

/// Why: outside a project the palace stage has no name to create and the index
/// stage would register an arbitrary folder, so neither may reach its daemon.
#[tokio::test]
async fn no_project_folder_skips_every_stage_without_a_daemon_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (out, calls) = stages_with_daemons(dir.path(), None).await;
    assert_eq!(out.len(), 3);
    for stage in &out {
        assert_eq!(stage.skipped, Some(REASON), "{}", stage.detail);
        assert!(stage.ok && !stage.changed);
        assert!(stage.detail.contains("`tctl ensure`"), "{}", stage.detail);
    }
    assert!(calls.is_empty(), "a skipped stage dialled: {calls:?}");
    assert!(!dir.path().join(".mcp.json").exists());
}

/// Why: an empty git repository is a project; the skip must not widen to it.
#[tokio::test]
async fn an_empty_git_repository_still_runs_both_stages() {
    let (_tmp, root) = git_project("widget", None);
    let (out, calls) = stages_with_daemons(&root, None).await;
    for stage in &out {
        assert_eq!(stage.skipped, None);
        assert!(stage.ok && stage.changed, "{}", stage.detail);
    }
    assert_eq!(
        calls,
        ["search.index.create", "memory.palace_get", "palace_create"]
    );
}

/// Why: a failure must never turn into a skip.
/// What: a folder that does not exist, a file in place of a folder, and a
/// marker that cannot be checked (a `.git` link to itself) each fail every
/// stage, with no daemon call and no `.mcp.json` (#13454).
#[tokio::test]
async fn an_unanswerable_folder_test_fails_the_stages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("gone");
    let file = dir.path().join("file");
    std::fs::write(&file, "").expect("write");
    let looped = dir.path().join("looped");
    std::fs::create_dir(&looped).expect("mkdir");
    std::os::unix::fs::symlink(looped.join(".git"), looped.join(".git")).expect("symlink");
    for root in [&missing, &file, &looped] {
        let (out, calls) = stages_with_daemons(root, None).await;
        assert_eq!(out.len(), 3);
        for stage in &out {
            assert!(!stage.ok, "{} read as no project", root.display());
            assert_eq!(stage.skipped, None);
            assert!(stage.detail.contains("cannot tell"), "{}", stage.detail);
        }
        assert!(calls.is_empty(), "{calls:?}");
        assert!(!root.join(".mcp.json").exists(), "{}", root.display());
    }
}

/// Why: if this test and the palace resolver disagreed, a project would be
/// skipped or a folder with no project would fail again.
/// What: a plain folder, a git repository, a folder below it, and a folder with
/// only a manifest; "missing" here is exactly the resolver's `NoProjectDir`.
#[test]
fn find_agrees_with_the_palace_resolver() {
    let plain = tempfile::tempdir().expect("tempdir");
    let (_tmp, repo) = git_project("widget", None);
    let nested = repo.join("src/deep");
    std::fs::create_dir_all(&nested).expect("mkdir");
    let manifest = tempfile::tempdir().expect("tempdir");
    std::fs::write(manifest.path().join("package.json"), "{}").expect("write");
    for (root, project) in [
        (plain.path(), false),
        (repo.as_path(), true),
        (nested.as_path(), true),
        (manifest.path(), true),
    ] {
        assert_eq!(
            find(root, None).expect("answerable").is_some(),
            project,
            "{}",
            root.display()
        );
        let no_project = matches!(
            palace_name_for(root),
            Err(PalaceCreatePlanError::NoProjectDir { .. })
        );
        assert_eq!(no_project, !project, "{}", root.display());
    }
}

/// Run git in `dir`; the test needs real repositories.
fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

/// Why: whatever marker the home folder holds, neither stage may reach its
/// daemon from it or from a plain folder below it.
/// What: a home with `.trusty-tools`, with a palace pin, and with a git
/// repository, each also reached through a symlink as `home` and as the start.
#[tokio::test]
async fn the_home_folder_is_never_a_project() {
    for marker in ["tools", "pin", "git"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let plain = home.join("Downloads");
        std::fs::create_dir_all(&plain).expect("mkdir");
        match marker {
            "tools" => std::fs::create_dir(tools_state_dir(&home)).expect("mkdir"),
            "pin" => {
                write_pin(&home, "schema_version: 1\npalace: mine\n");
            }
            _ => git(&home, &["init", "-q"]),
        }
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&home, &link).expect("symlink");
        for (start, home) in [
            (&home, &home),
            (&plain, &home),
            (&home, &link),
            (&link.join("Downloads"), &home),
        ] {
            let (out, calls) = stages_with_daemons(start, Some(home)).await;
            let case = format!("{marker}: {} home {}", start.display(), home.display());
            assert_eq!(out.len(), 3, "{case}");
            for stage in &out {
                assert_eq!(stage.skipped, Some(REASON), "{case}: {}", stage.detail);
            }
            assert!(calls.is_empty(), "{case}: {calls:?}");
        }
    }
}

/// Why: refusing the home folder must not hide the projects in it.
/// What: below a home that is a git repository with `.trusty-tools`, a git
/// repository runs both stages and a folder with only a manifest is found; a
/// linked worktree of the home repository is still the home folder.
#[tokio::test]
async fn a_project_below_home_is_found() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = std::fs::canonicalize(tmp.path()).expect("canonicalize");
    std::fs::create_dir(tools_state_dir(&home)).expect("mkdir");
    git(&home, &["init", "-q"]);
    git(&home, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&home, &["worktree", "add", "-q", "linked"]);
    let repo = home.join("repo");
    let manifest = home.join("manifest");
    for dir in [&repo, &manifest] {
        std::fs::create_dir(dir).expect("mkdir");
    }
    git(&repo, &["init", "-q"]);
    std::fs::write(manifest.join("package.json"), "{}").expect("write");

    let (out, calls) = stages_with_daemons(&repo, Some(&home)).await;
    assert!(out.iter().all(|s| s.ok && s.changed), "{out:?}");
    assert_eq!(
        calls,
        ["search.index.create", "memory.palace_get", "palace_create"]
    );
    let found = |start: &Path| find(start, Some(&home)).expect("answerable");
    assert_eq!(found(&repo), Some(repo.clone()));
    assert_eq!(found(&manifest), Some(manifest.clone()));
    assert_eq!(found(&home.join("linked")), None);
}

/// Why: a marked home ends the search, but a folder below it that cannot be
/// checked is still a failure, not a skip.
#[test]
fn an_uncheckable_folder_below_home_is_an_error() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tools_state_dir(home.path())).expect("mkdir");
    let looped = home.path().join("looped");
    std::fs::create_dir(&looped).expect("mkdir");
    std::os::unix::fs::symlink(looped.join(".git"), looped.join(".git")).expect("symlink");
    for start in [looped, home.path().join("gone")] {
        assert!(
            find(&start, Some(home.path())).is_err(),
            "{}",
            start.display()
        );
    }
}

/// Why: an unknown home must not turn a stage failure into a skip.
/// What: with no home, or a home that does not exist, a marked folder is a
/// project; `/` still is not.
#[test]
fn without_a_home_only_the_filesystem_root_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tools_state_dir(dir.path())).expect("mkdir");
    let gone = dir.path().join("gone");
    for home in [None, Some(gone.as_path())] {
        assert!(find(dir.path(), home).expect("answerable").is_some());
        assert_eq!(find(Path::new("/"), home).expect("answerable"), None);
    }
}
