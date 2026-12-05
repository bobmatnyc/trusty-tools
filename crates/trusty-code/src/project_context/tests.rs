//! Tests for the `CLAUDE.md` hierarchy loader (#1033, #12707).
//!
//! Every loader test runs under a tempdir with an injected home and a ceiling
//! at the tempdir, so neither the real `~` nor real ancestors are read.

use super::*;
use std::path::Path;

/// Write `body` to `path`, creating parent directories.
fn put(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
}

/// Options with `home` injected, the walk stopped at `ceiling`, and `budget`.
fn opts(home: &Path, ceiling: &Path, budget: usize) -> LoadOptions {
    LoadOptions {
        home: Some(home.to_path_buf()),
        managed_config_dir: None,
        ceiling: Some(ceiling.to_path_buf()),
        budget,
    }
}

/// The bodies of the loaded layers, in order.
fn bodies(ctx: &ProjectContext) -> Vec<&str> {
    ctx.layers.iter().map(|l| l.content.as_str()).collect()
}

/// A fixture: `<tmp>/home` (empty) and `<tmp>/proj`.
fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&proj).expect("mkdir proj");
    (tmp, home, proj)
}

/// Load `proj` with the fixture's home, ceiling and the default budget.
fn load(tmp: &Path, home: &Path, proj: &Path) -> ProjectContext {
    load_project_context_with(proj, &opts(home, tmp, MAX_CONTEXT_BYTES))
}

/// A root `CLAUDE.md` is loaded verbatim as the project layer.
#[test]
fn loads_root_claude_md() {
    let (tmp, home, proj) = fixture();
    put(&proj.join("CLAUDE.md"), "PROJECT RULES: be concise.");
    let ctx = load(tmp.path(), &home, &proj);
    assert_eq!(bodies(&ctx), ["PROJECT RULES: be concise."]);
    assert_eq!(ctx.layers[0].scope, LayerScope::Project);
}

/// A nested `.claude/CLAUDE.md` is loaded when no root file exists.
#[test]
fn loads_nested_claude_md() {
    let (tmp, home, proj) = fixture();
    put(&proj.join(".claude/CLAUDE.md"), "NESTED RULES");
    assert_eq!(bodies(&load(tmp.path(), &home, &proj)), ["NESTED RULES"]);
}

/// A nested `.trusty-code/CLAUDE.md` is loaded, and outranks `.claude/`.
///
/// Why: #5426 — `.trusty-code/` is the native home of the nested slot.
/// Test: this function IS the test.
#[test]
fn loads_trusty_code_claude_md() {
    let (tmp, home, proj) = fixture();
    put(&proj.join(".trusty-code/CLAUDE.md"), "NATIVE RULES");
    assert_eq!(bodies(&load(tmp.path(), &home, &proj)), ["NATIVE RULES"]);
    put(&proj.join(".claude/CLAUDE.md"), "COMPAT RULES");
    assert_eq!(bodies(&load(tmp.path(), &home, &proj)), ["NATIVE RULES"]);
}

/// #12707: the root file and `.claude/CLAUDE.md` both load, root first.
///
/// Why: Claude Code concatenates; it never lets one project file replace the
/// other. Before #12707 the root file won outright.
/// Test: this function IS the test.
#[test]
fn root_and_nested_both_load_root_first() {
    let (tmp, home, proj) = fixture();
    put(&proj.join("CLAUDE.md"), "ROOT");
    put(&proj.join(".claude/CLAUDE.md"), "NESTED");
    assert_eq!(bodies(&load(tmp.path(), &home, &proj)), ["ROOT", "NESTED"]);
}

/// A project with no memory file yields no layer and renders `None`.
#[test]
fn missing_file_returns_none() {
    let (tmp, home, proj) = fixture();
    let ctx = load(tmp.path(), &home, &proj);
    assert!(ctx.layers.is_empty());
    assert!(ctx.render().is_none(), "missing CLAUDE.md must render None");
}

/// #12707: user file, then parent files outer to inner, then the project file.
///
/// Why: Claude Code loads `~/.claude/CLAUDE.md` and every ancestor `CLAUDE.md`;
/// before #12707 tcode loaded only the project file.
/// What: a user file, two parent levels (one with `.claude/CLAUDE.md`) and the
/// project file; asserts layer order, scopes, and render order.
/// Test: this function IS the test.
#[test]
fn user_parent_and_project_files_load_in_order() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/inner/proj");
    put(&home.join(".claude/CLAUDE.md"), "USER");
    put(&tmp.path().join("outer/CLAUDE.md"), "OUTER");
    put(&tmp.path().join("outer/inner/CLAUDE.md"), "INNER");
    put(
        &tmp.path().join("outer/inner/.claude/CLAUDE.md"),
        "INNER-DOT",
    );
    put(&proj.join("CLAUDE.md"), "PROJECT");

    let ctx = load(tmp.path(), &home, &proj);
    assert_eq!(
        bodies(&ctx),
        ["USER", "OUTER", "INNER", "INNER-DOT", "PROJECT"]
    );
    let scopes: Vec<LayerScope> = ctx.layers.iter().map(|l| l.scope).collect();
    use LayerScope::{Parent, Project, User};
    assert_eq!(scopes, [User, Parent, Parent, Parent, Project]);

    let text = ctx.render().expect("rendered");
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} missing"));
    assert!(at("USER") < at("OUTER") && at("OUTER") < at("INNER") && at("INNER") < at("PROJECT"));
    assert!(text.contains("(project instructions):\n\nPROJECT"));
    assert!(
        ctx.warnings.is_empty(),
        "no budget warning: {:?}",
        ctx.warnings
    );
}

/// #12707: a project file larger than the old 16 KiB cap is kept whole.
///
/// Why: the old cap cut the tail off this repo's own rules.
/// Test: this function IS the test.
#[test]
fn project_file_over_16_kib_is_kept_whole() {
    let (tmp, home, proj) = fixture();
    let big = "z".repeat(40 * 1024);
    put(&proj.join("CLAUDE.md"), &big);
    let ctx = load(tmp.path(), &home, &proj);
    assert_eq!(bodies(&ctx), [big.as_str()]);
    assert!(!ctx.render().expect("rendered").contains("truncated"));
}

/// #12707: the project file is kept whole even when it alone is over budget.
#[test]
fn project_file_over_budget_is_kept_whole_with_warning() {
    let (tmp, home, proj) = fixture();
    put(&home.join(".claude/CLAUDE.md"), "USER");
    put(&proj.join("CLAUDE.md"), &"p".repeat(200));
    let ctx = load_project_context_with(&proj, &opts(&home, tmp.path(), 50));
    assert_eq!(ctx.layers[1].content, "p".repeat(200));
    assert!(ctx.layers[0].content.contains("omitted"));
    assert!(
        ctx.warnings
            .iter()
            .any(|w| w.contains("project instructions"))
    );
}

/// #12707: over budget, the outer file is truncated and the warning names it.
///
/// What: project 100 B, parent 300 B, user 300 B, budget 500. The parent fits
/// (innermost first); the user file is cut to the 100 B left.
/// Test: this function IS the test.
#[test]
fn over_budget_warning_names_the_truncated_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/proj");
    let user = home.join(".claude/CLAUDE.md");
    put(&user, &"u".repeat(300));
    put(&tmp.path().join("outer/CLAUDE.md"), &"o".repeat(300));
    put(&proj.join("CLAUDE.md"), &"p".repeat(100));

    let ctx = load_project_context_with(&proj, &opts(&home, tmp.path(), 500));
    let user_path = canonical(&user).display().to_string();
    assert_eq!(ctx.warnings.len(), 1, "{:?}", ctx.warnings);
    assert!(ctx.warnings[0].starts_with(&format!("truncated {user_path} ")));
    assert_eq!(ctx.layers[1].content, "o".repeat(300), "parent kept whole");
    assert_eq!(ctx.layers[2].content, "p".repeat(100), "project kept whole");
    assert!(ctx.layers[0].content.ends_with(&format!(
        "[{user_path} truncated to 100 bytes of 300 total]"
    )));
}

/// #12707: with no room left, the user file is dropped and the warning names it.
#[test]
fn over_budget_user_file_is_dropped_first() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = tmp.path().join("outer/proj");
    let user = home.join(".claude/CLAUDE.md");
    put(&user, &"u".repeat(300));
    put(&tmp.path().join("outer/CLAUDE.md"), &"o".repeat(300));
    put(&proj.join("CLAUDE.md"), &"p".repeat(100));

    let ctx = load_project_context_with(&proj, &opts(&home, tmp.path(), 400));
    let user_path = canonical(&user).display().to_string();
    assert_eq!(ctx.warnings.len(), 1, "{:?}", ctx.warnings);
    assert!(ctx.warnings[0].starts_with(&format!("dropped {user_path} ")));
    assert!(ctx.layers[0].content.contains("omitted"));
    assert_eq!(ctx.layers[1].content, "o".repeat(300));
}

/// #12707: the user file under a project in `$HOME` loads once, as the user layer.
#[test]
fn user_file_is_loaded_once_when_project_is_under_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let proj = home.join("work/proj");
    put(&home.join(".claude/CLAUDE.md"), "USER");
    put(&home.join("CLAUDE.md"), "HOME-DIR");
    put(&proj.join("CLAUDE.md"), "PROJECT");
    let ctx = load(tmp.path(), &home, &proj);
    assert_eq!(bodies(&ctx), ["USER", "HOME-DIR", "PROJECT"]);
}

/// #12707: a linked worktree nested in its checkout resolves like the checkout.
///
/// What: `<tmp>/repo` is a checkout with a `CLAUDE.md`; `<tmp>/repo/.worktrees/x`
/// is a linked worktree (a `.git` file and a `commondir` pointer) with its own
/// `CLAUDE.md`. The worktree loads `<tmp>/CLAUDE.md` and its own file, never
/// the checkout's copy.
/// Test: this function IS the test.
#[test]
fn worktree_resolves_like_main_checkout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let wt = repo.join(".worktrees/x");
    put(&tmp.path().join("CLAUDE.md"), "OUTER");
    put(&repo.join("CLAUDE.md"), "MAIN-COPY");
    put(&repo.join(".git/worktrees/x/commondir"), "../..\n");
    put(&wt.join("CLAUDE.md"), "WORKTREE-COPY");
    let gitdir = repo.join(".git/worktrees/x");
    put(&wt.join(".git"), &format!("gitdir: {}\n", gitdir.display()));

    assert_eq!(
        bodies(&load(tmp.path(), &home, &wt)),
        ["OUTER", "WORKTREE-COPY"]
    );
    assert_eq!(
        bodies(&load(tmp.path(), &home, &repo)),
        ["OUTER", "MAIN-COPY"]
    );
}

/// A submodule (`.git` file without `commondir`) keeps its parent's files.
#[test]
fn submodule_keeps_superproject_claude_md() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let sub = repo.join("sub");
    put(&repo.join("CLAUDE.md"), "SUPER");
    std::fs::create_dir_all(repo.join(".git/modules/sub")).expect("mkdir");
    let gitdir = repo.join(".git/modules/sub");
    put(
        &sub.join(".git"),
        &format!("gitdir: {}\n", gitdir.display()),
    );
    put(&sub.join("CLAUDE.md"), "SUB");
    assert_eq!(bodies(&load(tmp.path(), &home, &sub)), ["SUPER", "SUB"]);
}

/// Content within budget is returned verbatim (no note).
#[test]
fn within_budget_is_returned_verbatim() {
    let small = "a".repeat(100);
    let out = truncate_with_note(&small, MAX_CONTEXT_BYTES, "CLAUDE.md", 100);
    assert_eq!(out, small);
}

/// Oversized content is truncated and annotated with a provenance note.
#[test]
fn oversized_context_is_truncated_with_note() {
    let out = truncate_with_note(&"x".repeat(50), 10, "CLAUDE.md", 50);
    assert!(out.starts_with(&"x".repeat(10)));
    assert!(
        out.contains("[CLAUDE.md truncated to 10 bytes of 50 total]"),
        "must carry the provenance note, got: {out}"
    );
}

/// Truncation never splits a multi-byte UTF-8 codepoint.
#[test]
fn truncation_respects_utf8_boundary() {
    // "é" is 2 bytes; a cap of 5 lands mid-char on the 3rd "é".
    let out = truncate_with_note(&"é".repeat(10), 5, "CLAUDE.md", 20);
    let note_start = out.find("\n\n[CLAUDE.md").expect("note present");
    assert_eq!(&out[..note_start], "éé", "must back off to a char boundary");
}

/// Loaded context lands in the assembled prompt AFTER the agent prompt.
///
/// Why: Parity-spec §2 fixes section order as BASE → agent prompt → project
/// context.
/// Test: this function IS the test.
#[test]
fn loaded_context_is_positioned_after_agent_prompt() {
    use crate::agents::AgentConfig;
    use crate::agents::config::{AgentInfo, SystemPrompt};
    use crate::prompt::assemble_system_prompt;

    let (tmp, home, proj) = fixture();
    put(&proj.join("CLAUDE.md"), "PROJECT-CONTEXT-MARKER");
    let ctx = load(tmp.path(), &home, &proj).render().expect("loaded");

    let config = AgentConfig {
        agent: AgentInfo {
            name: "pm".into(),
            ..Default::default()
        },
        system_prompt: SystemPrompt {
            content: "AGENT-PROMPT-MARKER".into(),
            ..Default::default()
        },
        ..Default::default()
    };

    let prompt = assemble_system_prompt(&config, Some(&ctx), None);
    let agent_at = prompt.find("AGENT-PROMPT-MARKER").expect("agent marker");
    let ctx_at = prompt
        .find("PROJECT-CONTEXT-MARKER")
        .expect("context marker");
    assert!(
        ctx_at > agent_at,
        "project context must follow the agent prompt"
    );
}

#[path = "sources_tests.rs"]
mod sources;
