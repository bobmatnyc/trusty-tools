//! The built `tm`: a session start, the folder check and the account step.
//!
//! Why: the account step reads the folder's origin before the start handler
//! runs, so only the built binary shows which of the two answers first.
//! What: each case runs `tm` with a scratch home and no daemon, account or
//! network. A start that gets past both steps stops at the missing daemon.
//! Test: this file IS the test.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use trusty_common::install_paths::MPM_DIR_NAME;
use trusty_mpm::project::worktree_policy::REGISTRY_DIR_NAME;

use crate::common::tm_command_in;

/// The origin the scratch registry pins to a login nobody is logged in as.
const PINNED: &str = "https://github.com/acme-bare/pinned.git";
/// The origin of a registry record that names no login.
const REGISTERED: &str = "https://github.com/acme-bare/registered.git";

/// The two spellings of the start verb, ready for the folder.
const STARTS: [&[&str]; 2] = [
    &["session", "start", "--dir"],
    &["sessions", "start", "--dir"],
];

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

/// A canonical scratch root under `/tmp` with a home whose registry holds one
/// pinned and one unpinned record.
fn scratch() -> (tempfile::TempDir, PathBuf) {
    let guard = tempfile::Builder::new()
        .prefix("tm-test-bare-")
        .tempdir_in("/tmp")
        .expect("scratch");
    let root = guard.path().canonicalize().expect("canonical");
    let registry = root.join("home").join(MPM_DIR_NAME).join(REGISTRY_DIR_NAME);
    std::fs::create_dir_all(&registry).expect("registry dir");
    let projects = serde_json::json!({ "projects": {
        "pinned": {
            "name": "pinned",
            "repo_url": PINNED,
            "default_branch": "main",
            "gh_account": "octo-bare",
        },
        "registered": {
            "name": "registered",
            "repo_url": REGISTERED,
            "default_branch": "main",
        },
    }});
    std::fs::write(registry.join("projects.json"), projects.to_string()).expect("registry");
    (guard, root)
}

/// A bare repository at `root/name`, with `origin` when given.
fn bare_repo(root: &Path, name: &str, origin: Option<&str>) -> PathBuf {
    git(root, &["init", "-q", "--bare", name]);
    let repo = root.join(name);
    if let Some(url) = origin {
        git(&repo, &["--git-dir=.", "config", "remote.origin.url", url]);
    }
    repo
}

/// Run `tm <args> <dir>`, which must fail; returns its stderr.
fn failed_start(root: &Path, args: &[&str], dir: &Path) -> String {
    let out = tm_command_in(&root.join("home"))
        .args(args)
        .arg(dir)
        .env("TRUSTY_MPM_SOCKET", root.join("no.sock"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn tm");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{args:?} must fail: {stderr}");
    stderr
}

/// Inside a checkout the folder check answers before the account step, for a
/// folder with a pinned origin, with none, and with an account named.
#[test]
fn start_bare_shape_in_a_checkout_is_refused_before_the_account_step() {
    let (_guard, root) = scratch();
    let checkout = root.join("checkout");
    std::fs::create_dir(&checkout).expect("checkout");
    git(&checkout, &["init", "-q"]);
    let folders = [
        bare_repo(&checkout, "data", Some(PINNED)),
        bare_repo(&checkout, ".base", None),
    ];
    for folder in folders {
        for args in [
            STARTS[0],
            STARTS[1],
            &["--account", "octo-bare", "sessions", "start", "--dir"][..],
            &["launch"][..],
            &["--account", "octo-bare", "launch"][..],
        ] {
            let stderr = failed_start(&root, args, &folder);
            assert!(
                stderr.contains("Start in the project folder"),
                "{args:?} in {}: {stderr}",
                folder.display()
            );
        }
    }
}

/// A bare repository outside a checkout and a folder below it get past the
/// account step: without an origin, with an origin nobody registered, and with
/// a registered origin that names no login.
#[test]
fn start_bare_shape_outside_a_checkout_passes_the_account_step() {
    let (_guard, root) = scratch();
    for (name, origin) in [
        ("no-origin.git", None),
        (
            "unpinned.git",
            Some("https://github.com/acme-bare/other.git"),
        ),
        ("registered.git", Some(REGISTERED)),
    ] {
        let repo = bare_repo(&root, name, origin);
        for dir in [repo.clone(), repo.join("refs")] {
            for args in STARTS {
                let stderr = failed_start(&root, args, &dir);
                assert!(
                    stderr.contains("cannot be reached"),
                    "{args:?} in {}: {stderr}",
                    dir.display()
                );
            }
        }
    }
}

/// The pin of a bare repository's origin is still checked, also from a folder
/// below it, and so is an account named on the command line.
#[test]
fn start_bare_shape_with_an_unproven_account_is_refused() {
    let (_guard, root) = scratch();
    let pinned = bare_repo(&root, "pinned.git", Some(PINNED));
    let registered = bare_repo(&root, "registered.git", Some(REGISTERED));
    for (dir, args, login) in [
        (
            pinned.clone(),
            &["sessions", "start", "--dir"][..],
            "octo-bare",
        ),
        (
            pinned.join("refs"),
            &["sessions", "start", "--dir"][..],
            "octo-bare",
        ),
        (
            registered,
            &["--account", "named-bare", "sessions", "start", "--dir"][..],
            "named-bare",
        ),
    ] {
        let stderr = failed_start(&root, args, &dir);
        assert!(
            stderr.contains(&format!("gh account '{login}' is not logged in")),
            "{args:?} in {}: {stderr}",
            dir.display()
        );
    }
}

/// A bare-shaped folder that git cannot read as a repository is refused by the
/// account step; the failed read is not taken for a missing origin.
#[test]
fn start_bare_shape_that_git_cannot_read_is_refused() {
    let (_guard, root) = scratch();
    let repo = bare_repo(&root, "broken.git", Some(PINNED));
    std::fs::write(repo.join("HEAD"), "no ref\n").expect("HEAD");
    for args in STARTS {
        let stderr = failed_start(&root, args, &repo);
        assert!(
            stderr.contains("git cannot read the origin"),
            "{args:?}: {stderr}"
        );
    }
}
