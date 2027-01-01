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

/// A repository with one commit at `dir`.
fn committed(dir: &Path) {
    init(dir);
    let identity = ["-c", "user.email=t@t", "-c", "user.name=t"];
    let commit = [
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
    ];
    git(dir, &[&identity[..], &commit, &["-m", "init"]].concat());
}

/// #14431: every healthy layout around a bare repository has a readable origin.
///
/// What: `tool.git`, `b` with a bare `.git`, and `a` with `.bare` and a `.git`
/// file; each with a worktree. Git reports "no origin" for the first when the
/// call does not name it, and the second has no work tree where `.git` is.
#[test]
fn every_bare_layout_belongs_to_its_origin_owner_14431() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let source = base.join("source");
    committed(&source);
    let mut dirs = vec![base.join("tool.git"), base.join("tool.git/refs")];
    for store in ["tool.git", "b/.git", "a/.bare"] {
        let store = base.join(store);
        git(
            &source,
            &["clone", "-q", "--bare", ".", store.to_str().unwrap()],
        );
        let url = "https://github.com/acme/tool.git";
        git(&store, &["--git-dir=.", "remote", "set-url", "origin", url]);
        let wt = store.with_file_name("wt");
        let add = ["--git-dir=.", "worktree", "add", "-q", "-b", "feat"];
        git(&store, &[&add[..], &[wt.to_str().unwrap()]].concat());
        dirs.push(wt);
    }
    std::fs::write(base.join("a/.git"), "gitdir: ./.bare\n").unwrap();
    dirs.extend([base.join("a"), base.join("b")]);
    for dir in dirs {
        let owner = owner_for(&dir, &repos);
        assert_eq!(owner, Ok(Some("acme".to_owned())), "{}", dir.display());
    }
}

/// #14431: git walks past a damaged `.git` directory and answers for the
/// repository around it; that is an error, whether or not that one has an
/// origin. An empty `.git` directory still belongs to the repository around it.
#[test]
fn a_damaged_repository_never_takes_the_owner_around_it_14431() {
    let (_tmp, base) = root();
    let repos = base.join("repos");
    let home = base.join("home");
    let project = home.join("work").join("x");
    init(&home);
    init(&project);
    std::fs::remove_file(project.join(".git").join("HEAD")).unwrap();
    let empty = home.join("empty");
    std::fs::create_dir_all(empty.join(".git")).unwrap();

    let why = owner_for(&project, &repos).expect_err("no origin around it");
    assert!(why.contains("work/x/.git"), "{why}");
    assert_eq!(owner_for(&empty, &repos), Ok(None));

    let url = "https://github.com/acme/dotfiles.git";
    git(&home, &["remote", "add", "origin", url]);
    owner_for(&project, &repos).expect_err("an origin around it");
    assert_eq!(owner_for(&empty, &repos), Ok(Some("acme".to_owned())));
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

/// #14436: one git timeout is retried and the launch gets its owner; two in a
/// row stay an error, which the launch refuses while an owner file exists.
#[test]
fn one_git_timeout_is_retried_and_two_stay_an_error_14436() {
    use crate::core::harness_root::probe_seam;

    let (_tmp, base) = root();
    let repos = base.join("repos");
    std::fs::create_dir_all(repos.join("acme")).unwrap();
    std::fs::write(
        repos.join("acme").join(super::super::schema::OWNER_FILE),
        "",
    )
    .unwrap();
    let project = base.join("outside").join("tool");
    init(&project);
    git(
        &project,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/bobmatnyc/tool.git",
        ],
    );

    probe_seam::time_out_next(1);
    let owner = owner_for(&project, &repos);
    probe_seam::time_out_next(0);
    assert_eq!(owner, Ok(Some("bobmatnyc".to_string())), "retried once");

    probe_seam::time_out_next(2);
    let why = owner_for(&project, &repos).expect_err("a second timeout is an error");
    probe_seam::time_out_next(0);
    assert!(names_a_timeout(&why), "{why}");
    assert!(why.contains("after one retry"), "{why}");
    assert!(policy_at_risk(&repos).is_some(), "so the launch is refused");
}
