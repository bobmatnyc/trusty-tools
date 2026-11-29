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
/// glob behind a trailing `..`, are refused as non-literal paths too.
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
            &[target, "not a plain literal path", "in full"],
        );
    }
}

/// Every target in `targets` that the guard does NOT refuse as a non-literal
/// path, run from the repository root with tm-ta's tree live. Collects every
/// miss, so one early failure cannot hide the next position.
fn not_refused_as_non_literal(targets: &[&str]) -> Vec<String> {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let mut misses = Vec::new();
    for target in targets {
        let command = format!("git worktree remove {target}");
        let reason = verdict(&command, repo, Ok(vec![session_at(&wt)]));
        match reason {
            Some(r) if r.contains("not a plain literal path") && r.contains("in full") => {}
            other => misses.push(format!("`{command}` -> {other:?}")),
        }
    }
    misses
}

/// Assert both positions of one shape are refused as non-literal.
fn assert_non_literal_refused(non_last: &str, last: &str) {
    let misses = not_refused_as_non_literal(&[non_last, last]);
    assert!(misses.is_empty(), "not refused as non-literal: {misses:#?}");
}

/// #12224 fail-closed: `*` in a non-last and in the last component.
#[test]
fn refuses_a_star_target_12224() {
    assert_non_literal_refused(".wor*/ta", ".worktrees/t*");
}

/// #12224 fail-closed: `?`.
#[test]
fn refuses_a_question_mark_target_12224() {
    assert_non_literal_refused(".worktree?/ta", ".worktrees/t?");
}

/// #12224 fail-closed: `[`.
#[test]
fn refuses_a_bracket_target_12224() {
    assert_non_literal_refused(".worktree[s]/ta", ".worktrees/[t]a");
}

/// #12224 fail-closed: `{`.
#[test]
fn refuses_a_brace_target_12224() {
    assert_non_literal_refused(".{worktrees}/ta", ".worktrees/{ta,tb}");
}

/// #12224 fail-closed: a zsh `(` group, quoted so it reaches the guard as one
/// target.
#[test]
fn refuses_a_paren_target_12224() {
    assert_non_literal_refused(r#"".wor(ktrees)/ta""#, r#"".worktrees/(ta)""#);
}

/// #12224 fail-closed: a zsh `|` alternative, quoted so it reaches the guard
/// as one target.
#[test]
fn refuses_a_pipe_target_12224() {
    assert_non_literal_refused(r#"".worktrees|w/ta""#, r#"".worktrees/ta|tb""#);
}

/// #12224 fail-closed: an ANSI-C `$'…'` quote, which bash decodes to the live
/// tree, and a quoted variable.
#[test]
fn refuses_a_quoted_dollar_target_12224() {
    assert_non_literal_refused("$'.worktrees'/ta", ".worktrees/$'ta'");
    assert_non_literal_refused(r#""$w"/ta"#, r#".worktrees/"$w""#);
}

/// #12224 fail-closed: `#`, on no earlier list. Under zsh `EXTENDED_GLOB`,
/// `s#` means zero or more `s`, so `.worktrees/taa#` matches `ta`.
#[test]
fn refuses_an_unlisted_hash_target_12224() {
    assert_non_literal_refused(".worktreess#/ta", ".worktrees/taa#");
}

/// #12224 fail-closed: ordinary literal paths still reach the census and are
/// judged there. Not live: allowed. Live, with a space: refused by name.
#[test]
fn judges_plain_literal_targets_through_the_census_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let spaced = repo.join(".worktrees/my tree");
    let elsewhere = repo.join(".worktrees/elsewhere");
    let asked = Cell::new(0);
    let census = || {
        asked.set(asked.get() + 1);
        Ok(vec![session_at(&elsewhere)])
    };
    let targets = [
        ".worktrees/ta".to_string(),
        wt.display().to_string(),
        ".worktrees/fix+1_a-b.c".to_string(),
        format!("\"{}\"", spaced.display()),
    ];
    for target in &targets {
        let command = format!("git worktree remove {target}");
        assert_eq!(
            evaluate_live_root_removal(&command, repo, &census),
            None,
            "`{command}`"
        );
    }
    assert_eq!(
        asked.get(),
        targets.len(),
        "every literal reaches the census"
    );

    let command = format!("git worktree remove \"{}\"", spaced.display());
    let reason = verdict(&command, repo, Ok(vec![session_at(&spaced)]));
    assert!(
        reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
        "`{command}` -> {reason:?}"
    );
}

/// Run `command` from the repository root with tm-ta's tree live.
fn verdict_from_repo_with_ta_live(command: &str) -> Option<String> {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    verdict(command, repo, Ok(vec![session_at(&wt)]))
}

/// #12224 delta critic: `cd .wor*` moves the removal into `.worktrees`, so the
/// plain target `ta` is tm-ta's tree. The `cd` directory is judged too.
#[test]
fn refuses_a_glob_cd_directory_12224() {
    let reason = verdict_from_repo_with_ta_live("cd .wor* && git worktree remove ta");
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains(".wor*") && r.contains("plain relative path")),
        "{reason:?}"
    );
}

/// #12224 delta critic: a `git -C` directory with a zsh group is judged the
/// same way as a `cd` directory.
#[test]
fn refuses_a_group_dash_c_directory_12224() {
    let reason = verdict_from_repo_with_ta_live(r#"git -C ".wor(k)" worktree remove ta"#);
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains(".wor(k)") && r.contains("plain relative path")),
        "{reason:?}"
    );
}

/// Run `command` from `cwd` with tm-ta's tree live, and assert it is refused
/// before the census is asked; the refusal names the accepted form and holds
/// every string in `names`.
fn assert_refused_before_census_from(command: &str, cwd_below_repo: &str, names: &[&str]) {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let cwd = repo.join(cwd_below_repo);
    std::fs::create_dir_all(&cwd).expect("mkdir cwd");
    let asked = Cell::new(0);
    let census = || {
        asked.set(asked.get() + 1);
        Ok(vec![session_at(&wt)])
    };
    let reason = evaluate_live_root_removal(command, &cwd, &census);
    let reason = reason.unwrap_or_else(|| panic!("`{command}` must refuse"));
    assert_eq!(
        asked.get(),
        0,
        "`{command}` refused only by the census: {reason}"
    );
    for name in names
        .iter()
        .chain(&["at most one `-C`", "plain relative path"])
    {
        assert!(reason.contains(name), "names `{name}`: {reason}");
    }
}

/// [`assert_refused_before_census_from`] run from the repository root.
fn assert_refused_before_census(command: &str, names: &[&str]) {
    assert_refused_before_census_from(command, "", names);
}

/// #12224 delta critic, DIRECT-AC3: a plain `cd ..` is refused now that `..`
/// is refused in every raw operand. Replaces the earlier accept test
/// `judges_a_plain_cd_parent_through_the_census_12224`.
#[test]
fn refuses_a_plain_cd_parent_12224() {
    assert_refused_before_census_from(
        "cd .. && git worktree remove .worktrees/ta",
        "crates",
        &["cd ..", "`..`"],
    );
}

/// DIRECT-AC3 finding 1: `"$X/.."` cancels `$X` under lexical normalization,
/// so the raw `cd` operand is judged before any resolution.
#[test]
fn refuses_a_cd_into_an_expansion_parent_12224() {
    assert_refused_before_census(
        r#"cd "$X/.." && git worktree remove ta"#,
        &["$X/..", "not a plain literal path"],
    );
}

/// DIRECT-AC3 finding 1: the same cancellation through a `git -C` operand.
#[test]
fn refuses_a_dash_c_substitution_parent_12224() {
    assert_refused_before_census(
        r#"git -C "$(x)/.." worktree remove ta"#,
        &["$(x)/..", "not a plain literal path"],
    );
}

/// DIRECT-AC3 finding 2: git applies `-C` flags cumulatively, so the removal
/// runs in `.worktrees`, not at the last `-C`.
#[test]
fn refuses_a_repeated_dash_c_ending_at_dot_12224() {
    assert_refused_before_census(
        "git -C .worktrees -C . worktree remove ta",
        &["more than one `-C`"],
    );
}

/// DIRECT-AC3 finding 2: a glob in a `-C` the last-wins fold would discard.
#[test]
fn refuses_a_repeated_dash_c_with_a_glob_12224() {
    assert_refused_before_census(
        "git -C '.wor*' -C . worktree remove ta",
        &["more than one `-C`"],
    );
}

/// DIRECT-AC3 finding 2: two plain `-C` flags are refused, not folded.
#[test]
fn refuses_two_plain_dash_c_flags_12224() {
    assert_refused_before_census("git -C a -C b worktree remove ta", &["more than one `-C`"]);
}

/// DIRECT-AC3 (c): a `..` component in the removal target itself is refused.
#[test]
fn refuses_a_parent_component_in_the_target_12224() {
    assert_refused_before_census(
        "git worktree remove .worktrees/x/../ta",
        &[".worktrees/x/../ta", "`..`"],
    );
}

/// DIRECT-AC3: one plain literal `-C` reaches the census and is judged there.
/// Not live: allowed. Live: refused, naming the session.
#[test]
fn judges_a_single_plain_dash_c_through_the_census_12224() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let elsewhere = repo.join(".worktrees/elsewhere");
    let asked = Cell::new(0);
    let census = || {
        asked.set(asked.get() + 1);
        Ok(vec![session_at(&elsewhere)])
    };
    let command = "git -C .worktrees worktree remove ta";
    assert_eq!(evaluate_live_root_removal(command, repo, &census), None);
    assert_eq!(asked.get(), 1, "`{command}` must reach the census");

    let reason = verdict(command, repo, Ok(vec![session_at(&wt)]));
    assert!(
        reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
        "`{command}` -> {reason:?}"
    );
}
