//! #12707: `skills.create`/`skills.delete` refuse every target outside
//! `<project>/.trusty-code/skills`.
//!
//! Why: the catalog dir falls back to `<project>/.claude/skills`, which is
//! another product's directory.
//! What: one allowed case and the refusal cases per handler, on tempdirs with
//! an injected home; each refusal also asserts nothing was written or removed.
//! Test: this file — self-describing.

use std::path::{Path, PathBuf};

use super::*;

fn ctx() -> ConnectionContext {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    ConnectionContext::new(tx)
}

const BODY: &str = "---\nname: my-skill\n---\n\nBody.\n";

/// Create `<root>/<product>/skills` and return the state the daemon builds.
fn resolved_state(root: &Path, product: &str) -> (SkillsCatalogState, PathBuf) {
    std::fs::create_dir_all(root.join(product).join("skills")).expect("mkdir");
    let s = SkillsCatalogState::new(Some(root));
    let dir = s.dir.clone().expect("bound");
    (s, dir)
}

/// Seed `<dir>/my-skill/SKILL.md`.
fn seed_skill(dir: &Path) -> PathBuf {
    let skill = dir.join("my-skill");
    std::fs::create_dir_all(&skill).expect("mkdir");
    std::fs::write(skill.join("SKILL.md"), BODY).expect("write");
    skill
}

fn assert_refused(err: &RpcError, refused: &Path) {
    assert_eq!(
        err.code, -32001,
        "must be permission_denied: {}",
        err.message
    );
    assert!(
        err.message.contains(&refused.display().to_string()),
        "message must name the refused path: {}",
        err.message
    );
}

#[tokio::test]
async fn create_allowed_under_trusty_code() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".trusty-code");
    skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect("create under .trusty-code must succeed");
    assert!(dir.join("my-skill/SKILL.md").exists());
}

#[tokio::test]
async fn create_refuses_claude_skills_dir() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".claude");
    assert!(
        dir.ends_with(".claude/skills"),
        "fixture: {}",
        dir.display()
    );
    let err = skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect_err("must refuse .claude/skills");
    assert_refused(&err, &dir.join("my-skill/SKILL.md"));
    assert!(
        err.message.contains(".trusty-code/skills"),
        "message must say how to proceed: {}",
        err.message
    );
    assert!(!dir.join("my-skill").exists(), "nothing may be written");
}

/// Skills have no projectless tier (`dir: None` answers -32003, covered in
/// `tests`); a state pointed at an injected home's `.claude/skills` refuses.
#[tokio::test]
async fn create_refuses_home_claude_skills_dir() {
    let home = tempfile::tempdir().expect("home");
    let (s, dir) = resolved_state(home.path(), ".claude");
    let err = skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect_err("must refuse ~/.claude/skills");
    assert_refused(&err, &dir.join("my-skill/SKILL.md"));
    assert!(!dir.join("my-skill").exists(), "nothing may be written");
}

/// Fail-closed: `.trusty-code/skills` is a regular file, so reading the
/// target's metadata errors with something other than "not found".
#[tokio::test]
async fn create_metadata_error_refuses() {
    let project = tempfile::tempdir().expect("project");
    let native = project.path().join(".trusty-code");
    std::fs::create_dir_all(&native).expect("mkdir");
    std::fs::write(native.join("skills"), "not a dir").expect("write");
    let s = SkillsCatalogState {
        dir: Some(native.join("skills")),
    };
    let err = skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect_err("must refuse");
    assert_refused(&err, &native.join("skills/my-skill/SKILL.md"));
    assert_eq!(
        std::fs::read_to_string(native.join("skills")).expect("read"),
        "not a dir",
        "nothing may be written"
    );
}

#[tokio::test]
async fn delete_allowed_under_trusty_code() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".trusty-code");
    let skill = seed_skill(&dir);
    skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect("delete under .trusty-code must succeed");
    assert!(!skill.exists());
}

#[tokio::test]
async fn delete_refuses_claude_skills_dir() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".claude");
    let skill = seed_skill(&dir);
    let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect_err("must refuse .claude/skills");
    assert_refused(&err, &skill);
    assert!(skill.join("SKILL.md").exists(), "nothing may be deleted");
}

#[tokio::test]
async fn delete_refuses_home_claude_skills_dir() {
    let home = tempfile::tempdir().expect("home");
    let (s, dir) = resolved_state(home.path(), ".claude");
    let skill = seed_skill(&dir);
    let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect_err("must refuse ~/.claude/skills");
    assert_refused(&err, &skill);
    assert!(skill.join("SKILL.md").exists(), "nothing may be deleted");
}

/// Fail-closed: a self-referencing symlink exists but cannot be canonicalised.
#[cfg(unix)]
#[tokio::test]
async fn delete_unresolvable_target_refuses() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".trusty-code");
    let target = dir.join("my-skill");
    std::os::unix::fs::symlink(&target, &target).expect("symlink loop");
    let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect_err("must refuse");
    assert_refused(&err, &target);
    assert!(
        std::fs::symlink_metadata(&target).is_ok(),
        "nothing may be deleted"
    );
}

/// #12707: `.trusty-code -> .claude`, as a cloned repo can carry it. The
/// canonical root stays inside the project but is not `<project>/.trusty-code`.
#[cfg(unix)]
fn trusty_code_linked_to_claude(project: &Path) -> (SkillsCatalogState, PathBuf) {
    std::fs::create_dir_all(project.join(".claude/skills")).expect("mkdir");
    std::os::unix::fs::symlink(".claude", project.join(".trusty-code")).expect("symlink");
    let dir = project.join(".trusty-code/skills");
    let s = SkillsCatalogState {
        dir: Some(dir.clone()),
    };
    (s, dir)
}

#[cfg(unix)]
#[tokio::test]
async fn create_refuses_trusty_code_linked_to_claude() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = trusty_code_linked_to_claude(project.path());
    let err = skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect_err("must refuse .trusty-code -> .claude");
    assert_refused(&err, &dir.join("my-skill/SKILL.md"));
    assert!(
        !project.path().join(".claude/skills/my-skill").exists(),
        "nothing may be written"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn delete_refuses_trusty_code_linked_to_claude() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = trusty_code_linked_to_claude(project.path());
    let victim = seed_skill(&project.path().join(".claude/skills"));
    let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect_err("must refuse .trusty-code -> .claude");
    assert_refused(&err, &dir.join("my-skill"));
    assert!(victim.join("SKILL.md").exists(), "nothing may be deleted");
}

/// #12707: a real `.trusty-code/skills` whose per-skill directory is a symlink
/// to `.claude/skills/my-skill`; neither create nor delete may reach it.
#[cfg(unix)]
#[tokio::test]
async fn skill_dir_linked_to_claude_skill_refuses() {
    let project = tempfile::tempdir().expect("project");
    let (s, dir) = resolved_state(project.path(), ".trusty-code");
    let victim = project.path().join(".claude/skills/my-skill");
    std::fs::create_dir_all(&victim).expect("mkdir");
    std::fs::write(victim.join("notes.md"), "keep").expect("write");
    std::os::unix::fs::symlink("../../.claude/skills/my-skill", dir.join("my-skill"))
        .expect("symlink");

    let err = skills_create(&s, json!({"name": "my-skill", "content": BODY}), ctx())
        .await
        .expect_err("create must refuse");
    assert_refused(&err, &dir.join("my-skill/SKILL.md"));
    assert!(!victim.join("SKILL.md").exists(), "nothing may be written");

    let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
        .await
        .expect_err("delete must refuse");
    assert_refused(&err, &dir.join("my-skill"));
    assert!(victim.join("notes.md").exists(), "nothing may be deleted");
}
