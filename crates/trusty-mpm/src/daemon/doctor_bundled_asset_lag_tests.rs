//! Tests for [`super`] — the `bundled_asset_lag` doctor row (#8482).
//!
//! Why: this row is the only surface that can see a binary whose embedded
//! assets lag the repo, so both of its dishonest outcomes have to be pinned:
//! a false `Ok` (the Fail-Open Check — an unreadable source must never read as
//! clean) and a false fire in a foreign repo, where the comparison is
//! meaningless. The skip arm is proved with a reader that panics if called, so
//! "no git command runs against `origin/main`" is an assertion rather than a
//! claim.
//! What: real temp git repos seeded from the checkout's content (#9012) — no
//! mocked git — plus two fold-level cases driven through [`super::report`].
//! Test: this file IS the test module.

use super::*;
use crate::core::content_source::test_support::repo_content;

/// The identity gate's own input, built by hand.
fn identity(owner: &str, repo: &str) -> GithubPath {
    GithubPath {
        owner: owner.to_string(),
        repo: repo.to_string(),
    }
}

/// Run one git command in `dir`, returning whether it succeeded.
fn git(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A temp repo whose `content/skills` tree is committed at
/// `origin/main` and whose `origin` remote is `bobmatnyc/trusty-tools`.
///
/// `mutate` gets the chance to edit the tree before it is committed, so one
/// helper serves the matching, the drifted, and the extra-file cases. Returns
/// `None` when `git` is unavailable, which keeps the suite runnable on a host
/// without it.
fn seeded_repo(mutate: impl Fn(&Path)) -> Option<(tempfile::TempDir, std::path::PathBuf)> {
    let dir = crate::test_support::hermetic_temp_dir();
    let path = dir.path().to_path_buf();
    if !git(&path, &["init", "-q", "-b", "main"]) {
        return None;
    }
    git(&path, &["config", "user.email", "t@example.invalid"]);
    git(&path, &["config", "user.name", "test"]);
    git(&path, &["config", "commit.gpgsign", "false"]);
    git(
        &path,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/bobmatnyc/trusty-tools.git",
        ],
    );

    let assets = path.join(ASSET_DIR);
    for (rel_path, contents) in repo_content().skills() {
        let key = rel_path.trim_start_matches("skills/");
        let dest = assets.join(key);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).expect("create asset parent");
        }
        std::fs::write(&dest, contents).expect("write asset");
    }
    mutate(&path);

    if !git(&path, &["add", "-A", "-f"]) || !git(&path, &["commit", "-q", "-m", "seed"]) {
        return None;
    }
    if !git(&path, &["update-ref", "refs/remotes/origin/main", "HEAD"]) {
        return None;
    }
    Some((dir, path))
}

/// The key this repo's `tm-epic` procedure reference lives under — the exact
/// file whose nine-hour lag (#8482) motivated the row.
const DRIFT_KEY: &str = "tm-epic/references/manual-procedure.md";

/// A tree identical to what this binary embeds must PASS.
///
/// Why: the control for every Warn case below. Without it, a row that warned
/// unconditionally would look correct.
#[test]
fn lag_passes_when_every_asset_matches() {
    let Some((_guard, repo)) = seeded_repo(|_| {}) else {
        return;
    };
    let check = check_bundled_asset_lag(Some(&repo));
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("match `origin/main`"),
        "{}",
        check.message
    );
}

/// One asset differing from the binary's embedded copy must WARN and NAME it.
///
/// Why: this is the #8482 defect in its measured shape — one merged edit to
/// `tm-epic/references/manual-procedure.md` that the installed binary kept
/// overwriting with pre-fix text for nine hours. Naming the file is the whole
/// value: "something drifted" does not tell an operator what is being reverted.
#[test]
fn lag_warns_and_names_the_one_differing_asset() {
    let Some((_guard, repo)) = seeded_repo(|root| {
        let target = root.join(ASSET_DIR).join(DRIFT_KEY);
        assert!(target.is_file(), "fixture must seed {DRIFT_KEY}");
        std::fs::write(
            &target,
            "the text that merged after this binary was built\n",
        )
        .expect("mutate one asset");
    }) else {
        return;
    };
    let check = check_bundled_asset_lag(Some(&repo));
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(
        check.message.contains(DRIFT_KEY),
        "the warning must name the lagging file; got: {}",
        check.message
    );
    assert!(
        check.message.contains("git merge --ff-only origin/main"),
        "the warning must carry the remedy; got: {}",
        check.message
    );
}

/// An asset the repo has and the binary does not embed is lag too.
///
/// Why: the measured incident was an EDIT, but a skill added to `main` after
/// this build is the same defect — the binary deploys a tree the repo has moved
/// past. A comparison folded only over bundle keys would report that clean.
#[test]
fn lag_warns_for_an_asset_the_binary_does_not_embed() {
    let Some((_guard, repo)) = seeded_repo(|root| {
        std::fs::write(
            root.join(ASSET_DIR).join("skill-added-after-this-build.md"),
            "new on main\n",
        )
        .expect("write the added asset");
    }) else {
        return;
    };
    let check = check_bundled_asset_lag(Some(&repo));
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(
        check.message.contains("skill-added-after-this-build.md"),
        "{}",
        check.message
    );
}

/// A repo that is not `bobmatnyc/trusty-tools` must SKIP — and run no git.
///
/// Why: the comparison is meaningless in any other checkout, and firing there
/// would be pure noise. The reader panics if called, so this also proves no git
/// command is issued against `origin/main` on the skip path.
#[test]
fn lag_skips_without_the_trusty_tools_remote() {
    let other = identity("someone-else", "some-project");
    let check = report(Some(&other), &|| {
        unreachable!("a foreign repo must not be read at all")
    });
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("not applicable"),
        "{}",
        check.message
    );
    assert!(
        check.message.contains("someone-else/some-project"),
        "the skip must say what it saw; got: {}",
        check.message
    );
}

/// No `origin` remote at all is the same skip, with the same no-git guarantee.
#[test]
fn lag_skips_without_any_remote() {
    let check = report(None, &|| {
        unreachable!("an unidentifiable repo must not be read at all")
    });
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("no `origin` remote"),
        "{}",
        check.message
    );
}

/// THE FAIL-OPEN CHECK: a source tree that cannot be read is UNKNOWN, never Ok.
///
/// Why: a staleness detector that passes when it cannot read the source is
/// worse than no detector, because it converts "unknown" into "fine". `Unknown`
/// ranks above `Warn` in [`CheckStatus`], so it can never render as healthy.
#[test]
fn lag_is_unknown_when_the_source_is_unreadable() {
    let tt = identity(REPO_OWNER, REPO_NAME);
    let check = report(Some(&tt), &|| {
        (
            RepoAssets::Unreadable("the fixture refused the read".to_string()),
            None,
        )
    });
    assert_eq!(check.status, CheckStatus::Unknown, "{}", check.message);
    assert_ne!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("the fixture refused the read"),
        "the Unknown must carry WHY; got: {}",
        check.message
    );
}

/// The same arm reached through the real git path: the ref does not exist.
///
/// Why: `lag_is_unknown_when_the_source_is_unreadable` proves the fold; this
/// proves [`read_repo_assets`] actually produces `Unreadable` for the most
/// likely real cause — a checkout that has never fetched, or has no network.
#[test]
fn lag_is_unknown_when_origin_main_is_absent() {
    let dir = crate::test_support::hermetic_temp_dir();
    let path = dir.path().to_path_buf();
    if !git(&path, &["init", "-q", "-b", "main"]) {
        return;
    }
    git(
        &path,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/bobmatnyc/trusty-tools.git",
        ],
    );

    let check = check_bundled_asset_lag(Some(&path));
    assert_eq!(check.status, CheckStatus::Unknown, "{}", check.message);
    assert!(
        check.message.contains("git fetch origin"),
        "the Unknown must name the remedy for an unfetched checkout; got: {}",
        check.message
    );
}

/// Not a git repo at all: [`read_repo_assets`] reports why, and never panics.
#[test]
fn lag_is_unknown_outside_a_git_repo() {
    let dir = crate::test_support::hermetic_temp_dir();
    match read_repo_assets(dir.path()) {
        RepoAssets::Unreadable(why) => assert!(!why.is_empty(), "the reason must be stated"),
        RepoAssets::Read { .. } => panic!("a non-repo directory must not read as a source tree"),
    }
}

/// The reader returns one hash per committed asset, keyed the way the bundle is.
#[test]
fn lag_reads_the_committed_tree() {
    let Some((_guard, repo)) = seeded_repo(|_| {}) else {
        return;
    };
    match read_repo_assets(&repo) {
        RepoAssets::Read { hashes, .. } => {
            assert_eq!(
                hashes.len(),
                bundled_key_stamps(&repo_content()).len(),
                "every seeded asset must come back"
            );
            assert!(
                hashes.contains_key(DRIFT_KEY),
                "keys are bundle keys, not repo paths"
            );
        }
        RepoAssets::Unreadable(why) => panic!("the seeded repo must be readable: {why}"),
    }
}

/// The per-key stamps cover exactly the bundle's `skills/*` entries.
///
/// Why: a key set that silently shrank would make the row report clean over a
/// subset of the assets it claims to audit.
#[test]
fn bundled_key_stamps_covers_every_skill_entry() {
    let content = repo_content();
    let expected = content.skills().count();
    let stamps = bundled_key_stamps(&content);
    assert_eq!(stamps.len(), expected);
    assert!(expected > 0, "the content must carry skills at all");
    // The construction is `skill_bundle_stamp`'s own, per entry.
    let (rel_path, contents) = content.skills().next().expect("at least one skill entry");
    let key = rel_path.trim_start_matches("skills/");
    assert_eq!(stamps.get(key), Some(&asset_stamp(rel_path, contents)));
}

/// The build id renders as an instant an operator can compare against a commit.
#[test]
fn build_timestamp_is_an_iso_instant() {
    let rendered = build_timestamp();
    assert!(
        rendered.ends_with('Z') && rendered.contains('T'),
        "expected an ISO-8601 UTC instant, got {rendered}"
    );
}

/// #12689 regression (Fail-Open Check): a `.git` inside the trusty-tools repo
/// that git does not resolve to the project. The old derivation read the
/// parent's `origin`; the row must be `Unknown`, never compared or skipped.
#[test]
fn lag_is_unknown_when_the_git_dir_is_not_rooted_here_12689() {
    let Some((_guard, repo)) = seeded_repo(|_| {}) else {
        return;
    };
    let project = repo.join("nested");
    std::fs::create_dir_all(project.join(".git")).expect("nested .git");
    let check = check_bundled_asset_lag(Some(&project));
    assert_eq!(check.status, CheckStatus::Unknown, "{}", check.message);
    assert!(
        check.message.contains("`origin` remote could not be read"),
        "{}",
        check.message
    );
}

/// Set in the child [`lag_kills_a_hung_git_at_its_budget_12689`] starts.
const HUNG_GIT_CHILD_ENV: &str = "TM_12689_LAG_CHILD";
/// The project directory the child probes.
const HUNG_GIT_PROJECT_ENV: &str = "TM_12689_LAG_PROJECT";
/// The file the hanging `git` stub appends its pid to.
const HUNG_GIT_PIDS_ENV: &str = "TM_12689_LAG_PIDS";

/// #12689 regression: with a `git` that hangs first on `PATH`, the row returns
/// `Unknown` at its probe budget and the `git` child is gone — killed, not
/// left running — when it returns.
///
/// The test binary starts itself again as a child with its own `PATH`, so the
/// hanging stub never reaches a sibling test in this process.
#[test]
fn lag_kills_a_hung_git_at_its_budget_12689() {
    if std::env::var_os(HUNG_GIT_CHILD_ENV).is_some() {
        return hung_git_in_this_process();
    }
    let dir = crate::test_support::hermetic_temp_dir();
    let (bin, project) = (dir.path().join("bin"), dir.path().join("project"));
    std::fs::create_dir_all(&bin).expect("stub bin dir");
    std::fs::create_dir_all(project.join(".git")).expect("project .git");
    let pids = dir.path().join("git.pids");
    let stub = bin.join("git");
    let script = format!(
        "#!/bin/sh\n[ -n \"$TM_12689_WARM\" ] && exit 0\necho $$ >> '{}'\nexec sleep 30\n",
        pids.display()
    );
    trusty_common::exec_stub::write_executable(&stub, &script).expect("write stub");
    // A warm stub: the first exec of a new script can stall on its own.
    let warmed = std::process::Command::new(&stub)
        .env("TM_12689_WARM", "1")
        .status()
        .expect("warm the stub");
    assert!(warmed.success(), "{warmed:?}");
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));

    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args([
            "--exact",
            "daemon::doctor::doctor_bundled_asset_lag::tests::lag_kills_a_hung_git_at_its_budget_12689",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HUNG_GIT_CHILD_ENV, "1")
        .env(HUNG_GIT_PROJECT_ENV, &project)
        .env(HUNG_GIT_PIDS_ENV, &pids)
        .env("PATH", std::env::join_paths(path).expect("PATH"));
    let out = crate::core::bounded_proc::run_bounded(child, std::time::Duration::from_secs(60))
        .unwrap_or_else(|e| panic!("the child {e} (60 s)"));
    assert!(
        out.status.success(),
        "the child failed: {}\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        out.stdout.contains("1 passed"),
        "the child ran no test: {}",
        out.stdout
    );
}

/// The child's half: the row in a doctor-row scope, then a liveness check on
/// every `git` the stub recorded.
fn hung_git_in_this_process() {
    let project =
        std::path::PathBuf::from(std::env::var_os(HUNG_GIT_PROJECT_ENV).expect("project env"));
    let pids = std::path::PathBuf::from(std::env::var_os(HUNG_GIT_PIDS_ENV).expect("pids env"));
    let started = std::time::Instant::now();
    let row = crate::core::doctor_bounded::unknown_on_timeout(CHECK_NAME, || {
        check_bundled_asset_lag(Some(&project))
    });
    let took = started.elapsed();
    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
    let limit = crate::core::doctor_bounded::GIT_PROBE_BUDGET + std::time::Duration::from_secs(2);
    assert!(took < limit, "took {took:?}");
    let recorded = std::fs::read_to_string(&pids).expect("the stub recorded no pid");
    let pids: Vec<i32> = recorded
        .lines()
        .map(|l| l.trim().parse().expect("a pid"))
        .collect();
    assert!(!pids.is_empty(), "no `git` ran, so nothing hung");
    for pid in pids {
        // SAFETY: signal 0 delivers nothing; it only asks whether `pid` exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        let errno = std::io::Error::last_os_error().raw_os_error();
        assert!(
            !alive && errno == Some(libc::ESRCH),
            "git pid {pid} outlived the row (errno {errno:?})"
        );
    }
}
