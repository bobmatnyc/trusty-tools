//! Which project directories belong to an ordinary git checkout.
//!
//! Every repository here is built in a temp directory with the host's `git`.
//!
//! Test: itself.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use super::ScopeSet;
use super::platform::{
    checkout_root, git_command, is_ordinary_checkout, local_secrets_repo, origin_remote_url,
};
use crate::api::SecretsError;

const WEB: &str = "https://github.com/Acme/Web.git";
/// The remote in the tracked directory's own `config` file.
const TRACKED_REMOTE: &str = "https://github.com/Other/Service.git";

/// `git -C <dir>` with a fixed author, and local paths allowed as remotes.
pub(crate) fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// A checkout at `dir` with one commit and `origin` set to `url`.
fn checkout(dir: &Path, url: &str) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["remote", "add", "origin", url]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
}

/// Commit a directory that holds git's own file names to `repo`, clone `repo`
/// to `clone`, and return the directory's path in the clone.
///
/// The clone's `origin` is [`WEB`]; the directory's `config` names itself as
/// the work tree and [`TRACKED_REMOTE`] as `origin`.
pub(crate) fn clone_with_tracked_git_files(repo: &Path, clone: &Path) -> PathBuf {
    let tracked = Path::new("data").join("own-worktree");
    let config = format!(
        "[core]\n\trepositoryformatversion = 0\n\tworktree = .\n\
         [remote \"origin\"]\n\turl = {TRACKED_REMOTE}\n\
         [trusty \"secrets\"]\n\trepo = Other/Service\n"
    );
    for (name, body) in [
        ("HEAD", "ref: refs/heads/main\n"),
        ("objects/keep", ""),
        ("refs/keep", ""),
        ("config", config.as_str()),
    ] {
        let path = repo.join(&tracked).join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(repo, &["add", "data"]);
    git(repo, &["commit", "-q", "-m", "data"]);
    let (from, to) = (repo.to_str().unwrap(), clone.to_str().unwrap());
    git(repo, &["clone", "-q", from, to]);
    git(clone, &["remote", "set-url", "origin", WEB]);
    let dir = clone.join(tracked);
    assert!(dir.join("HEAD").is_file(), "the clone has the directory");
    dir
}

/// The project vault `dir` resolves to, or the refusal's variant.
fn vault_of(dir: &Path) -> String {
    match ScopeSet::derive(dir, None, None) {
        Ok(scopes) => scopes.project().as_str().to_owned(),
        Err(SecretsError::ScopeUndetermined { .. }) => "undetermined".to_owned(),
        Err(e) => panic!("{e:?}"),
    }
}

/// `dir` resolves to `root` as its checkout and to `vault`.
fn assert_project(dir: &Path, root: &Path, vault: &str) {
    assert_eq!(
        checkout_root(dir).map(|r| r.canonicalize().unwrap()),
        Some(root.canonicalize().unwrap()),
        "{}",
        dir.display()
    );
    assert_eq!(vault_of(dir), vault, "{}", dir.display());
}

/// Why: a project directory must belong to an ordinary git checkout. A
/// tracked directory with git's file names is not one, nor is a directory
/// below it; the rest of the clone keeps the clone's identity.
/// Test: itself.
#[test]
fn a_tracked_directory_with_git_file_names_is_not_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let (repo, clone) = (tmp.path().join("repo"), tmp.path().join("clone"));
    checkout(&repo, WEB);
    let tracked = clone_with_tracked_git_files(&repo, &clone);
    let dirs = [tracked.clone(), tracked.join("objects")];
    let vaults: Vec<String> = dirs.iter().map(|dir| vault_of(dir)).collect();
    assert_eq!(vaults, ["undetermined"; 2], "{dirs:?}");
    for dir in &dirs {
        assert_eq!(checkout_root(dir), None);
        assert_eq!(origin_remote_url(dir), None);
        assert_eq!(local_secrets_repo(dir), None);
    }
    assert_project(&clone, &clone, "trusty/acme/web");
    assert_project(&clone.join("data"), &clone, "trusty/acme/web");
}

/// Why: the check holds whatever `git` answers, so it does not need a git
/// that knows `safe.bareRepository`: the top level must be the nearest
/// directory with a `.git` entry.
/// Test: itself.
#[test]
fn the_top_level_must_be_the_nearest_directory_with_a_git_entry() {
    let tmp = TempDir::new().unwrap();
    let (repo, clone) = (tmp.path().join("repo"), tmp.path().join("clone"));
    checkout(&repo, WEB);
    let tracked = clone_with_tracked_git_files(&repo, &clone);
    assert!(is_ordinary_checkout(&clone, &clone));
    assert!(is_ordinary_checkout(&clone.join("data"), &clone));
    assert!(!is_ordinary_checkout(&tracked, &tracked));
    assert!(!is_ordinary_checkout(&tracked, &repo), "another checkout");
    assert!(!is_ordinary_checkout(tmp.path(), tmp.path()), "no checkout");
}

/// Why: an ordinary checkout's top level is the directory that holds its
/// `.git` entry. A `.git` whose `core.worktree` names another directory is
/// not one, for every git version.
/// Test: itself.
#[test]
fn a_git_entry_that_names_another_top_level_is_not_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let (repo, other) = (tmp.path().join("repo"), tmp.path().join("other"));
    checkout(&repo, WEB);
    std::fs::create_dir(&other).unwrap();
    assert_project(&repo, &repo, "trusty/acme/web");
    git(&repo, &["config", "core.worktree", other.to_str().unwrap()]);
    assert_eq!(checkout_root(&repo), None);
}

/// Why: every git call asks for `safe.bareRepository=explicit` (git 2.38
/// and later), so git does not read the directory's `config` at all.
/// Test: itself.
#[test]
fn git_command_reads_no_repository_outside_a_git_entry() {
    let tmp = TempDir::new().unwrap();
    let (repo, clone) = (tmp.path().join("repo"), tmp.path().join("clone"));
    checkout(&repo, WEB);
    let tracked = clone_with_tracked_git_files(&repo, &clone);
    let git_dir = |dir: &Path| {
        let output = git_command(dir).args(["rev-parse", "--git-dir"]).output();
        output.unwrap().status.success()
    };
    assert!(git_dir(&clone));
    assert!(!git_dir(&tracked), "{}", tracked.display());
}

/// Why: an ordinary clone and its subdirectories are one project.
/// Test: itself.
#[test]
fn a_clone_and_its_subdirectories_are_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    checkout(&repo, WEB);
    let sub = repo.join("src").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    assert_project(&repo, &repo, "trusty/acme/web");
    assert_project(&sub, &repo, "trusty/acme/web");
}

/// Why: a linked worktree has its repository's identity, inside the main
/// checkout or outside it.
/// Test: itself.
#[test]
fn a_linked_worktree_is_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    checkout(&repo, WEB);
    for (branch, tree) in [
        ("inside", repo.join(".worktrees").join("a")),
        ("outside", tmp.path().join("b")),
    ] {
        let path = tree.to_str().unwrap();
        git(&repo, &["worktree", "add", "-q", "-b", branch, path]);
        let sub = tree.join("src");
        std::fs::create_dir(&sub).unwrap();
        assert_project(&tree, &tree, "trusty/acme/web");
        assert_project(&sub, &tree, "trusty/acme/web");
    }
}

/// Why: a submodule is its own project, not its superproject's.
/// Test: itself.
#[test]
fn a_submodule_is_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let (lib, repo) = (tmp.path().join("lib"), tmp.path().join("repo"));
    checkout(&lib, "https://github.com/Acme/Lib.git");
    checkout(&repo, WEB);
    git(
        &repo,
        &[
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    let module = repo.join("vendor").join("lib");
    assert!(module.join(".git").is_file());
    git(
        &module,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/Acme/Lib.git",
        ],
    );
    assert_project(&module, &module, "trusty/acme/lib");
    assert_project(&repo.join("vendor"), &repo, "trusty/acme/web");
}

/// Why: a checkout may keep its repository elsewhere, behind a `.git` file.
/// Test: itself.
#[test]
fn a_checkout_whose_git_entry_is_a_file_is_a_checkout() {
    let tmp = TempDir::new().unwrap();
    let (repo, store) = (tmp.path().join("repo"), tmp.path().join("store"));
    std::fs::create_dir(&repo).unwrap();
    let store = format!("--separate-git-dir={}", store.display());
    git(&repo, &["init", "-q", &store]);
    git(&repo, &["remote", "add", "origin", WEB]);
    assert!(repo.join(".git").is_file());
    assert_project(&repo, &repo, "trusty/acme/web");
}

/// Why: #11346 — a checkout with no `origin` keeps the identity in its own
/// `trusty.secrets.repo`, from a subdirectory too.
/// Test: itself.
#[test]
fn a_checkout_with_only_the_local_repo_key_keeps_its_identity() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let sub = repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &["config", "--local", "trusty.secrets.repo", "Acme/Architect"],
    );
    assert_project(&repo, &repo, "trusty/acme/architect");
    assert_project(&sub, &repo, "trusty/acme/architect");
}
