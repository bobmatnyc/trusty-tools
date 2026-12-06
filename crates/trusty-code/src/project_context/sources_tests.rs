//! #12707 fix round: `claudeMdExcludes`, `CLAUDE.local.md`, worktree owners,
//! read errors. Shares the fixture helpers of `project_context::tests`.

use super::*;

/// Write a linked-worktree `.git` file at `wt` holding `gitdir_line`, and the
/// `commondir` pointer inside `gitdir_abs`.
fn link_worktree(wt: &Path, gitdir_line: &str, gitdir_abs: &Path) {
    put(&gitdir_abs.join("commondir"), "../..\n");
    put(&wt.join(".git"), &format!("gitdir: {gitdir_line}\n"));
}

/// #12707: one shared fixture through the ported `claudeMdExcludes` reader.
///
/// Why: trusty-code ports trusty-mpm's reader; the same fixture runs through
/// trusty-mpm's `claude_md_excludes_parity_fixture`, so the two cannot drift.
/// Test: this function IS the test.
#[test]
fn claude_md_excludes_parity_fixture() {
    use crate::project_context::excludes::{is_excluded, merged_excludes, settings_layers};
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../testdata/claude_md_excludes_parity.json"
    ))
    .expect("fixture parses");
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().display().to_string();
    for (rel, body) in fixture["layers"].as_object().expect("layers") {
        let text = match body {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        put(&tmp.path().join(rel), &text.replace("{root}", &root));
    }
    let layers = settings_layers(
        &tmp.path().join("project"),
        Some(&tmp.path().join("home")),
        Some(&tmp.path().join("managed")),
    );
    let excludes = merged_excludes(&layers);
    for case in fixture["cases"].as_array().expect("cases") {
        let path = case["path"]
            .as_str()
            .expect("path")
            .replace("{root}", &root);
        let want = case["excluded"].as_bool().expect("excluded");
        assert_eq!(is_excluded(Path::new(&path), &excludes), want, "{path}");
    }
}

/// #12707: an ancestor file named by `claudeMdExcludes` is not loaded.
///
/// Why: `tm doctor --fix` excludes a seed-template `~/CLAUDE.md` this way.
/// Test: this function IS the test.
#[test]
fn excluded_ancestor_file_is_skipped() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/proj");
    let outer = canonical(tmp.path()).join("outer/CLAUDE.md");
    put(&tmp.path().join("outer/CLAUDE.md"), "SEED");
    put(&proj.join("CLAUDE.md"), "PROJECT");
    let settings = format!(r#"{{"claudeMdExcludes": ["{}"]}}"#, outer.display());
    put(&home.join(".claude/settings.json"), &settings);
    assert_eq!(bodies(&load(tmp.path(), &home, &proj)), ["PROJECT"]);
}

/// #12707: the managed config dir's `settings.json` is an exclude layer too.
#[test]
fn managed_settings_exclude_is_honoured() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let managed = tmp.path().join("managed");
    let proj = tmp.path().join("outer/proj");
    put(&tmp.path().join("outer/CLAUDE.md"), "SEED");
    put(&proj.join("CLAUDE.md"), "PROJECT");
    put(
        &managed.join("settings.json"),
        r#"{"claudeMdExcludes": ["**/outer/CLAUDE.md"]}"#,
    );
    let mut o = opts(&home, tmp.path(), MAX_CONTEXT_BYTES);
    o.managed_config_dir = Some(managed);
    assert_eq!(bodies(&load_project_context_with(&proj, &o)), ["PROJECT"]);
}

/// #12707: `CLAUDE.local.md` loads after `CLAUDE.md` and `.claude/CLAUDE.md`
/// in each directory.
///
/// Why: Claude Code appends the personal file after the shared one, so it wins.
/// Test: this function IS the test.
#[test]
fn claude_local_md_loads_after_claude_md() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/proj");
    put(&tmp.path().join("outer/CLAUDE.local.md"), "OUTER-LOCAL");
    put(&tmp.path().join("outer/CLAUDE.md"), "OUTER");
    put(&tmp.path().join("outer/.claude/CLAUDE.md"), "OUTER-DOT");
    put(&proj.join("CLAUDE.local.md"), "PROJECT-LOCAL");
    put(&proj.join("CLAUDE.md"), "PROJECT");
    assert_eq!(
        bodies(&load(tmp.path(), &home, &proj)),
        [
            "OUTER",
            "OUTER-DOT",
            "OUTER-LOCAL",
            "PROJECT",
            "PROJECT-LOCAL"
        ]
    );
}

/// #12707: a worktree of a bare `<project>/.base` clone maps to `<project>`.
///
/// Why: trusty-mpm's `map_base_clone_to_project`.
/// Test: this function IS the test.
#[test]
fn worktree_of_a_base_clone_maps_to_the_project() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let project = tmp.path().join("project");
    let base = project.join(".base");
    let wt = project.join("wt/x");
    put(&tmp.path().join("CLAUDE.md"), "OUTER");
    put(&project.join("CLAUDE.md"), "PROJECT-DIR");
    put(&base.join("config"), "[core]\n\tbare = true\n");
    let gitdir = base.join("worktrees/x");
    link_worktree(&wt, &gitdir.display().to_string(), &gitdir);
    put(&wt.join("CLAUDE.md"), "WORKTREE");
    assert_eq!(bodies(&load(tmp.path(), &home, &wt)), ["OUTER", "WORKTREE"]);
}

/// #12707: `home` is never a worktree owner, so its files still load.
///
/// Why: trusty-mpm's `nested_worktree_owner` refuses `home` (a dotfiles repo).
/// Test: this function IS the test.
#[test]
fn home_is_never_a_worktree_owner() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let wt = home.join(".worktrees/x");
    put(&home.join("CLAUDE.md"), "HOME-DIR");
    let gitdir = home.join(".git/worktrees/x");
    link_worktree(&wt, &gitdir.display().to_string(), &gitdir);
    put(&wt.join("CLAUDE.md"), "WORKTREE");
    assert_eq!(
        bodies(&load(tmp.path(), &home, &wt)),
        ["HOME-DIR", "WORKTREE"]
    );
}

/// #12707: a `.git` file with no `gitdir:` line skips nothing and never panics.
#[test]
fn malformed_dot_git_file_skips_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let wt = repo.join(".worktrees/x");
    std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    put(&repo.join("CLAUDE.md"), "MAIN");
    put(&wt.join(".git"), "not a git pointer\n");
    put(&wt.join("CLAUDE.md"), "WORKTREE");
    assert_eq!(bodies(&load(tmp.path(), &home, &wt)), ["MAIN", "WORKTREE"]);
}

/// #12707: a relative `gitdir:` resolves against the worktree directory.
#[test]
fn relative_gitdir_is_resolved_against_the_worktree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let wt = repo.join(".worktrees/x");
    put(&tmp.path().join("CLAUDE.md"), "OUTER");
    put(&repo.join("CLAUDE.md"), "MAIN");
    link_worktree(
        &wt,
        "../../.git/worktrees/x",
        &repo.join(".git/worktrees/x"),
    );
    put(&wt.join("CLAUDE.md"), "WORKTREE");
    assert_eq!(bodies(&load(tmp.path(), &home, &wt)), ["OUTER", "WORKTREE"]);
}

/// #12707: a worktree outside its checkout keeps its own ancestors and never
/// loads the checkout's file.
#[test]
fn worktree_outside_its_checkout_keeps_its_own_ancestors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let wt = tmp.path().join("elsewhere/x");
    put(&repo.join("CLAUDE.md"), "MAIN");
    put(&tmp.path().join("elsewhere/CLAUDE.md"), "ELSEWHERE");
    let gitdir = repo.join(".git/worktrees/x");
    link_worktree(&wt, &gitdir.display().to_string(), &gitdir);
    put(&wt.join("CLAUDE.md"), "WORKTREE");
    assert_eq!(
        bodies(&load(tmp.path(), &home, &wt)),
        ["ELSEWHERE", "WORKTREE"]
    );
}

/// #12707: an unreadable project file leaves a note in the text and a warning.
///
/// Why: before, it vanished with only a tracing line.
/// Test: this function IS the test.
#[cfg(unix)]
#[test]
fn unreadable_project_file_leaves_a_note_and_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, home, proj) = fixture();
    let file = proj.join("CLAUDE.md");
    put(&file, "SECRET RULES");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::read(&file).is_ok() {
        // Running as root: permissions are not enforced, so no error arm exists.
        return;
    }
    let ctx = load(tmp.path(), &home, &proj);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let shown = canonical(&file).display().to_string();
    let text = ctx
        .render()
        .expect("the unreadable file still renders a note");
    assert!(
        text.contains(&format!("[{shown} could not be read:")),
        "{text}"
    );
    assert!(
        ctx.warnings.iter().any(|w| w.contains(&shown)),
        "{:?}",
        ctx.warnings
    );
}

/// A project with an unreadable `.claude/CLAUDE.md`; `None` when running as root.
#[cfg(unix)]
fn unreadable_nested_fixture() -> Option<(tempfile::TempDir, PathBuf, PathBuf, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, home, proj) = fixture();
    let file = proj.join(".claude/CLAUDE.md");
    put(&file, "NESTED RULES");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::read(&file).is_ok() {
        // Running as root: permissions are not enforced, so no error arm exists.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        return None;
    }
    Some((tmp, home, proj, file))
}

/// #12707: an unreadable `<project>/.claude/CLAUDE.md` is a context warning.
///
/// Why: `resolve_project_entry` reported it only in `unreadable`, which the
/// loader never read, so it vanished with only a log line.
/// Test: this function IS the test.
#[cfg(unix)]
#[test]
fn unreadable_nested_claude_md_is_a_context_warning() {
    use std::os::unix::fs::PermissionsExt;
    let Some((tmp, home, proj, file)) = unreadable_nested_fixture() else {
        return;
    };
    let ctx = load(tmp.path(), &home, &proj);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let shown = canonical(&file).display().to_string();
    assert!(
        ctx.warnings
            .iter()
            .any(|w| w.starts_with(&format!("could not read {shown}: "))),
        "{:?}",
        ctx.warnings
    );
}

/// #12707: the same unreadable file named by `claudeMdExcludes` warns nothing.
#[cfg(unix)]
#[test]
fn excluded_unreadable_nested_claude_md_warns_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let Some((tmp, home, proj, file)) = unreadable_nested_fixture() else {
        return;
    };
    let settings = r#"{"claudeMdExcludes": ["**/proj/.claude/CLAUDE.md"]}"#;
    put(&home.join(".claude/settings.json"), settings);
    let ctx = load(tmp.path(), &home, &proj);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    assert!(ctx.warnings.is_empty(), "{:?}", ctx.warnings);
    assert!(ctx.layers.is_empty(), "{:?}", ctx.layers.len());
}

/// #12707: a non-UTF-8 project file is decoded lossily, never dropped.
///
/// Why: before, `read_to_string` failed and the whole file vanished.
/// Test: this function IS the test.
#[test]
fn non_utf8_project_file_is_decoded_lossily() {
    let (tmp, home, proj) = fixture();
    let file = proj.join("CLAUDE.md");
    std::fs::write(&file, b"RULE ONE\n\xff\xfe\nRULE TWO\n").expect("write");
    let ctx = load(tmp.path(), &home, &proj);
    assert_eq!(ctx.layers.len(), 1, "{:?}", ctx.warnings);
    let body = &ctx.layers[0].content;
    assert!(
        body.contains("RULE ONE") && body.contains("RULE TWO"),
        "{body}"
    );
    let shown = canonical(&file).display().to_string();
    assert!(
        ctx.warnings.iter().any(|w| w.contains(&shown)),
        "{:?}",
        ctx.warnings
    );
}

/// #12707: a parent file far over budget is read only to the budget and cut.
#[test]
fn huge_parent_file_is_read_only_to_the_budget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/proj");
    put(&tmp.path().join("outer/CLAUDE.md"), &"o".repeat(10_000));
    put(&proj.join("CLAUDE.md"), "PROJECT");
    let ctx = load_project_context_with(&proj, &opts(&home, tmp.path(), 100));
    let parent = &ctx.layers[0];
    assert_eq!(parent.bytes, 10_000, "size comes from metadata");
    assert!(parent.content.starts_with(&"o".repeat(93)));
    assert!(
        parent
            .content
            .ends_with("truncated to 93 bytes of 10000 total]"),
        "{}",
        parent.content
    );
}
