//! #12707: `agents.create`/`agents.delete` refuse every target outside
//! `<project>/.trusty-code/agents`.
//!
//! Why: the catalog dir falls back to `.claude/agents` (or `~/.claude/agents`
//! when projectless), which is another product's directory.
//! What: one allowed case and the refusal cases per handler, on tempdirs with
//! an injected home; each refusal also asserts nothing was written or removed.
//! Test: this file — self-describing.

use super::*;

fn ctx() -> ConnectionContext {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    ConnectionContext::new(tx)
}

const BODY: &str = "---\nname: my-agent\n---\n\nBody.\n";

/// Create `<root>/<product>/agents` and return the dir the daemon resolves.
fn resolved_dir(root: &Path, product: &str) -> PathBuf {
    std::fs::create_dir_all(root.join(product).join("agents")).expect("mkdir");
    locate_agents_dir_for_test(root)
}

fn locate_agents_dir_for_test(root: &Path) -> PathBuf {
    super::super::locate_agents_dir(root)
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
    let dir = resolved_dir(project.path(), ".trusty-code");
    let s = AgentsCatalogState::new(dir.clone(), true);
    agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect("create under .trusty-code must succeed");
    assert!(dir.join("my-agent.md").exists());
}

/// With nothing on disk the resolver names `.trusty-code/agents`; the guard
/// lets the handler create it.
#[tokio::test]
async fn create_allowed_when_trusty_code_absent() {
    let project = tempfile::tempdir().expect("project");
    let dir = locate_agents_dir_for_test(project.path());
    let s = AgentsCatalogState::new(dir.clone(), true);
    agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect("create must succeed");
    assert!(
        project
            .path()
            .join(".trusty-code/agents/my-agent.md")
            .exists()
    );
}

#[tokio::test]
async fn create_refuses_claude_agents_dir() {
    let project = tempfile::tempdir().expect("project");
    let dir = resolved_dir(project.path(), ".claude");
    assert!(
        dir.ends_with(".claude/agents"),
        "fixture: {}",
        dir.display()
    );
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect_err("must refuse .claude/agents");
    assert_refused(&err, &dir.join("my-agent.md"));
    assert!(
        err.message.contains(".trusty-code/agents"),
        "message must say how to proceed: {}",
        err.message
    );
    assert!(!dir.join("my-agent.md").exists(), "nothing may be written");
    assert!(!project.path().join(".trusty-code").exists());
}

/// #12779: a projectless daemon's agents dir is `~/.trusty-code/agents`,
/// read-only; create is refused and nothing is created under the home.
#[tokio::test]
async fn create_refuses_projectless() {
    let home = tempfile::tempdir().expect("home");
    let dir = crate::binding::projectless_agents_dir_at(home.path());
    let s = AgentsCatalogState::new(dir.clone(), false);
    let err = agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect_err("a projectless create must be refused");
    assert_projectless_refused(&err, "agents.create");
    assert!(
        !home.path().join(".trusty-code").exists(),
        "nothing created"
    );
}

fn assert_projectless_refused(err: &RpcError, method: &str) {
    assert_eq!(err.code, -32001, "{}", err.message);
    assert!(
        err.message
            .starts_with(&format!("{method}: no project bound")),
        "{}",
        err.message
    );
}

/// Fail-closed: `.trusty-code/agents` is a regular file, so reading the
/// target's metadata errors with something other than "not found".
#[tokio::test]
async fn create_metadata_error_refuses() {
    let project = tempfile::tempdir().expect("project");
    let native = project.path().join(".trusty-code");
    std::fs::create_dir_all(&native).expect("mkdir");
    std::fs::write(native.join("agents"), "not a dir").expect("write");
    let dir = native.join("agents");
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect_err("must refuse");
    assert_refused(&err, &dir.join("my-agent.md"));
    assert_eq!(
        std::fs::read_to_string(&dir).expect("read"),
        "not a dir",
        "nothing may be written"
    );
}

/// `.trusty-code/agents` symlinked out of the tree: the write would land
/// outside it.
#[cfg(unix)]
#[tokio::test]
async fn create_refuses_symlinked_dir_escape() {
    let project = tempfile::tempdir().expect("project");
    let outside = tempfile::tempdir().expect("outside");
    let native = project.path().join(".trusty-code");
    std::fs::create_dir_all(&native).expect("mkdir");
    std::os::unix::fs::symlink(outside.path(), native.join("agents")).expect("symlink");
    let s = AgentsCatalogState::new(native.join("agents"), true);
    let err = agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect_err("must refuse");
    assert_refused(&err, &native.join("agents/my-agent.md"));
    assert!(!outside.path().join("my-agent.md").exists());
}

#[tokio::test]
async fn delete_allowed_under_trusty_code() {
    let project = tempfile::tempdir().expect("project");
    let dir = resolved_dir(project.path(), ".trusty-code");
    std::fs::write(dir.join("my-agent.md"), BODY).expect("write");
    let s = AgentsCatalogState::new(dir.clone(), true);
    agents_delete(&s, json!({"name": "my-agent"}), ctx())
        .await
        .expect("delete under .trusty-code must succeed");
    assert!(!dir.join("my-agent.md").exists());
}

#[tokio::test]
async fn delete_refuses_claude_agents_dir() {
    let project = tempfile::tempdir().expect("project");
    let dir = resolved_dir(project.path(), ".claude");
    std::fs::write(dir.join("my-agent.md"), BODY).expect("write");
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_delete(&s, json!({"name": "my-agent"}), ctx())
        .await
        .expect_err("must refuse .claude/agents");
    assert_refused(&err, &dir.join("my-agent.md"));
    assert!(dir.join("my-agent.md").exists(), "nothing may be deleted");
}

/// #12779: projectless delete is refused, whether or not an operator
/// created `~/.trusty-code/agents` by hand.
#[tokio::test]
async fn delete_refuses_projectless() {
    let home = tempfile::tempdir().expect("home");
    let dir = crate::binding::projectless_agents_dir_at(home.path());
    let s = AgentsCatalogState::new(dir.clone(), false);
    let err = agents_delete(&s, json!({"name": "my-agent"}), ctx())
        .await
        .expect_err("a projectless delete must be refused");
    assert_projectless_refused(&err, "agents.delete");
    assert!(
        !home.path().join(".trusty-code").exists(),
        "nothing created"
    );

    std::fs::create_dir_all(&dir).expect("operator-made dir");
    std::fs::write(dir.join("my-agent.md"), BODY).expect("write");
    let err = agents_delete(&s, json!({"name": "my-agent"}), ctx())
        .await
        .expect_err("a projectless delete must be refused");
    assert_projectless_refused(&err, "agents.delete");
    assert!(dir.join("my-agent.md").exists(), "nothing may be deleted");
}

/// Fail-closed: a self-referencing symlink exists but cannot be canonicalised.
#[cfg(unix)]
#[tokio::test]
async fn delete_unresolvable_target_refuses() {
    let project = tempfile::tempdir().expect("project");
    let dir = resolved_dir(project.path(), ".trusty-code");
    let target = dir.join("my-agent.md");
    std::os::unix::fs::symlink(&target, &target).expect("symlink loop");
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_delete(&s, json!({"name": "my-agent"}), ctx())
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
fn trusty_code_linked_to_claude(project: &Path) -> PathBuf {
    std::fs::create_dir_all(project.join(".claude/agents")).expect("mkdir");
    std::os::unix::fs::symlink(".claude", project.join(".trusty-code")).expect("symlink");
    project.join(".trusty-code/agents")
}

#[cfg(unix)]
#[tokio::test]
async fn create_refuses_trusty_code_linked_to_claude() {
    let project = tempfile::tempdir().expect("project");
    let dir = trusty_code_linked_to_claude(project.path());
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_create(&s, json!({"name": "my-agent", "content": BODY}), ctx())
        .await
        .expect_err("must refuse .trusty-code -> .claude");
    assert_refused(&err, &dir.join("my-agent.md"));
    assert!(
        !project.path().join(".claude/agents/my-agent.md").exists(),
        "nothing may be written"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn delete_refuses_trusty_code_linked_to_claude() {
    let project = tempfile::tempdir().expect("project");
    let dir = trusty_code_linked_to_claude(project.path());
    let victim = project.path().join(".claude/agents/my-agent.md");
    std::fs::write(&victim, BODY).expect("write");
    let s = AgentsCatalogState::new(dir.clone(), true);
    let err = agents_delete(&s, json!({"name": "my-agent"}), ctx())
        .await
        .expect_err("must refuse .trusty-code -> .claude");
    assert_refused(&err, &dir.join("my-agent.md"));
    assert!(victim.exists(), "nothing may be deleted");
}
