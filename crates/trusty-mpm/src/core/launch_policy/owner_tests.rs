//! Tests for owner discovery.

use super::*;
use std::process::Command;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

fn init(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
}

fn root() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    (tmp, base)
}

#[test]
fn a_checkout_under_the_repos_root_belongs_to_its_first_segment() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let project = repos.join("acme").join("widget");
    init(&project);
    assert_eq!(
        owner_for(&project, &repos).unwrap().as_deref(),
        Some("acme")
    );
    let sub = project.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(owner_for(&sub, &repos).unwrap().as_deref(), Some("acme"));
}

#[test]
fn a_linked_worktree_belongs_to_its_main_checkouts_owner() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let project = repos.join("acme").join("widget");
    init(&project);
    git(
        &project,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let wt = base.join("elsewhere").join("agent-x");
    git(&project, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    assert_eq!(owner_for(&wt, &repos).unwrap().as_deref(), Some("acme"));
}

#[test]
fn a_non_git_directory_under_the_tree_uses_its_own_path() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let dir = repos.join("acme").join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(owner_for(&dir, &repos).unwrap().as_deref(), Some("acme"));
}

#[test]
fn a_depth_one_directory_has_no_owner() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let architect = repos.join("architect");
    init(&architect);
    assert_eq!(owner_for(&architect, &repos), Ok(None));
}

#[test]
fn a_checkout_outside_the_tree_belongs_to_its_origin_owner() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    std::fs::create_dir_all(repos.join("BobMatNyc")).unwrap();
    let project = base.join("outside").join("tool");
    init(&project);
    git(
        &project,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:bobmatnyc/tool.git",
        ],
    );
    let owner = owner_for(&project, &repos)
        .unwrap()
        .expect("an origin owner");
    assert!(
        owner.eq_ignore_ascii_case("bobmatnyc"),
        "the origin owner, matched to the on-disk spelling: {owner}"
    );
    assert_eq!(owner, "BobMatNyc");
}

#[test]
fn a_directory_outside_the_tree_with_no_origin_has_no_owner() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let project = base.join("outside").join("tool");
    init(&project);
    assert_eq!(owner_for(&project, &repos), Ok(None));
}

/// #14431: git reports "no origin" for a bare repository the call does not
/// name, which read as "no owner" in the repository and in its worktrees.
#[test]
fn a_bare_repository_and_its_worktree_belong_to_their_origin_owner_14431() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let source = base.join("source");
    init(&source);
    let identity = ["-c", "user.email=t@t", "-c", "user.name=t"];
    let commit = [
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
    ];
    git(&source, &[&identity[..], &commit, &["-m", "init"]].concat());
    git(&source, &["clone", "-q", "--bare", ".", "../tool.git"]);
    let bare = base.join("tool.git");
    let url = "https://github.com/acme/tool.git";
    git(&bare, &["--git-dir=.", "remote", "set-url", "origin", url]);
    let wt = base.join("wt");
    git(
        &bare,
        &[
            "--git-dir=.",
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            "../wt",
        ],
    );
    for dir in [bare.clone(), bare.join("refs"), wt] {
        let owner = owner_for(&dir, &repos).unwrap();
        assert_eq!(owner.as_deref(), Some("acme"), "{}", dir.display());
    }
}

/// #14431: a repository git cannot read is an error, except where the path
/// under the repos root already names the owner.
#[test]
fn a_repository_git_cannot_read_is_an_error_not_ownerless_14431() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let named = repos.join("acme").join("widget");
    for dir in [&base.join("outside"), &repos.join("architect"), &named] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(".git"), "gitdir: /nonexistent/14431\n").unwrap();
    }
    for dir in [base.join("outside"), repos.join("architect")] {
        assert!(owner_for(&dir, &repos).is_err(), "{}", dir.display());
    }
    assert_eq!(owner_for(&named, &repos).unwrap().as_deref(), Some("acme"));
}
