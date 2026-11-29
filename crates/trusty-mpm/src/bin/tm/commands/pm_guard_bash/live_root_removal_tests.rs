//! Tests for the live-root removal guard (#12224).
//!
//! Why: the 2026-11-29 cleanup ran a plain `git worktree remove` on
//! `.worktrees/ta`, tm-ta's live project root, and nothing refused it. Every
//! test here hands the guard a fabricated census, so none reads the operator's
//! session store or tmux server, and every path is under a temp directory.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use trusty_mpm::session_manager::live_roots::{LiveHolder, LiveRoot};

use super::evaluate_live_root_removal;

/// A checkout-shaped worktree at `<tmp>/repo/.worktrees/ta`.
fn worktree(dir: &TempDir) -> PathBuf {
    let root = dir.path().canonicalize().expect("canonical tempdir");
    let wt = root.join("repo/.worktrees/ta");
    std::fs::create_dir_all(&wt).expect("mkdir worktree");
    std::fs::write(wt.join(".git"), "gitdir: /nowhere\n").expect("write .git file");
    wt
}

fn session_at(path: &Path) -> LiveRoot {
    LiveRoot {
        holder: LiveHolder::Session {
            id: "6dd1dcd3-1e25-4e1c-9ba0-8fe379e420a7".into(),
            tmux: "tm-ta".into(),
        },
        path: path.to_path_buf(),
    }
}

fn pane_at(path: &Path) -> LiveRoot {
    LiveRoot {
        holder: LiveHolder::Pane {
            server: "default".into(),
            session: "tm-ta".into(),
            pane: "%7".into(),
        },
        path: path.to_path_buf(),
    }
}

/// Run the guard against a fixed census, from the repository root.
fn verdict(command: &str, cwd: &Path, census: Result<Vec<LiveRoot>, String>) -> Option<String> {
    evaluate_live_root_removal(command, cwd, &|| census.clone())
}

/// Criteria 1 and 3: `git worktree remove` of a live session's root is refused
/// for any caller, and the refusal names the session.
#[test]
fn refuses_worktree_remove_of_a_live_sessions_root_naming_it_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let command = format!("git worktree remove {}", wt.display());
    let reason = verdict(&command, repo, Ok(vec![session_at(&wt)])).expect("must refuse");
    assert!(reason.contains("tm-ta"), "{reason}");
    assert!(reason.contains("6dd1dcd3"), "{reason}");
    // The relative spelling from the repository root resolves to the same tree.
    let relative = verdict(
        "git worktree remove .worktrees/ta",
        repo,
        Ok(vec![session_at(&wt)]),
    );
    assert!(relative.is_some(), "a relative path must refuse too");
}

/// Criteria 2 and 3: a live tmux pane standing in the tree (here, in a
/// subdirectory of it) refuses the removal, and the refusal names the pane.
#[test]
fn refuses_worktree_remove_of_a_live_panes_cwd_naming_it_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let inside = wt.join("crates");
    std::fs::create_dir_all(&inside).expect("mkdir");
    let command = format!("git worktree remove {}", wt.display());
    let reason = verdict(&command, dir.path(), Ok(vec![pane_at(&inside)])).expect("refuse");
    assert!(reason.contains("%7"), "names the pane: {reason}");
    assert!(
        reason.contains("tm-ta"),
        "names the pane's session: {reason}"
    );
}

/// Criterion 4: the refusal holds without `--force` and with every spelling of
/// it, single or doubled.
#[test]
fn refuses_with_and_without_force_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    for flags in ["", "--force ", "-f ", "-f -f ", "--force --force "] {
        let command = format!("git worktree remove {flags}{}", wt.display());
        assert!(
            verdict(&command, dir.path(), Ok(vec![session_at(&wt)])).is_some(),
            "`{command}` must refuse"
        );
    }
    let after = format!("git worktree remove {} --force", wt.display());
    assert!(verdict(&after, dir.path(), Ok(vec![session_at(&wt)])).is_some());
}

/// Criterion 3: an `rm` of the directory, or of a directory holding it, is
/// refused and names the session.
#[test]
fn refuses_rm_of_a_live_root_naming_it_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("mkdir repo .git");
    for command in [
        format!("rm -rf {}", wt.display()),
        format!("rm -r -f {}", wt.display()),
        format!("cd {} && rm -rf .worktrees/ta", repo.display()),
        format!("rm -rf {}", repo.display()),
    ] {
        let reason = verdict(&command, dir.path(), Ok(vec![session_at(&wt)]))
            .unwrap_or_else(|| panic!("`{command}` must refuse"));
        assert!(reason.contains("tm-ta"), "{reason}");
    }
}

/// Fail closed: a census that could not be taken refuses a worktree removal and
/// an `rm` of a checkout, and says so.
#[test]
fn an_unanswerable_census_refuses_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    for command in [
        format!("git worktree remove {}", wt.display()),
        format!("git worktree remove --force {}", wt.display()),
        format!("rm -rf {}", wt.display()),
    ] {
        let reason = verdict(&command, dir.path(), Err("tmux did not answer".into()))
            .unwrap_or_else(|| panic!("`{command}` must refuse on an unknown census"));
        assert!(reason.contains("tmux did not answer"), "{reason}");
    }
}

/// What stays allowed: a tree no live root uses, a file, a plain directory that
/// is no checkout, and commands that remove nothing — the last three without
/// taking the census at all.
#[test]
fn allows_removals_no_live_root_uses_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let other = wt.with_file_name("other");
    std::fs::create_dir_all(&other).expect("mkdir");
    let command = format!("git worktree remove {}", other.display());
    assert_eq!(
        verdict(&command, dir.path(), Ok(vec![session_at(&wt)])),
        None
    );

    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&scratch).expect("mkdir scratch");
    std::fs::write(dir.path().join("f.txt"), "x").expect("write file");
    let asked = Cell::new(false);
    let probe = || {
        asked.set(true);
        Err("must not be asked".to_string())
    };
    for command in [
        format!("rm -rf {}", scratch.display()),
        format!("rm {}", dir.path().join("f.txt").display()),
        "git worktree list".to_string(),
        "cargo test -p trusty-mpm".to_string(),
    ] {
        assert_eq!(
            evaluate_live_root_removal(&command, dir.path(), &probe),
            None,
            "`{command}`"
        );
    }
    assert!(
        !asked.get(),
        "the census is taken only for a candidate root"
    );
}

/// Assert the guard refuses `command`, run from the repository root holding
/// tm-ta's tree, and that the refusal holds every string in `names`.
fn assert_refused_from_repo(command: &str, names: &[&str]) {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let command = command.replace("{other}", &wt.with_file_name("old").display().to_string());
    let reason = verdict(&command, repo, Ok(vec![session_at(&wt)]));
    assert!(reason.is_some(), "`{command}` must refuse");
    let reason = reason.unwrap_or_default();
    for name in names {
        assert!(reason.contains(name), "names `{name}`: {reason}");
    }
}

/// #12224 critic r5 (a): every `git worktree remove` in a chain is judged. The
/// first target is a tree no live root uses; the second, after `&&`, is tm-ta's.
#[test]
fn refuses_a_live_root_named_second_after_and_12224() {
    assert_refused_from_repo(
        "git worktree remove {other} && git worktree remove .worktrees/ta",
        &["tm-ta"],
    );
}

/// #12224 critic r5 (b): the same chain joined by `;`.
#[test]
fn refuses_a_live_root_named_second_after_semicolon_12224() {
    assert_refused_from_repo(
        "git worktree remove {other} ; git worktree remove .worktrees/ta",
        &["tm-ta"],
    );
}

/// #12224 critic r5 (c), #9146: a `cd a || cd b` branch leaves two directories
/// the removal may run in; the one holding the live root must refuse.
#[test]
fn refuses_a_live_root_reached_through_a_cd_branch_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir elsewhere");
    // `cd <repo>` may succeed and skip `cd <elsewhere>`, or fail and run it;
    // the removal may run in either, and the guard must judge both.
    let command = format!(
        "cd {} || cd {} && git worktree remove .worktrees/ta",
        repo.display(),
        elsewhere.display()
    );
    let reason = verdict(&command, dir.path(), Ok(vec![session_at(&wt)]));
    assert!(reason.is_some(), "`{command}` must refuse");
    let reason = reason.unwrap_or_default();
    assert!(reason.contains("tm-ta"), "names the session: {reason}");
}

/// #12224 critic r5 (d): a variable target is refused for every caller, and the
/// refusal quotes it and says to write the path out in full.
#[test]
fn refuses_a_variable_removal_target_12224() {
    assert_refused_from_repo(r#"git worktree remove "$w""#, &["$w", "in full"]);
    assert_refused_from_repo(r#"git worktree remove --force "$w""#, &["$w", "in full"]);
}

/// #12224 critic r5 (e): a command-substitution target is refused the same way.
#[test]
fn refuses_a_command_substitution_removal_target_12224() {
    assert_refused_from_repo(
        r#"git worktree remove "$(cat /tmp/stale-trees)""#,
        &["$(", "in full"],
    );
}

/// #12224 delta critic: a glob target reaches the guard as the literal
/// `.worktrees/t*`, matches no live root, and the shell then expands it to
/// tm-ta's tree. Each glob character is refused the same way.
#[test]
fn refuses_a_glob_removal_target_12224() {
    assert_refused_from_repo("git worktree remove .worktrees/t*", &["t*", "in full"]);
    assert_refused_from_repo("git worktree remove .worktrees/t?", &["t?", "in full"]);
    assert_refused_from_repo(
        "git worktree remove --force .worktrees/[t]a",
        &["[t]a", "in full"],
    );
}

/// #12224 delta critic: a glob or brace outside the last component, and a
/// glob behind a trailing `..`, are refused as unresolved expansions too.
#[test]
fn refuses_a_glob_or_brace_in_any_component_12224() {
    for target in [
        ".wor*/ta",
        ".worktrees/*/",
        ".worktrees/{ta,tb}",
        ".worktrees/t*/..",
    ] {
        assert_refused_from_repo(
            &format!("git worktree remove {target}"),
            &[target, "unresolved shell expansion", "in full"],
        );
    }
}
