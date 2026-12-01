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

use super::{evaluate_live_root_removal, evaluate_live_root_removal_in};
use crate::commands::pm_guard_bash::PathEnv;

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

/// #12231 (a): a recursive delete whose target the guard cannot expand is
/// refused for every caller. Before the fix the unresolved path matched no
/// existing checkout, so the census never saw it and the delete was allowed.
#[test]
fn refuses_a_recursive_delete_through_an_unresolved_expansion_12231() {
    for (command, expansion) in [
        (r#"rm -rf "$w""#, "$w"),
        (r#"rm -r -f "$w""#, "$w"),
        (r#"rm --recursive "${w}""#, "${w}"),
        (r#"rm -rf "$(cat /tmp/stale-trees)""#, "$("),
        ("rm -rf `cat /tmp/stale-trees`", "`"),
        (r#"find "$w" -delete"#, "$w"),
        (r#"cd "$x" && rm -rf ta"#, "$x"),
    ] {
        let reason = verdict_from_repo_with_ta_live(command)
            .unwrap_or_else(|| panic!("`{command}` must refuse"));
        assert!(
            reason.contains(&format!("unresolved shell expansion `{expansion}`")),
            "`{command}`: {reason}"
        );
        assert!(reason.contains("every caller"), "{reason}");
    }
}

/// #12231 (b): `cd a || cd b && rm -rf t` may run the delete in either
/// directory. Before the fix the `rm` path followed the `cd`s in order and
/// judged it from `b` only, where `t` names no checkout.
#[test]
fn refuses_a_recursive_delete_of_a_live_root_through_a_cd_branch_12231() {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir elsewhere");
    for command in [
        format!(
            "cd {} || cd {} && rm -rf .worktrees/ta",
            repo.display(),
            elsewhere.display()
        ),
        format!(
            "cd {} || cd {} && find .worktrees/ta -delete",
            repo.display(),
            elsewhere.display()
        ),
    ] {
        let reason = verdict(&command, dir.path(), Ok(vec![session_at(&wt)]));
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
            "`{command}` -> {reason:?}"
        );
    }
}

/// #12231 criterion (A): a variable assigned from a literal in the same
/// command is resolved and judged by the census, in the `;`, `&&` and newline
/// forms.
#[test]
fn refuses_a_literal_variable_naming_a_live_root_12231() {
    for command in [
        r#"d=.worktrees/ta; rm -rf "$d""#,
        r#"d=.worktrees/ta && rm -rf "$d""#,
        "d=.worktrees/ta\nrm -rf \"$d\"",
        r#"d=.worktrees; rm -rf "${d}/ta""#,
    ] {
        let reason = verdict_from_repo_with_ta_live(command);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
            "`{command}` -> {reason:?}"
        );
    }
}

/// Assert `command`, run from the repository root with tm-ta live, is refused
/// as a recursive delete through the unresolved expansion `expansion`.
fn assert_unresolved_refusal(command: &str, expansion: &str) {
    let reason = verdict_from_repo_with_ta_live(command)
        .unwrap_or_else(|| panic!("`{command}` must refuse"));
    assert!(
        reason.contains(&format!("unresolved shell expansion `{expansion}`")),
        "`{command}`: {reason}"
    );
}

/// #12231 fail closed: an expansion the guard cannot perform refuses, even
/// where an older detector read it as a plain path (`${x:-…}`, `$@`, `$1`,
/// `$HOMEX`), or where a `..` normalized it away. An unanswerable census
/// still refuses a delete reached through a `cd` branch.
#[test]
fn fails_closed_on_expansions_the_guard_cannot_perform_12231() {
    for (command, expansion) in [
        (r#"rm -rf "${w:-.worktrees/ta}""#, "${w:-.worktrees/ta}"),
        (r#"rm -rf "$@""#, "$@"),
        (r#"rm -rf "$1""#, "$1"),
        (r#"rm -rf "$HOMEX""#, "$HOMEX"),
        (r#"rm -rf "$w/../.worktrees/ta""#, "$w"),
        (r#"cd "$x/.." && rm -rf ta"#, "$x"),
        (r#"rm -rf "/tmp/$x/../../etc""#, "$x"),
        (r#"HOME=$(cat /tmp/h); rm -rf "$HOME/x""#, "$HOME"),
        // An unbalanced quote: the segment cannot be split, so fail closed.
        (r#"rm -rf "$w"#, "$w"),
    ] {
        assert_unresolved_refusal(command, expansion);
    }

    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir elsewhere");
    let command = format!(
        "cd {} || cd {} && rm -rf .worktrees/ta",
        repo.display(),
        elsewhere.display()
    );
    let reason = verdict(&command, dir.path(), Err("tmux did not answer".into()));
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains("tmux did not answer")),
        "`{command}` -> {reason:?}"
    );
}

/// #12231 failure paths: a quoted literal reaches the census, a single-quoted
/// `$` is refused (fail closed), and a subshell's `cd` binds only inside it.
#[test]
fn judges_quoted_targets_and_subshell_cds_12231() {
    for command in [
        "rm -rf '.worktrees/ta'",
        r#"rm -rf ".worktrees/ta""#,
        r#"(cd .worktrees && rm -rf ta)"#,
    ] {
        let reason = verdict_from_repo_with_ta_live(command);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
            "`{command}` -> {reason:?}"
        );
    }
    assert_unresolved_refusal("rm -rf '$w'", "$w");
    assert_unresolved_refusal(r#"(cd "$x" && rm -rf ta)"#, "$x");
    assert_unresolved_refusal(r#"cd .worktrees && (cd "$x" || exit; rm -rf ta)"#, "$x");
    // The subshell's `cd` ends with it; `build` names no checkout.
    assert_eq!(
        verdict_from_repo_with_ta_live(r#"(cd "$x"); rm -rf build"#),
        None
    );
    // Partial commands delete nothing nameable and are not this rule's.
    for command in ["rm -rf", "rm -rf --", "find . -delete -name x"] {
        assert_eq!(verdict_from_repo_with_ta_live(command), None, "`{command}`");
    }
}

/// A fixed environment: `$TMPDIR`, `$TMP` and `$HOME` under fixture roots that
/// no live root uses.
fn fixture_env(home: &Path) -> PathEnv {
    PathEnv {
        tmpdir: Some("/fixture/tmpdir/".into()),
        tmp: Some("/fixture/tmp".into()),
        home: Some(home.display().to_string()),
    }
}

/// Run each of `commands` from the repository root with tm-ta live and a
/// fixed environment; assert none is refused.
fn assert_allowed_from_repo(commands: &[&str]) {
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let env = fixture_env(&dir.path().join("home"));
    let census = || Ok(vec![session_at(&wt)]);
    for command in commands {
        assert_eq!(
            evaluate_live_root_removal_in(command, repo, &env, &census),
            None,
            "`{command}`"
        );
    }
}

/// #12231 design item 4: what stays allowed. Non-recursive deletes, a target
/// under a temp root, a `mktemp` variable, an expandable path no live root
/// uses, and a delete verb that is not the program.
#[test]
fn allows_deletes_the_rule_keeps_12231() {
    assert_allowed_from_repo(&[
        r#"rm "$f""#,
        r#"rm -f "$f""#,
        r#"rmdir "$d""#,
        r#"unlink "$f""#,
        r#"rm -rf "$TMPDIR/build-$x""#,
        r#"rm -rf "${TMPDIR}build-$x""#,
        r#"rm -rf "$TMP/a/$x""#,
        r#"rm -rf "/tmp/$x""#,
        r#"rm -rf "/private/tmp/x-$(date +%s)""#,
        r#"find "/tmp/$x" -delete"#,
        r#"tmp=$(mktemp -d); rm -rf "$tmp""#,
        r#"tmp="$(mktemp -d -t x.XXXX)" && rm -rf "$tmp/sub""#,
        "t=`mktemp -d`\nrm -rf \"$t\"",
        r#"rm -rf "$HOME/scratch-12231""#,
        "rm -rf ~/scratch-12231",
        r#"rm -rf "$PWD/build""#,
        "rm -rf build",
        "find . -name '*.o' -delete",
        r#"echo rm -rf "$x""#,
        r#"git rm -r --cached "$x""#,
    ]);
}

/// #12231 criterion (A): a literal variable naming no live root is allowed,
/// in the `;`, `&&` and newline forms, after a `cd`, and through a second
/// literal variable.
#[test]
fn allows_a_literal_variable_naming_no_live_root_12231() {
    assert_allowed_from_repo(&[
        r#"d=build; rm -rf "$d""#,
        r#"d=build && rm -rf "$d""#,
        "d=build\nrm -rf \"$d\"",
        r#"d=.worktrees/old; rm -rf "${d}""#,
        r#"cd .worktrees && d=old && rm -rf "$d""#,
        r#"a=.worktrees; b=$a/old; rm -rf "$b""#,
        r#"d=$HOME/scratch; rm -rf "$d""#,
    ]);
}

/// #12231 criterion (A): a variable the command reassigns, assigns from an
/// unresolved value, or may not have assigned when the delete runs, is
/// refused.
#[test]
fn refuses_a_variable_reassigned_or_not_surely_assigned_12231() {
    for command in [
        r#"d=build; d=$(cat list); rm -rf "$d""#,
        r#"d=$(cat list); rm -rf "$d""#,
        r#"d=build; for d in a b; do rm -rf "$d"; done"#,
        r#"d=build; read d; rm -rf "$d""#,
        r#"false && d=build; rm -rf "$d""#,
        r#"true || d=build && rm -rf "$d""#,
        r#"(d=build); rm -rf "$d""#,
        r#"d=build | true; rm -rf "$d""#,
        r#"rm -rf "$d"; d=build"#,
        r#"export d=build; rm -rf "$d""#,
    ] {
        assert_unresolved_refusal(command, "$d");
    }
}

/// #12231 criterion (A): a variable the command never assigns — set by an
/// earlier command, or only as a prefix to the delete itself — is refused.
#[test]
fn refuses_a_variable_assigned_in_another_command_12231() {
    assert_unresolved_refusal(r#"rm -rf -- "$d""#, "$d");
    assert_unresolved_refusal(r#"FOO=build rm -rf "$FOO""#, "$FOO");
}

/// #12231 review HIGH-1: a command the step walk cannot place — a `case` arm,
/// a function body — has its recursive deletes judged wherever they stand,
/// and against every directory any `cd` in it named.
#[test]
fn refuses_a_recursive_delete_in_a_case_arm_12231() {
    for command in [
        r#"case "$k" in a) rm -rf "$w";; esac"#,
        r#"case "$k" in (a) rm -rf "$w";; esac"#,
        r#"f() { rm -rf "$w"; }; f"#,
    ] {
        assert_unresolved_refusal(command, "$w");
    }
    let dir = TempDir::new().expect("tempdir");
    let wt = worktree(&dir);
    let repo = wt.parent().and_then(Path::parent).expect("repo");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir elsewhere");
    let command = format!(
        "case \"$k\" in a) true;; esac; cd {} || cd {} && rm -rf .worktrees/ta",
        repo.display(),
        elsewhere.display()
    );
    let reason = verdict(&command, dir.path(), Ok(vec![session_at(&wt)]));
    assert!(
        reason.as_deref().is_some_and(|r| r.contains("tm-ta")),
        "`{command}` -> {reason:?}"
    );
}

/// #12231 review HIGH-2: a relative `cd ..` after a `cd` through an
/// expansion keeps the directory unresolved, in the `&&` and `;` forms.
#[test]
fn refuses_a_relative_cd_parent_after_an_unresolved_cd_12231() {
    for command in [
        r#"cd "$x" && cd .. && rm -rf ta"#,
        r#"cd "$x"; cd ..; rm -rf ta"#,
        r#"cd "$x" && cd sub/../.. && rm -rf ta"#,
    ] {
        assert_unresolved_refusal(command, "$x");
    }
}

/// #12231 review HIGH-3: `find`'s leading options no longer hide an
/// unresolved search root behind the default `.`.
#[test]
fn fails_closed_on_find_leading_options_12231() {
    for command in [
        r#"find -L "$w" -delete"#,
        r#"find -H -P "$w" -name x -delete"#,
        r#"find -D stat -O3 "$w" -delete"#,
    ] {
        assert_unresolved_refusal(command, "$w");
    }
}

/// #12231 review MEDIUM-4: a binding made after `then`, `else`, `elif` or
/// `do` ends with that arm or body; inside it, it still holds.
#[test]
fn refuses_a_variable_bound_only_inside_a_branch_12231() {
    for command in [
        r#"if true; then d=build; fi; rm -rf "$d""#,
        r#"if false; then :; else d=build; fi; rm -rf "$d""#,
        r#"if false; then :; elif true; then d=build; fi; rm -rf "$d""#,
        r#"for x in a; do d=build; done; rm -rf "$d""#,
        r#"if true; then d=build; else rm -rf "$d"; fi"#,
    ] {
        assert_unresolved_refusal(command, "$d");
    }
    assert_allowed_from_repo(&[r#"if true; then d=build; rm -rf "$d"; fi"#]);
}
