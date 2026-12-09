//! Tests for the `tm fleet init` directory preflight (#8436 code-critic BLOCK).
//!
//! Every refusal test drives [`init`] itself, one case per test, so each one
//! fails on its own against the pre-fix `init` (3d4bff471), which accepted
//! every directory. Each runs under a scratch `<outer>/home`, so a write the
//! old code made still lands inside the scratch tree.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use trusty_common::install_paths::{MPM_DIR_NAME, TOOLS_DIR_NAME};
use trusty_common::workspace_layout::DEFAULT_WORKSPACE_DIR;

use super::super::tests::NO_TMUX;
use super::super::{init, resolve_dir, user_config_path};
use super::{DirRefusal, FLEET_SCAN_BUDGET, check, check_with};

/// `<outer>/home`, so a test can name a real ancestor of the home directory.
struct Scratch {
    outer: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Self {
        let outer = tempfile::tempdir().expect("scratch dir");
        std::fs::create_dir(outer.path().join("home")).expect("scratch home");
        Self { outer }
    }

    fn outer(&self) -> PathBuf {
        std::fs::canonicalize(self.outer.path()).unwrap()
    }

    fn home(&self) -> PathBuf {
        self.outer().join("home")
    }

    /// A git repository at `path`, with `origin` when `remote`.
    fn repo(&self, path: &Path, remote: bool) -> PathBuf {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "--quiet"]);
        if remote {
            git(
                path,
                &["remote", "add", "origin", "https://example.invalid/r.git"],
            );
        }
        path.to_path_buf()
    }

    /// `init` refuses `dir` under this scratch home before writing anything.
    fn refused(&self, dir: &Path) -> DirRefusal {
        refused_under(dir, &self.home())
    }
}

fn git(dir: &Path, args: &[&str]) {
    // #12099: a fixture commit otherwise starts a detached
    // `git maintenance run --auto`, whose `worktree prune` can delete the
    // `.git/worktrees/<id>` record the next `worktree add` has just made.
    let out = super::git()
        .args(trusty_common::git::MAINTENANCE_DISABLE_ARGS)
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// What `init` writes: the target directory, its `.git` and project file, and
/// the user allowlist. Each is `(path, Some((len, mtime)))`, or `None` when
/// the path does not exist.
fn write_set(dir: &Path, home: &Path) -> Vec<(PathBuf, Option<(u64, SystemTime)>)> {
    [
        dir.to_path_buf(),
        dir.join(".git"),
        dir.join(".trusty-mpm.toml"),
        user_config_path(home),
    ]
    .into_iter()
    .map(|path| {
        let meta = std::fs::symlink_metadata(&path).ok();
        let stamp = meta.map(|m| (m.len(), m.modified().expect("mtime")));
        (path, stamp)
    })
    .collect()
}

/// `init` fails with a [`DirRefusal`] and left its write set as it found it:
/// the target was not created, and its `.git`, the project file and the
/// allowlist were neither created nor changed.
fn refused_under(dir: &Path, home: &Path) -> DirRefusal {
    let before = write_set(dir, home);
    let err =
        init(dir, home, false, NO_TMUX).expect_err(&format!("{} must be refused", dir.display()));
    let refusal = err
        .downcast_ref::<DirRefusal>()
        .unwrap_or_else(|| panic!("{}: not a preflight refusal: {err:#}", dir.display()))
        .clone();
    assert_eq!(
        write_set(dir, home),
        before,
        "{}: init changed what it writes",
        dir.display()
    );
    refusal
}

fn assert_workspace_parent(refusal: DirRefusal, dir: &Path, why: &str) {
    match refusal {
        DirRefusal::WorkspaceParent { path, reason } => {
            assert_eq!(path, dir);
            assert!(reason.contains(why), "{dir:?}: {reason}");
        }
        other => panic!("{dir:?}: expected a workspace parent, got {other:?}"),
    }
}

fn assert_unresolvable(refusal: DirRefusal, why: &str) {
    assert!(
        matches!(&refusal, DirRefusal::Unresolvable { reason, .. } if reason.contains(why)),
        "expected Unresolvable({why}), got {refusal:?}"
    );
}

#[test]
fn the_filesystem_root_is_refused() {
    let s = Scratch::new();
    for root in ["/", "/usr/.."] {
        assert_eq!(
            s.refused(Path::new(root)),
            DirRefusal::FilesystemRoot(PathBuf::from("/"))
        );
    }
    // A mount root runs the device comparison. `/dev` is devfs on macOS and
    // devtmpfs on Linux; a host with no separate `/dev` has no mount root to
    // test here, so only this assertion is skipped there.
    let dev = Path::new("/dev");
    let device = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).unwrap();
    if device(dev) != device(Path::new("/")) {
        assert_eq!(
            s.refused(dev),
            DirRefusal::FilesystemRoot(dev.to_path_buf())
        );
    }
}

#[test]
fn the_home_directory_is_refused_however_it_is_spelled() {
    let s = Scratch::new();
    let home = s.home();
    std::fs::create_dir(home.join("sub")).unwrap();
    let link = s.outer().join("home-link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    for spelled in [home.clone(), home.join("sub/.."), link] {
        assert_eq!(
            s.refused(&spelled),
            DirRefusal::Home(home.clone()),
            "{spelled:?}"
        );
    }
}

#[test]
fn a_path_inside_another_work_tree_is_refused() {
    let s = Scratch::new();
    let repo = s.repo(&s.home().join("code/app"), false);
    std::fs::create_dir(repo.join("docs")).unwrap();
    for inner in [repo.join("docs"), repo.join("new/arch")] {
        assert_eq!(
            s.refused(&inner),
            DirRefusal::InsideWorkTree {
                path: inner.clone(),
                work_tree: repo.clone()
            }
        );
    }
}

#[test]
fn a_repository_with_a_remote_is_refused() {
    let s = Scratch::new();
    let cloned = s.repo(&s.home().join("clone"), true);
    assert_eq!(
        s.refused(&cloned),
        DirRefusal::HasRemote {
            path: cloned,
            remotes: "origin".to_owned()
        }
    );
}

#[test]
fn the_projects_root_is_refused_populated_or_not() {
    let s = Scratch::new();
    let root = s.home().join(DEFAULT_WORKSPACE_DIR);
    assert_workspace_parent(s.refused(&root), &root, "projects root");
    s.repo(&root.join("bobmatnyc/trusty-tools"), true);
    assert_workspace_parent(s.refused(&root), &root, "projects root");
}

#[test]
fn an_owner_directory_under_the_projects_root_is_refused() {
    let s = Scratch::new();
    let owner = s.home().join(DEFAULT_WORKSPACE_DIR).join("bobmatnyc");
    s.repo(&owner.join("trusty-tools"), true);
    assert_workspace_parent(s.refused(&owner), &owner, "contains the repository");
}

#[test]
fn a_directory_holding_a_deep_repository_is_refused() {
    let s = Scratch::new();
    let code = s.home().join("code");
    s.repo(&code.join("deep/nested/app"), false);
    assert_workspace_parent(s.refused(&code), &code, "contains the repository");
}

#[test]
fn an_ancestor_of_the_home_directory_is_refused() {
    let s = Scratch::new();
    let outer = s.outer();
    assert_workspace_parent(s.refused(&outer), &outer, "home directory");
}

/// Fail-Open Check: canonicalize cannot finish through a dangling symlink.
#[test]
fn a_dangling_symlink_refuses() {
    let s = Scratch::new();
    let dangling = s.home().join("dangling");
    std::os::unix::fs::symlink(s.home().join("missing"), &dangling).unwrap();
    assert_unresolvable(s.refused(&dangling), "dangling symlink");
}

/// Fail-Open Check: `..` below a directory that does not exist.
#[test]
fn dot_dot_below_a_missing_directory_refuses() {
    let s = Scratch::new();
    assert_unresolvable(s.refused(&s.home().join("nope/../arch")), "`..`");
}

/// Fail-Open Check: the home directory cannot be canonicalized.
#[test]
fn an_unresolvable_home_refuses() {
    let s = Scratch::new();
    let dir = s.outer().join("arch");
    let refusal = refused_under(&dir, &s.outer().join("no-such-home"));
    assert_unresolvable(refusal, "No such file");
    assert!(!dir.exists(), "init created the directory before refusing");
}

/// Restores a directory's permissions on drop, so a failed test still cleans up.
struct Unlock(PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// Fail-Open Check: the repository scan cannot read the target.
#[test]
fn an_unreadable_target_refuses() {
    let s = Scratch::new();
    let unreadable = s.home().join("unreadable");
    std::fs::create_dir(&unreadable).unwrap();
    // Write and search, no read: `init` could write here, the scan cannot list it.
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o300)).unwrap();
    let _unlock = Unlock(unreadable.clone());
    assert_unresolvable(s.refused(&unreadable), "did not finish");
}

/// Fail-Open Check: `git remote` errors on a `.git` git cannot read.
#[test]
fn a_failing_remote_listing_refuses() {
    let s = Scratch::new();
    let broken = s.home().join("broken");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join(".git"), "not a gitdir\n").unwrap();
    let refusal = s.refused(&broken);
    assert!(
        matches!(refusal, DirRefusal::GitProbeFailed { .. }),
        "{refusal:?}"
    );
}

/// `<home>/.trusty-tools/trusty-mpm/config.yaml` holding `yaml`.
fn write_tm_config(home: &Path, yaml: &str) -> PathBuf {
    let config = home.join(TOOLS_DIR_NAME).join("trusty-mpm/config.yaml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, yaml).unwrap();
    config
}

/// Fail-Open Check (critic H1): a config that will not parse hides the
/// configured projects root, so it refuses instead of using the default.
#[test]
fn a_malformed_tm_config_refuses() {
    let s = Scratch::new();
    let config = write_tm_config(&s.home(), "workspace_root_template: [unclosed\n");
    let refusal = s.refused(&s.home().join("arch"));
    assert_unresolvable(refusal, &config.display().to_string());
}

/// Critic H1: every candidate projects root is refused, not only the one
/// that wins by precedence. Here, the configured root.
#[test]
fn the_configured_projects_root_is_refused() {
    let s = Scratch::new();
    let root = s.outer().join("elsewhere");
    write_tm_config(
        &s.home(),
        &format!("workspace_root_template: {}\n", root.display()),
    );
    assert_workspace_parent(s.refused(&root), &root, "projects root");
}

/// `<home>/.trusty-tools/install.toml` holding `body`.
fn write_install_file(home: &Path, body: &str) -> PathBuf {
    let path = trusty_common::install_paths::install_file_path(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    path
}

/// #11821 P3: install.toml's `projects_root` is a candidate root too.
#[test]
fn the_install_file_projects_root_is_refused() {
    let s = Scratch::new();
    let root = s.outer().join("installed");
    write_install_file(
        &s.home(),
        &format!("projects_root = {:?}\n", root.display().to_string()),
    );
    assert_workspace_parent(s.refused(&root), &root, "projects root");
}

/// #11821 P3 Fail-Open Check: a broken install.toml hides the configured
/// root, so it refuses instead of checking only the default.
#[test]
fn a_broken_install_file_refuses() {
    let s = Scratch::new();
    write_install_file(&s.home(), "bogus = 1\n");
    let refusal = s.refused(&s.home().join("arch"));
    assert_unresolvable(refusal, "install.toml");
}

/// Critic M1: `~/.trusty-mpm` holds the `[supervisor] projects` allowlist.
/// It holds no repository here, so the repository scan cannot refuse it.
#[test]
fn the_tm_config_directory_is_refused() {
    let s = Scratch::new();
    let config_dir = s.home().join(MPM_DIR_NAME);
    std::fs::create_dir_all(config_dir.join("sub")).unwrap();
    for dir in [
        config_dir.clone(),
        config_dir.join("sub"),
        config_dir.join("arch"),
    ] {
        assert_eq!(
            s.refused(&dir),
            DirRefusal::ConfigDir {
                path: dir.clone(),
                config_dir: config_dir.clone()
            }
        );
    }
}

/// Critic M1: through a symlinked `~/.trusty-mpm`, the directory holding its
/// real target is refused too.
#[test]
fn a_directory_holding_a_symlinked_tm_config_directory_is_refused() {
    let s = Scratch::new();
    let dotfiles = s.outer().join("dotfiles");
    let real = dotfiles.join("trusty-mpm");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, s.home().join(MPM_DIR_NAME)).unwrap();
    assert_eq!(
        s.refused(&dotfiles),
        DirRefusal::ConfigDir {
            path: dotfiles.clone(),
            config_dir: real
        }
    );
}

/// Fail-Open Check (critic L1): an ancestor `.git` that is a symlink to
/// itself cannot be checked (ELOOP), so it refuses.
#[test]
fn a_looping_ancestor_git_entry_refuses() {
    let s = Scratch::new();
    let code = s.home().join("code");
    std::fs::create_dir(&code).unwrap();
    std::os::unix::fs::symlink(code.join(".git"), code.join(".git")).unwrap();
    match s.refused(&code.join("arch")) {
        DirRefusal::Unresolvable { path, .. } => assert_eq!(path, code.join(".git")),
        other => panic!("expected Unresolvable for the looping .git, got {other:?}"),
    }
}

#[test]
fn the_default_and_a_fresh_directory_pass() {
    let s = Scratch::new();
    let home = s.home();
    // A populated projects root does not block its `architect` child (ruling Q4).
    s.repo(
        &home
            .join(DEFAULT_WORKSPACE_DIR)
            .join("bobmatnyc/trusty-tools"),
        true,
    );
    let default = resolve_dir(None, &home).unwrap();
    assert_eq!(check(&default, &home), Ok(default.clone()));

    let fresh = s.outer().join("fresh");
    std::fs::create_dir(&fresh).unwrap();
    assert_eq!(check(&fresh, &home), Ok(fresh.clone()));
    assert_eq!(check(&fresh.join("a/b"), &home), Ok(fresh.join("a/b")));

    // Through a symlink, the canonical path is what gets checked and written.
    let link = s.outer().join("fresh-link");
    std::os::unix::fs::symlink(&fresh, &link).unwrap();
    assert_eq!(check(&link, &home), Ok(fresh.clone()));

    // A second run over the repository the first run created still passes.
    init(&default, &home, false, NO_TMUX).unwrap();
    assert_eq!(check(&default, &home), Ok(default.clone()));
    let again = init(&default, &home, false, NO_TMUX).unwrap();
    assert!(!again.changed(), "{}", again.render());
}

/// `<home>/code/supervisor`, holding a remote-less repository at `local/`.
fn architect_with_local(s: &Scratch) -> PathBuf {
    let dir = s.home().join("code/supervisor");
    s.repo(&dir.join("local"), false);
    dir
}

/// #8878 R1, FAILS BEFORE: the scan refused `local/` as a child repository.
/// A remote-less `local/` passes, before and after `init` makes its own repo.
#[test]
fn a_private_local_repository_without_a_remote_passes() {
    let s = Scratch::new();
    let dir = architect_with_local(&s);
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
    init(&dir, &s.home(), false, NO_TMUX).unwrap_or_else(|e| panic!("{e:#}"));
    assert!(dir.join(".git").is_dir(), "init made no repository");
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
}

#[test]
fn a_private_local_repository_with_a_remote_is_refused() {
    let s = Scratch::new();
    let dir = s.home().join("code/supervisor");
    s.repo(&dir.join("local"), true);
    assert_workspace_parent(s.refused(&dir), &dir, "has remote(s) origin");
}

#[test]
fn a_repository_nested_in_the_private_local_repository_is_refused() {
    let s = Scratch::new();
    let dir = architect_with_local(&s);
    let nested = s.repo(&dir.join("local/vendor-app/app"), false);
    assert_workspace_parent(
        s.refused(&dir),
        &dir,
        &format!("contains the repository {}", nested.display()),
    );
}

/// Fail-Open Check (critic LOW): a `local/.git` that cannot be stat'ed
/// refuses, naming it; it is never read as "no private repository".
#[test]
fn an_unstatable_private_repository_refuses() {
    let s = Scratch::new();
    let dir = architect_with_local(&s);
    let local = dir.join("local");
    // Read, no search: `local` lists, but `local/.git` cannot be stat'ed.
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o600)).unwrap();
    let _unlock = Unlock(local.clone());
    let refusal = s.refused(&dir);
    assert!(
        matches!(&refusal, DirRefusal::Unresolvable { path, reason }
            if *path == local.join(".git") && reason.contains("Permission denied")),
        "{refusal:?}"
    );
}

/// Fail-Open Check (critic LOW): `git remote` failing on `local/` refuses.
#[test]
fn a_failing_remote_listing_on_the_private_repository_refuses() {
    let s = Scratch::new();
    let dir = s.home().join("code/supervisor");
    // A real `.git` directory git does not accept as a repository.
    std::fs::create_dir_all(dir.join("local/.git")).unwrap();
    let refusal = s.refused(&dir);
    assert!(
        matches!(&refusal, DirRefusal::GitProbeFailed { path, .. } if *path == dir.join("local")),
        "{refusal:?}"
    );
}

/// A symlinked `local`, and a `local/.git` that is a file or a symlink, get
/// no exception: the ordinary scan refuses them.
#[test]
fn a_symlinked_local_repository_is_refused() {
    let s = Scratch::new();
    let elsewhere = s.repo(&s.outer().join("elsewhere"), false);
    let linked = s.home().join("code/linked");
    std::fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(&elsewhere, linked.join("local")).unwrap();

    let gitfile = s.home().join("code/gitfile");
    std::fs::create_dir_all(gitfile.join("local")).unwrap();
    std::fs::write(gitfile.join("local/.git"), "gitdir: /elsewhere\n").unwrap();

    let gitlink = s.home().join("code/gitlink");
    std::fs::create_dir_all(gitlink.join("local")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join(".git"), gitlink.join("local/.git")).unwrap();

    for dir in [linked, gitfile, gitlink] {
        assert_workspace_parent(s.refused(&dir), &dir, "contains the repository");
    }
}

/// Only `<dir>/local` is excepted: a second child repository beside it, a
/// `local` deeper down, and a repository with another name are refused.
#[test]
fn every_other_child_repository_is_still_refused() {
    let s = Scratch::new();
    let beside = architect_with_local(&s);
    let notes = s.repo(&beside.join("notes"), false);
    assert_workspace_parent(
        s.refused(&beside),
        &beside,
        &format!("contains the repository {}", notes.display()),
    );

    let deeper = s.home().join("code/deeper");
    s.repo(&deeper.join("sub/local"), false);
    assert_workspace_parent(s.refused(&deeper), &deeper, "contains the repository");

    let named = s.home().join("code/named");
    s.repo(&named.join("private"), false);
    assert_workspace_parent(s.refused(&named), &named, "contains the repository");
}

/// The other refusals hold when the target has a private `local/`: the home
/// directory, the tm config directory, an ancestor work tree, and a target
/// repository with a remote.
#[test]
fn a_private_local_repository_changes_no_other_refusal() {
    let s = Scratch::new();
    let home = s.home();
    s.repo(&home.join("local"), false);
    assert_eq!(s.refused(&home), DirRefusal::Home(home.clone()));

    let config_dir = home.join(MPM_DIR_NAME);
    s.repo(&config_dir.join("local"), false);
    assert_eq!(
        s.refused(&config_dir),
        DirRefusal::ConfigDir {
            path: config_dir.clone(),
            config_dir: config_dir.clone()
        }
    );

    let repo = s.repo(&home.join("work/app"), false);
    let inner = repo.join("arch");
    s.repo(&inner.join("local"), false);
    assert_eq!(
        s.refused(&inner),
        DirRefusal::InsideWorkTree {
            path: inner.clone(),
            work_tree: repo
        }
    );

    let cloned = s.repo(&home.join("clone"), true);
    s.repo(&cloned.join("local"), false);
    assert_eq!(
        s.refused(&cloned),
        DirRefusal::HasRemote {
            path: cloned,
            remotes: "origin".to_owned()
        }
    );
}

/// `count` empty directories `<parent>/d0000…`, each charged to the scan budget.
fn wide(parent: &Path, count: usize) {
    for i in 0..count {
        std::fs::create_dir_all(parent.join(format!("d{i:04}"))).unwrap();
    }
}

/// An Architect directory as a relaunch finds it: the remote-less repository
/// the first run created, a private `local/` repository, and more plain
/// directories than the shared 256-directory workspace budget.
fn wide_architect(s: &Scratch) -> PathBuf {
    let dir = s.repo(&s.outer().join("architect"), false);
    s.repo(&dir.join("local"), false);
    wide(&dir.join("scripts"), 300);
    wide(&dir.join("local/evidence"), 300);
    dir
}

/// #10355: FAILS BEFORE THE FIX — the 256-directory scan budget ran out and
/// the relaunch was refused as "cannot check it".
#[test]
fn an_architect_dir_wider_than_the_workspace_budget_passes() {
    let s = Scratch::new();
    let dir = wide_architect(&s);
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
}

/// #10355: a repository the old budget never reached is still refused, both
/// beside the private repository and nested inside it. FAILS BEFORE THE FIX:
/// both were "cannot check it", not "contains the repository".
#[test]
fn a_repository_past_the_workspace_budget_is_still_refused() {
    let s = Scratch::new();
    let dir = wide_architect(&s);
    s.repo(&dir.join("zz/deep/project"), false);
    assert_workspace_parent(s.refused(&dir), &dir, "contains the repository");

    let s = Scratch::new();
    let dir = wide_architect(&s);
    s.repo(&dir.join("local/zz/deep/project"), false);
    assert_workspace_parent(s.refused(&dir), &dir, "nested in its private repository");
}

/// #10355: exhausting the wider budget is still a refusal (fail closed), names
/// the budget it hit, and returns promptly instead of walking the whole tree.
#[test]
fn a_tree_wider_than_the_fleet_budget_refuses_in_bounded_time() {
    let s = Scratch::new();
    let dir = s.outer().join("huge");
    let per_dir = 128;
    for i in 0..=(FLEET_SCAN_BUDGET / per_dir) {
        wide(&dir.join(format!("g{i:04}")), per_dir);
    }
    let started = std::time::Instant::now();
    let refusal = s.refused(&dir);
    let elapsed = started.elapsed();
    assert_unresolvable(
        refusal,
        &format!("stopped after checking {FLEET_SCAN_BUDGET} directories"),
    );
    assert!(elapsed < std::time::Duration::from_secs(30), "{elapsed:?}");
}

/// #10457: FAILS BEFORE THE FIX — the shallow scan read only the immediate
/// children of a skip-listed directory, so each of these passed. Covers the
/// target and its private `local/` repository.
#[test]
fn a_repository_deep_in_a_skip_listed_dir_is_refused() {
    for rel in ["node_modules/a/b", "build/x/proj"] {
        let s = Scratch::new();
        let dir = s.outer().join("arch");
        s.repo(&dir.join(rel), false);
        assert_workspace_parent(s.refused(&dir), &dir, "contains the repository");

        let s = Scratch::new();
        let dir = s.outer().join("arch");
        s.repo(&dir.join("local"), false);
        s.repo(&dir.join("local").join(rel), false);
        assert_workspace_parent(s.refused(&dir), &dir, "nested in its private repository");
    }
}

/// #10457: FAILS BEFORE THE FIX — a symlinked directory was probed once and
/// never descended, so a repository below its target passed. Covers the
/// target and its private `local/` repository.
#[test]
fn a_repository_behind_a_symlinked_dir_is_refused() {
    for parent in ["", "local"] {
        let s = Scratch::new();
        let dir = s.outer().join("arch");
        std::fs::create_dir_all(&dir).unwrap();
        if !parent.is_empty() {
            s.repo(&dir.join(parent), false);
        }
        let outside = s.outer().join("outside");
        s.repo(&outside.join("sub"), false);
        std::os::unix::fs::symlink(&outside, dir.join(parent).join("elsewhere")).unwrap();
        assert_unresolvable(
            s.refused(&dir),
            &format!("points to {}, outside", outside.display()),
        );
    }
}

/// #10457: FAILS BEFORE THE FIX — an escaping directory symlink with nothing
/// behind it passed. The scan never follows it, so it refuses instead.
#[test]
fn a_symlink_escaping_the_dir_refuses_without_a_repository() {
    let s = Scratch::new();
    let dir = s.outer().join("arch");
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    let outside = s.outer().join("empty");
    std::fs::create_dir_all(&outside).unwrap();
    let link = dir.join("deep/elsewhere");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert_unresolvable(
        s.refused(&dir),
        &format!(
            "the symlink {} points to {}",
            link.display(),
            outside.display()
        ),
    );
}

/// #10457: FAILS BEFORE THE FIX — `node_modules` was not charged and its 129
/// children fit the 1024-probe shallow cap, so the tree passed. Now it counts
/// against the fleet budget, refuses naming it, and stops promptly.
#[test]
fn a_large_node_modules_refuses_in_bounded_time() {
    let s = Scratch::new();
    let dir = s.outer().join("arch");
    let per_dir = 128;
    for i in 0..=(FLEET_SCAN_BUDGET / per_dir) {
        wide(&dir.join(format!("node_modules/g{i:04}")), per_dir);
    }
    let started = std::time::Instant::now();
    let refusal = s.refused(&dir);
    let elapsed = started.elapsed();
    assert_unresolvable(
        refusal,
        &format!("stopped after checking {FLEET_SCAN_BUDGET} directories, before"),
    );
    eprintln!("#10457: a {FLEET_SCAN_BUDGET}-directory node_modules refused in {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(30), "{elapsed:?}");
}

/// #10457: links that stay inside the directory, as a pnpm `node_modules`
/// makes them, and a symlink cycle, still pass (no-regression guard).
#[test]
fn a_pnpm_style_node_modules_inside_the_dir_passes() {
    let s = Scratch::new();
    let dir = s.repo(&s.outer().join("arch"), false);
    let store = dir.join("node_modules/.pnpm/pkg@1/node_modules/pkg");
    std::fs::create_dir_all(&store).unwrap();
    std::os::unix::fs::symlink(&store, dir.join("node_modules/pkg")).unwrap();
    // A cycle: `.pnpm/back` resolves to `node_modules`. A link to the root
    // itself would be `Found`, since the root is a repository.
    std::os::unix::fs::symlink(Path::new(".."), dir.join("node_modules/.pnpm/back")).unwrap();
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
}

/// A fake `st_dev` reader: `<dir>/local` sits on another filesystem.
fn local_is_a_mount(path: &Path) -> std::io::Result<u64> {
    if path.file_name().is_some_and(|n| n == "local") {
        return Ok(2);
    }
    Ok(1)
}

/// #10457 critic MEDIUM: FAILS BEFORE THE FIX — `local/` was left out of the
/// outer scan before its device was read, and its own scan took its device as
/// the root's, so a mount there passed. A test cannot mount, so the reader is
/// faked; the same directory passes with the real reader.
#[test]
fn a_mount_point_at_local_is_refused() {
    let s = Scratch::new();
    let dir = s.outer().join("arch");
    s.repo(&dir.join("local"), false);
    assert_unresolvable(
        check_with(&dir, &s.home(), local_is_a_mount).expect_err("a mount at local/ must refuse"),
        &format!("{} is a mount point", dir.join("local").display()),
    );
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
}

/// A repository at `path` with one empty commit, so `git worktree add` works.
fn committed_repo(s: &Scratch, path: &Path) -> PathBuf {
    let repo = s.repo(path, false);
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    let commit = ["commit", "--allow-empty", "--quiet", "-m", "seed"];
    let args: Vec<&str> = identity
        .iter()
        .chain(&["-c", "commit.gpgsign=false"])
        .chain(&commit)
        .copied()
        .collect();
    git(&repo, &args);
    repo
}

/// A detached linked worktree of `repo` at `at`, so no branch is made.
fn add_worktree(repo: &Path, at: &Path) -> PathBuf {
    let at_str = at.to_str().expect("utf-8 path");
    let args = [
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        "--detach",
        "--quiet",
    ];
    let mut args = args.to_vec();
    args.push(at_str);
    git(repo, &args);
    at.to_path_buf()
}

/// #10262, FAILS BEFORE THE FIX: the scan took a linked worktree of the
/// directory's own repository for a child project, so a stopped Architect
/// with leftover agent worktrees could not relaunch.
#[test]
fn a_linked_worktree_of_the_dirs_own_repository_passes() {
    let s = Scratch::new();
    let dir = committed_repo(&s, &s.outer().join("architect"));
    s.repo(&dir.join("local"), false);
    let trees = dir.join(".claude/worktrees");
    add_worktree(&dir, &trees.join("agent-a"));
    // One nested in another is still a worktree of the same repository.
    add_worktree(&dir, &trees.join("agent-a/.claude/worktrees/agent-b"));
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
    init(&dir, &s.home(), false, NO_TMUX).unwrap_or_else(|e| panic!("{e:#}"));
}

/// #10262: only the directory's own worktrees are excepted. A worktree of
/// another repository, a forged `.git` file that points into the directory's
/// own worktree records, and a repository inside an own worktree all refuse,
/// and a worktree refusal names the `git worktree` fix.
#[test]
fn a_worktree_that_is_not_the_dirs_own_still_refuses() {
    let s = Scratch::new();
    let other = committed_repo(&s, &s.outer().join("other"));
    let foreign = s.repo(&s.outer().join("foreign"), false);
    let wt = add_worktree(&other, &foreign.join(".claude/worktrees/x"));
    let refusal = s.refused(&foreign);
    assert!(
        refusal.to_string().contains("`git worktree list`"),
        "{refusal}"
    );
    assert_workspace_parent(
        refusal,
        &foreign,
        &format!("`git worktree remove {}`", wt.display()),
    );

    let forged = committed_repo(&s, &s.outer().join("forged"));
    let real = add_worktree(&forged, &forged.join(".claude/worktrees/real"));
    let fake = forged.join(".claude/worktrees/fake");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::copy(real.join(".git"), fake.join(".git")).unwrap();
    assert_workspace_parent(
        s.refused(&forged),
        &forged,
        &format!("contains the repository {}", fake.display()),
    );

    let nested = committed_repo(&s, &s.outer().join("nested"));
    let own = add_worktree(&nested, &nested.join(".claude/worktrees/own"));
    let inner = s.repo(&own.join("project"), false);
    assert_workspace_parent(
        s.refused(&nested),
        &nested,
        &format!("contains the repository {}", inner.display()),
    );
}

/// An own worktree `<outer>/<name>/.claude/worktrees/a` that passes, as
/// `(dir, worktree, record)`, so each case changes one file and nothing else.
fn passing_worktree(s: &Scratch, name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = committed_repo(s, &s.outer().join(name));
    let wt = add_worktree(&dir, &dir.join(".claude/worktrees/a"));
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()), "{name}: control");
    let record = dir.join(".git/worktrees/a");
    (dir, wt, record)
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

/// `dir` refuses because its worktree `wt` was scanned as a repository.
fn assert_wt_scanned(s: &Scratch, dir: &Path, wt: &Path) {
    let why = format!("contains the repository {}", wt.display());
    assert_workspace_parent(s.refused(dir), dir, &why);
}

/// #10262 critic CRITICAL, FAILS BEFORE THE FIX: the record's `commondir`
/// was never read, so a record whose `commondir` names another repository
/// was exempt while git ran that worktree against the foreign repository.
#[test]
fn a_worktree_record_whose_commondir_is_not_the_dirs_own_refuses() {
    let s = Scratch::new();
    let other = committed_repo(&s, &s.outer().join("other"));
    let (dir, wt, record) = passing_worktree(&s, "foreign");
    write(
        &record.join("commondir"),
        &format!("{}\n", other.join(".git").display()),
    );
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, record) = passing_worktree(&s, "missing");
    std::fs::remove_file(record.join("commondir")).unwrap();
    assert_wt_scanned(&s, &dir, &wt);

    // A symlink outside the dir that leads to another repository's `.git`.
    let link = s.outer().join("link-to-other");
    std::os::unix::fs::symlink(other.join(".git"), &link).unwrap();
    let (dir, wt, record) = passing_worktree(&s, "via-symlink");
    write(&record.join("commondir"), &link.display().to_string());
    assert_wt_scanned(&s, &dir, &wt);
}

/// #10262 critic, FAILS BEFORE THE FIX: a record's `config.worktree`, or an
/// `includeIf "onbranch:"` matching only the worktree's branch, gave it config the target's own
/// `git remote` never read, such as a foreign `origin`.
#[test]
fn a_worktree_with_its_own_config_or_remote_refuses() {
    let s = Scratch::new();
    let (dir, wt, record) = passing_worktree(&s, "worktree-config");
    git(&dir, &["config", "extensions.worktreeConfig", "true"]);
    write(&record.join("config.worktree"), "[core]\n\tbare = false\n");
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, _) = passing_worktree(&s, "include-if");
    git(&wt, &["switch", "--quiet", "-c", "wt-only"]);
    let inc = s.outer().join("foreign-remote.inc");
    write(
        &inc,
        "[remote \"origin\"]\n\turl = https://example.invalid/f.git\n",
    );
    let rule = format!(
        "[includeIf \"onbranch:wt-only\"]\n\tpath = {}\n",
        inc.display()
    );
    let config = dir.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&rule);
    write(&config, &text);
    let why = format!("its linked worktree {} has remote(s) origin", wt.display());
    assert_workspace_parent(s.refused(&dir), &dir, &why);
}

/// An own worktree whose record holds `config.worktree` with `text`, as
/// `(dir, worktree, record)`.
fn worktree_with_config(s: &Scratch, name: &str, text: &str) -> (PathBuf, PathBuf, PathBuf) {
    let (dir, wt, record) = passing_worktree(s, name);
    git(&dir, &["config", "extensions.worktreeConfig", "true"]);
    write(&record.join("config.worktree"), text);
    (dir, wt, record)
}

/// #10560, FAILS BEFORE THE FIX: tm itself writes `push.default` into an
/// agent worktree's `config.worktree`, and any such file refused the dir.
#[test]
fn a_worktree_config_holding_only_push_default_passes() {
    let s = Scratch::new();
    // The exact commands tm runs (`inproject.rs`, `worktree_sync.rs`).
    let (dir, wt, _) = passing_worktree(&s, "tm-written");
    git(&dir, &["config", "extensions.worktreeConfig", "true"]);
    git(&wt, &["config", "--worktree", "push.default", "current"]);
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
    init(&dir, &s.home(), false, NO_TMUX).unwrap_or_else(|e| panic!("{e:#}")); // #10560

    // git's case rules: section and name are case-insensitive.
    let text = "# comment\n[Push]\n\tDefault = simple\n[push]\n\tdefault = current\n";
    let (dir, _, _) = worktree_with_config(&s, "mixed-case", text);
    assert_eq!(check(&dir, &s.home()), Ok(dir.clone()));
}

/// #10560: any key other than `push.default` in `config.worktree` still
/// refuses, alone or beside `push.default`, and so does an include, a
/// subsection, or a key that only contains the text.
#[test]
fn a_worktree_config_with_any_other_key_refuses() {
    let s = Scratch::new();
    let push = "[push]\n\tdefault = current\n";
    let cases = [
        ("core", "[core]\n\tbare = false\n".to_owned()),
        (
            "remote",
            format!("{push}[remote \"origin\"]\n\turl = https://example.invalid/f.git\n"),
        ),
        (
            "core-worktree",
            format!("{push}[core]\n\tworktree = /tmp\n"),
        ),
        ("include", format!("{push}[include]\n\tpath = /dev/null\n")),
        (
            "include-if",
            format!("{push}[includeIf \"gitdir:/\"]\n\tpath = /dev/null\n"),
        ),
        (
            "subsection",
            "[push \"x\"]\n\tdefault = current\n".to_owned(),
        ),
        (
            "old-subsection",
            "[push.x]\n\tdefault = current\n".to_owned(),
        ),
        ("longer-name", "[push]\n\tdefaults = current\n".to_owned()),
        (
            "other-name",
            "[push]\n\tautoSetupRemote = true\n".to_owned(),
        ),
        (
            "longer-section",
            "[pushx]\n\tdefault = current\n".to_owned(),
        ),
        (
            "branch",
            "[branch \"push\"]\n\tdefault = current\n".to_owned(),
        ),
    ];
    for (name, text) in cases {
        let (dir, wt, _) = worktree_with_config(&s, name, &text);
        let why = format!("contains the repository {}", wt.display());
        assert_workspace_parent(s.refused(&dir), &dir, &why);
    }
}

/// #10560 Fail-Open Check: a `config.worktree` that is a symlink, not a
/// regular file, unparsable, or unreadable refuses, even when what it leads
/// to holds only `push.default`.
#[test]
fn an_unreadable_or_irregular_worktree_config_refuses() {
    let s = Scratch::new();
    let push = "[push]\n\tdefault = current\n";

    let target = s.outer().join("push-only.config");
    write(&target, push);
    let (dir, wt, record) = passing_worktree(&s, "symlink");
    git(&dir, &["config", "extensions.worktreeConfig", "true"]);
    std::os::unix::fs::symlink(&target, record.join("config.worktree")).unwrap();
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, record) = passing_worktree(&s, "directory");
    std::fs::create_dir(record.join("config.worktree")).unwrap();
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, _) = worktree_with_config(&s, "unparsable", "[push\n\tdefault = current\n");
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, record) = worktree_with_config(&s, "unreadable", push);
    let file = record.join("config.worktree");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_err() {
        assert_wt_scanned(&s, &dir, &wt);
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
}

/// #10262 critic LOW: a record or pointer that leaves the directory, or holds
/// `..`, and a worktree at `local/`, all refuse. The `..` cases FAIL BEFORE
/// THE FIX; the others pin refusals the first round already made.
#[test]
fn a_worktree_record_or_pointer_that_escapes_refuses() {
    let s = Scratch::new();
    let outer = s.outer();

    let (dir, _, _) = passing_worktree(&s, "records-link");
    let moved = outer.join("records-elsewhere");
    std::fs::rename(dir.join(".git/worktrees"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, dir.join(".git/worktrees")).unwrap();
    s.refused(&dir);

    let (dir, _, record) = passing_worktree(&s, "record-link");
    let moved = outer.join("record-elsewhere");
    std::fs::rename(&record, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &record).unwrap();
    s.refused(&dir);

    // The worktree is a symlink out of the dir to a real worktree elsewhere.
    let dir = committed_repo(&s, &outer.join("worktree-link"));
    let real = add_worktree(&dir, &outer.join("real-tree"));
    let link = dir.join(".claude/worktrees/a");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    write(
        &dir.join(".git/worktrees/real-tree/gitdir"),
        &format!("{}\n", link.join(".git").display()),
    );
    s.refused(&dir);

    let (dir, wt, record) = passing_worktree(&s, "dotdot-gitdir");
    let back = dir.join(".claude/worktrees/../worktrees/a/.git");
    write(&record.join("gitdir"), &format!("{}\n", back.display()));
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, _) = passing_worktree(&s, "dotdot-pointer");
    let pointer = dir.join(".git/worktrees/../worktrees/a");
    write(
        &wt.join(".git"),
        &format!("gitdir: {}\n", pointer.display()),
    );
    assert_wt_scanned(&s, &dir, &wt);

    let (dir, wt, record) = passing_worktree(&s, "gitdir-outside");
    let out = outer.join("outside-tree");
    std::fs::create_dir(&out).unwrap();
    write(
        &out.join(".git"),
        &format!("gitdir: {}\n", record.display()),
    );
    write(
        &record.join("gitdir"),
        &format!("{}\n", out.join(".git").display()),
    );
    assert_wt_scanned(&s, &dir, &wt);

    let dir = committed_repo(&s, &outer.join("local-tree"));
    let local = add_worktree(&dir, &dir.join("local"));
    assert_wt_scanned(&s, &dir, &local);
}
