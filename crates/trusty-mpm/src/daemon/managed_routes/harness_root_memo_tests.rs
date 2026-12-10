//! #13115: the staleness pass resolves each workspace's harness root once.
//!
//! Why: `tm health` lists sessions, which runs `staleness_inputs_under` over
//! every Active/Errored record. Each record forked up to four `git rev-parse`
//! probes through `harness_dir`, so N records in one workspace forked 3N times.
//! What: counts the probes one pass makes through the `probe_seam` in
//! `core::harness_root`, with several records sharing one git workspace, and
//! the probes a second pass makes over linked worktrees.
//! Test: this file.

use std::path::{Path, PathBuf};

use super::summary::staleness_inputs_under;
use super::tests::{fake_base, make_record};
use crate::core::harness_root::{HarnessRootMemo, probe_seam};
use crate::session_manager::{ManagedSessionState, SessionRecord};

/// Records in one workspace; more than the probes a single resolution needs.
const RECORDS: usize = 5;
/// One resolution's probes: `--git-common-dir`, `--git-dir`, `--show-toplevel`,
/// plus `--is-bare-repository` for a bare repository.
const PROBES_PER_RESOLUTION: usize = 4;

fn git_init(ws: &Path) {
    std::fs::create_dir_all(ws).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(ws)
        .status()
        .unwrap();
    assert!(status.success(), "git init {ws:?}");
}

fn records_in(ws: &Path, n: usize) -> Vec<SessionRecord> {
    (0..n)
        .map(|_| {
            let mut r = make_record(None);
            r.state = ManagedSessionState::Active;
            r.workspace_path = Some(ws.to_path_buf());
            r
        })
        .collect()
}

/// Test: N records in one git workspace make at most one resolution's probes.
#[test]
fn one_workspace_probes_git_once_per_pass_13115() {
    let base = fake_base();
    let ws = base.path().join("ws");
    git_init(&ws);

    probe_seam::reset(false);
    let inputs = staleness_inputs_under(records_in(&ws, RECORDS), base.path());

    assert_eq!(inputs.len(), RECORDS, "one input per record");
    let probes = probe_seam::count();
    assert!(
        probes <= PROBES_PER_RESOLUTION,
        "{RECORDS} records in one workspace made {probes} git probes; at most \
         {PROBES_PER_RESOLUTION} (#13115)"
    );
}

/// `git -C <dir> <args>`, asserting success.
fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {dir:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A main checkout with one commit and `n` linked worktrees beside it.
fn repo_with_worktrees(root: &Path, n: usize) -> (PathBuf, Vec<PathBuf>) {
    let main = root.join("main");
    git_init(&main);
    git(&main, &["config", "user.email", "t@example.com"]);
    git(&main, &["config", "user.name", "T"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktrees = (0..n)
        .map(|i| {
            let wt = root.join(format!("wt{i}"));
            let wt_arg = wt.to_str().unwrap();
            git(
                &main,
                &["worktree", "add", "-q", "-b", &format!("b{i}"), wt_arg],
            );
            wt
        })
        .collect();
    (main, worktrees)
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap()
}

/// Test: a second pass over linked worktrees forks no `git` probe (#13115).
#[test]
fn harness_root_probes_once_across_passes_13115() {
    let base = fake_base();
    let (_main, worktrees) = repo_with_worktrees(base.path(), 3);
    let records =
        || -> Vec<SessionRecord> { worktrees.iter().flat_map(|wt| records_in(wt, 1)).collect() };

    probe_seam::reset(false);
    let first = staleness_inputs_under(records(), base.path());
    let after_first = probe_seam::count();
    let second = staleness_inputs_under(records(), base.path());

    assert_eq!(first.len(), 3);
    assert_eq!(second.len(), 3);
    assert!(after_first > 0, "the first pass probes git");
    assert_eq!(
        probe_seam::count() - after_first,
        0,
        "the second pass forked git probes for unchanged worktrees (#13115)"
    );
}

/// Test: a worktree removed after a pass is probed again, not answered stale.
#[test]
fn a_removed_worktree_is_reprobed_not_answered_stale_13115() {
    let base = fake_base();
    let (main, worktrees) = repo_with_worktrees(base.path(), 2);
    let gone = &worktrees[0];

    probe_seam::reset(false);
    assert_eq!(
        canon(&HarnessRootMemo::across_passes().harness_root(gone)),
        canon(&main)
    );
    git(
        &main,
        &["worktree", "remove", "--force", gone.to_str().unwrap()],
    );
    std::fs::create_dir_all(gone).unwrap();

    probe_seam::reset(false);
    let root = HarnessRootMemo::across_passes().harness_root(gone);
    assert!(
        probe_seam::count() > 0,
        "the removed worktree was not re-probed"
    );
    assert_eq!(root, *gone, "a removed worktree read the cached main root");
}

/// Test: a failed probe is not cached; the next pass probes and gets the root.
#[test]
fn a_none_answer_is_not_cached_across_passes_13115() {
    let base = fake_base();
    let (main, worktrees) = repo_with_worktrees(base.path(), 1);
    let wt = &worktrees[0];

    probe_seam::reset(true);
    assert_eq!(HarnessRootMemo::across_passes().harness_root(wt), *wt);

    probe_seam::reset(false);
    let root = HarnessRootMemo::across_passes().harness_root(wt);
    assert!(
        probe_seam::count() > 0,
        "the failed answer was served from cache"
    );
    assert_eq!(canon(&root), canon(&main));
}

/// Test: a `Default` memo (the launch readers' memo) probes git on every pass;
/// only the health pass may read the cross-pass cache.
#[test]
fn a_default_memo_probes_git_on_every_pass_13115() {
    let base = fake_base();
    let (main, worktrees) = repo_with_worktrees(base.path(), 1);
    let wt = &worktrees[0];

    probe_seam::reset(false);
    assert_eq!(
        canon(&HarnessRootMemo::default().harness_root(wt)),
        canon(&main)
    );

    probe_seam::reset(false);
    assert_eq!(
        canon(&HarnessRootMemo::default().harness_root(wt)),
        canon(&main)
    );
    assert!(
        probe_seam::count() > 0,
        "a Default memo read a root cached by an earlier pass"
    );
}

/// Test: deleting the cached main root forces a re-probe, not a stale answer.
#[test]
fn a_deleted_main_root_is_reprobed_13115() {
    let base = fake_base();
    let (main, worktrees) = repo_with_worktrees(base.path(), 1);
    let wt = &worktrees[0];

    probe_seam::reset(false);
    assert_eq!(
        canon(&HarnessRootMemo::across_passes().harness_root(wt)),
        canon(&main)
    );
    std::fs::remove_dir_all(&main).unwrap();

    probe_seam::reset(false);
    let root = HarnessRootMemo::across_passes().harness_root(wt);
    assert!(
        probe_seam::count() > 0,
        "the deleted root was not re-probed"
    );
    assert_eq!(root, *wt, "a deleted main root was answered from cache");
}
