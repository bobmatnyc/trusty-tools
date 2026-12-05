//! `skills.*` JSON-RPC methods — the daemon's SKILL CATALOG management
//! surface (issue #3449), backing the Foundry GUI's Skills management tab.
//!
//! Why: the GUI's Agents tab (`crate::agents::protocol`) and Skills tab are
//! siblings in the same issue, but tcode's skill model is genuinely
//! narrower than its agent model — worth stating explicitly rather than
//! papering over with a symmetric-looking API that implies a tier that
//! doesn't exist. `crate::skills::discover_skill_metadata` (the ONLY
//! consumer of a project's `.claude/skills/`, wired at `run_task`/
//! `task::executor` time) recognises exactly TWO tiers: the embedded/bundled
//! catalog (`crate::assets::DEFAULT_SKILL_NAMES`, trusty-mpm's universal set
//! minus `tm-*` orchestration skills) and ONE project-scoped disk directory
//! (`<project_root>/.claude/skills/<name>/SKILL.md`) — there is NO
//! user-level `~/.claude/skills` tier the way `crate::agents::agents_dir`
//! has for agents (`skills::locate_skills_dir` takes a `project_root`
//! directly; every call site passes the bound project's root, never
//! `$HOME`). This module's `tier` values are therefore `"bundled"` and
//! `"project"` ONLY — never `"user"` — and `skills.create`/`skills.delete`
//! require an actually-bound project (there is nowhere else on disk for a
//! projectless daemon to persist a user-added skill); a projectless caller
//! gets a clear `-32003 invalid_argument`, not a silent no-op or an
//! invented user-level path nothing else in this crate would ever read.
//! What: [`register`] wires three methods onto a shared, immutable
//! [`SkillsCatalogState`] (an `Option<PathBuf>` project skills dir — `None`
//! when projectless):
//!   - `skills.list` -> `{"skills": [{name, tier, description}]}` — the
//!     catalog `discover_skill_metadata` resolves at `task.run` time: the
//!     project's disk skills (`tier: "project"`) plus every bundled skill no
//!     disk skill shadows (`tier: "bundled"`). Since #12707 (tcode parity
//!     S2) the resolver unions the two, so this listing does too; before it,
//!     both replaced the bundled catalog wholesale (PR #3465).
//!   - `skills.create{name, content}` -> writes
//!     `<skills_dir>/<name>/SKILL.md` from the caller-supplied
//!     Markdown+frontmatter body. Same name-validation contract as
//!     `agents::protocol::validate_agent_name` (shared, not reimplemented —
//!     see that function's docs): rejects a name colliding with a bundled
//!     skill (`-32001 permission_denied`, 403) or an already-existing disk
//!     skill (`-32009 already_exists`, 409). `-32003
//!     invalid_argument` (400) when projectless.
//!   - `skills.delete{name}` -> removes `<skills_dir>/<name>/` recursively.
//!     `-32002 not_found` (404) absent; `-32001 permission_denied` (403) for
//!     a bundled name; `-32003 invalid_argument` (400) when projectless.
//!
//! Test: `tests::*`.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::protocol::validate_agent_name as validate_skill_name;
use crate::jsonrpc::{ConnectionContext, Router, RpcError};

use super::SkillMetadata;

/// Shared, immutable state every `skills.*` handler in this module closes
/// over: the project-scoped skills directory, or `None` when projectless.
///
/// Why: unlike [`crate::agents::protocol::AgentsCatalogState`], there is no
/// user-level fallback directory for skills (see module docs) — `None` is a
/// real, valid state (a projectless daemon can still LIST the bundled
/// catalog), not a placeholder for "not wired up yet".
#[derive(Clone)]
pub struct SkillsCatalogState {
    /// `<project_root>/.claude/skills`, or `None` when no project is bound.
    pub dir: Option<PathBuf>,
}

impl SkillsCatalogState {
    /// Build state from an optional bound project root.
    ///
    /// Why: keeps "resolve the skills dir from the binding, or None" in one
    /// place (today: `crate::serve::build_router_at`).
    /// What: `Some(super::locate_skills_dir(root))` when `project_root` is
    /// `Some`, else `None`.
    pub fn new(project_root: Option<&std::path::Path>) -> Self {
        Self {
            dir: project_root.map(super::locate_skills_dir),
        }
    }
}

/// Register `skills.list`, `skills.create`, `skills.delete` onto `router`.
///
/// Why: mirrors `crate::agents::protocol::register`'s shape for this
/// namespace.
/// Test: `tests::register_wires_all_three_methods`.
pub fn register(router: &mut Router, state: SkillsCatalogState) {
    let s = state.clone();
    router.register(
        "skills.list",
        move |params: Value, ctx: ConnectionContext| {
            let s = s.clone();
            async move { skills_list(&s, params, ctx).await }
        },
    );

    let s = state.clone();
    router.register(
        "skills.create",
        move |params: Value, ctx: ConnectionContext| {
            let s = s.clone();
            async move { skills_create(&s, params, ctx).await }
        },
    );

    let s = state;
    router.register(
        "skills.delete",
        move |params: Value, ctx: ConnectionContext| {
            let s = s.clone();
            async move { skills_delete(&s, params, ctx).await }
        },
    );
}

/// Wire shape for one catalog entry.
fn entry_json(m: &SkillMetadata, tier: &str) -> Value {
    json!({ "name": m.name, "tier": tier, "description": m.description })
}

/// `skills.list` -> the catalog that will ACTUALLY resolve for this project
/// at `task.run` time.
///
/// Why: the GUI's Skills tab roster fetch. It must list exactly what
/// `use_skill` resolves (code-critic PR #3465 re-review, MEDIUM), and the
/// runtime resolver (`discover_skill_metadata`, wired through
/// `FsSkillResolver`) unions disk and bundled skills since #12707.
/// What: ignores `params`. The project's disk skills (`tier: "project"`, none
/// when projectless) plus every bundled skill whose name no disk skill takes
/// (`tier: "bundled"`), via `skills::union_with_defaults`. Sorted by name.
///
/// A FOURTH tier, `"plugin"`, is layered on top when `state.dir` is `Some`
/// and a project root can be recovered from it (issue #3539 — Phase 1
/// Claude Code plugin support): every skill discovered under
/// `<project_root>/.claude/plugins/*/skills/` is added, namespaced
/// `<plugin>:<name>` by `plugins::skills::discover_plugin_skills`. This
/// layer is DELIBERATELY INDEPENDENT of the bundled-vs-project threshold
/// above — it is added identically whatever the project's disk holds, so a
/// project with one custom skill AND a plugin still sees both its custom
/// skill and every plugin skill (#3539's locked precedence-interaction requirement; see
/// `tests::list_plugin_skills_are_additive_alongside_project_custom_skill`).
///
/// #12707: a missing or invalid default skill file is an `-32603` error naming
/// the remedy, never a listing without the bundled catalog.
/// Test: `tests::list_returns_bundled_when_projectless`,
/// `tests::list_returns_bundled_when_disk_empty`,
/// `tests::list_unions_disk_skills_with_bundled_entries`,
/// `tests::list_plugin_skills_are_additive_alongside_project_custom_skill`,
/// `tests::list_fails_closed_when_a_default_skill_is_missing`.
async fn skills_list(
    state: &SkillsCatalogState,
    _params: Value,
    _ctx: ConnectionContext,
) -> Result<Value, RpcError> {
    list_catalog(
        state,
        super::try_embedded_skill_metadata(),
        &super::process_user_skill_dirs(),
    )
}

/// [`skills_list`] over the default catalog `defaults` as read (#12707).
///
/// What: project skills (`tier: "project"`), then user-tier skills no project
/// skill shadows (`tier: "user"`), then the bundled defaults no earlier tier
/// shadows, then plugin skills.
/// Test: `skills::user_tier_tests::list_labels_user_tier_skills`.
pub(crate) fn list_catalog(
    state: &SkillsCatalogState,
    defaults: Result<Vec<SkillMetadata>, trusty_agents_common::agent_content::AgentContentError>,
    user_dirs: &[std::path::PathBuf],
) -> Result<Value, RpcError> {
    // #12707: fail closed; the disk skills alone are not the catalog.
    let defaults = defaults
        .map_err(|e| RpcError::internal(format!("tcode's default skills are unavailable: {e}")))?;
    let disk = state
        .dir
        .as_ref()
        .map(|dir| super::discover_disk_skill_metadata(dir))
        .unwrap_or_default();

    // #12707: disk skills add to the bundled catalog, as `use_skill` sees it.
    let disk_names: Vec<String> = disk.iter().map(|m| m.name.clone()).collect();
    let user = super::discover_user_skill_metadata(user_dirs);
    let user_names: Vec<String> = user.iter().map(|m| m.name.clone()).collect();
    let disk = super::union_with_defaults(disk, user);
    let mut entries: Vec<(String, Value)> = super::union_with_defaults(disk, defaults)
        .iter()
        .map(|m| {
            let tier = if disk_names.contains(&m.name) {
                "project"
            } else if user_names.contains(&m.name) {
                "user"
            } else {
                "bundled"
            };
            (m.name.clone(), entry_json(m, tier))
        })
        .collect();

    if let Some(dir) = &state.dir
        && let Some(project_root) = crate::plugins::project_root_two_levels_up(dir)
    {
        for m in crate::plugins::skills::discover_plugin_skills(&project_root) {
            entries.push((m.name.clone(), entry_json(&m, "plugin")));
        }
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let skills: Vec<Value> = entries.into_iter().map(|(_, v)| v).collect();
    Ok(json!({ "skills": skills }))
}

/// `params` shape for `skills.create`.
#[derive(Deserialize)]
struct CreateParams {
    name: String,
    content: String,
}

/// `skills.create` -> write `<skills_dir>/<name>/SKILL.md` from `content`.
///
/// Why: the GUI's Skills tab add-flow.
/// What: `{"name", "tier": "project"}` on success. `-32003 invalid_argument`
/// when projectless (nowhere to write); invalid `name`; embedded/bundled
/// name collision (`-32001`, 403); existing disk skill (`-32009
/// already_exists`, 409). The existence check is NOT a separate
/// `skill_md.exists()` pre-check — the same TOCTOU hole
/// `agents::protocol::agents_create` had (code-critic PR #3465 review,
/// HIGH 2). Instead: `create_dir_all` the skill directory unconditionally
/// (idempotent — an existing dir is fine, only the `SKILL.md` inside it is
/// the conflict unit), then `agents::protocol::write_new_file`'s atomic
/// `O_CREAT|O_EXCL` create on `SKILL.md` itself.
/// Test: `tests::create_writes_file_and_returns_project_tier`,
/// `tests::create_rejects_when_projectless`,
/// `tests::create_rejects_bundled_name_collision`,
/// `tests::create_rejects_existing_disk_skill`,
/// `tests::create_conflict_does_not_clobber_existing_skill`,
/// `create_refuses_claude_skills_dir` (#12707: `-32001` outside `.trusty-code`).
async fn skills_create(
    state: &SkillsCatalogState,
    params: Value,
    _ctx: ConnectionContext,
) -> Result<Value, RpcError> {
    let p: CreateParams = serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("skills.create: {e}")))?;
    validate_skill_name(&p.name)?;

    let Some(dir) = &state.dir else {
        return Err(RpcError::invalid_argument(
            "skills are project-scoped; bind a project before adding one",
        ));
    };

    if is_bundled_skill_name(&p.name) {
        return Err(RpcError::permission_denied(format!(
            "'{}' is a bundled skill and cannot be overridden by name via this endpoint",
            p.name
        )));
    }

    let skill_dir = dir.join(&p.name);
    let skill_md = skill_dir.join("SKILL.md");
    // #12707: never write outside `.trusty-code/skills` (e.g. `.claude/skills`).
    crate::paths::catalog_guard::guard_catalog_target(dir, &skill_md, "skills", "write to")?;
    std::fs::create_dir_all(&skill_dir)
        .map_err(|e| RpcError::internal(format!("creating skill dir: {e}")))?;
    crate::agents::protocol::write_new_file(&skill_md, &p.content, || {
        format!("skill '{}' already exists on disk", p.name)
    })?;

    Ok(json!({ "name": p.name, "tier": "project" }))
}

/// Whether `name` is one of tcode's bundled default skills.
///
/// Why: the 403 guards on `skills.create`/`skills.delete` must hold with no
/// content installed (#9013); the content-backed catalog is empty then.
/// What: matches the static `DEFAULT_SKILL_NAMES` and `MPM_SKILL_NAMES` tables
/// (`crate::assets::content::is_default_skill`, #12707).
/// Test: `tests::create_rejects_bundled_name_collision`,
/// `tests::delete_bundled_name_returns_permission_denied`, and the no-content
/// `no_content_bundled_skill_name_guard_still_answers_403` e2e.
fn is_bundled_skill_name(name: &str) -> bool {
    crate::assets::content::is_default_skill(name)
}

/// `params` shape for `skills.delete`.
#[derive(Deserialize)]
struct DeleteParams {
    name: String,
}

/// `skills.delete` -> remove `<skills_dir>/<name>/` recursively.
///
/// Why: the GUI's Skills tab remove-flow.
/// What: `{}` on success. `-32003 invalid_argument` when projectless;
/// `-32002 not_found` (404) when no disk skill directory exists under
/// `name` and it is not bundled; `-32001 permission_denied` (403) for a
/// bundled name.
/// Test: `tests::delete_removes_disk_skill_dir`,
/// `tests::delete_rejects_when_projectless`,
/// `tests::delete_missing_name_returns_not_found`,
/// `tests::delete_bundled_name_returns_permission_denied`,
/// `delete_refuses_claude_skills_dir` (#12707: `-32001` outside `.trusty-code`).
async fn skills_delete(
    state: &SkillsCatalogState,
    params: Value,
    _ctx: ConnectionContext,
) -> Result<Value, RpcError> {
    let p: DeleteParams = serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("skills.delete: {e}")))?;
    validate_skill_name(&p.name)?;

    let Some(dir) = &state.dir else {
        return Err(RpcError::invalid_argument(
            "skills are project-scoped; bind a project before deleting one",
        ));
    };

    let skill_dir = dir.join(&p.name);
    // #12707: never delete outside `.trusty-code/skills` (e.g. `.claude/skills`).
    crate::paths::catalog_guard::guard_catalog_target(dir, &skill_dir, "skills", "delete")?;
    if !skill_dir.exists() {
        if is_bundled_skill_name(&p.name) {
            return Err(RpcError::permission_denied(format!(
                "'{}' is a bundled skill and cannot be deleted",
                p.name
            )));
        }
        return Err(RpcError::not_found(format!(
            "no disk skill named '{}'",
            p.name
        )));
    }

    std::fs::remove_dir_all(&skill_dir)
        .map_err(|e| RpcError::internal(format!("deleting skill dir: {e}")))?;
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ConnectionContext {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        ConnectionContext::new(tx)
    }

    /// #12707: a tempdir whose `path()` is `<tmp>/.trusty-code/skills`, the
    /// only place `skills.create`/`skills.delete` may touch.
    struct NativeDir {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
    }

    impl NativeDir {
        fn new(tmp: tempfile::TempDir) -> Self {
            let dir = tmp.path().join(".trusty-code").join("skills");
            std::fs::create_dir_all(&dir).expect("mkdir .trusty-code/skills");
            Self { _tmp: tmp, dir }
        }

        fn path(&self) -> &std::path::Path {
            &self.dir
        }
    }

    #[test]
    fn locate_skills_dir_matches_project_only_tier() {
        // Pins the module doc's central claim: no user-level fallback. The
        // directory itself is trusty-code's own (#5426) — nothing on disk here,
        // so the resolver returns the native default.
        let root = std::path::Path::new("/fake/project");
        let s = SkillsCatalogState::new(Some(root));
        assert_eq!(s.dir, Some(root.join(".trusty-code").join("skills")));
        let projectless = SkillsCatalogState::new(None);
        assert_eq!(projectless.dir, None);
    }

    #[tokio::test]
    async fn list_returns_bundled_when_projectless() {
        let s = SkillsCatalogState::new(None);
        let result = skills_list(&s, Value::Null, ctx()).await.expect("list");
        let skills = result["skills"].as_array().expect("array");
        assert_eq!(
            skills.len(),
            crate::assets::DEFAULT_SKILL_NAMES.len() + crate::assets::MPM_SKILL_NAMES.len()
        );
        assert!(skills.iter().all(|sk| sk["tier"] == "bundled"));
    }

    /// A bound project with an EXISTING BUT EMPTY skills directory still
    /// falls back to the bundled catalog — the same threshold
    /// `discover_skill_metadata`'s own `if !skills.is_empty()` uses, pinned
    /// here at the `skills.list` handler level too (code-critic PR #3465
    /// re-review, MEDIUM).
    #[tokio::test]
    async fn list_returns_bundled_when_disk_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let result = skills_list(&s, Value::Null, ctx()).await.expect("list");
        let skills = result["skills"].as_array().expect("array");
        assert_eq!(
            skills.len(),
            crate::assets::DEFAULT_SKILL_NAMES.len() + crate::assets::MPM_SKILL_NAMES.len()
        );
        assert!(skills.iter().all(|sk| sk["tier"] == "bundled"));
    }

    /// #12707: one trusty-mpm skill file missing from content, with a
    /// non-empty disk skills dir, fails `skills.list` instead of listing the
    /// disk skill alone.
    ///
    /// Why: before this fix `embedded_skill_metadata` turned the content error
    /// into an empty catalog, and the union with the disk skills answered `Ok`
    /// with one `project` row and no sign of the loss.
    /// What: a stub checkout carrying every default skill but `tm-workflow`,
    /// read through `default_skills_from`, fed to the handler's core.
    /// Test: this test.
    #[test]
    fn list_fails_closed_when_a_default_skill_is_missing() {
        let checkout = tempfile::tempdir().expect("checkout tempdir");
        let root = checkout.path();
        for (_, rel) in trusty_common::content::DEV_CLASS_SOURCES {
            std::fs::create_dir_all(root.join(rel)).expect("class dir");
        }
        std::fs::create_dir_all(root.join(".git")).expect(".git");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("Cargo.toml");
        let missing = "tm-workflow";
        assert!(crate::assets::MPM_SKILL_NAMES.contains(&missing));
        for name in crate::assets::DEFAULT_SKILL_NAMES
            .iter()
            .chain(crate::assets::MPM_SKILL_NAMES)
            .filter(|n| **n != missing)
        {
            let path = root
                .join("content")
                .join(crate::assets::content::skill_path(name));
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, format!("---\nname: {name}\n---\nbody\n")).expect("skill");
        }
        let content =
            trusty_agents_common::agent_content::checkout_content(root).expect("checkout");
        let defaults = crate::assets::content::default_skills_from(&content)
            .map(|d| crate::skills::default_skill_metadata(&d));

        let disk = tempfile::tempdir().expect("disk tempdir");
        let dir = disk.path().join("my-custom-skill");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: my-custom-skill\n---\n\nBody.\n",
        )
        .expect("write");
        let s = SkillsCatalogState {
            dir: Some(disk.path().to_path_buf()),
        };

        let err = list_catalog(&s, defaults, &[]).expect_err("a missing default skill must fail");
        assert!(
            err.message.contains(missing),
            "names the file: {}",
            err.message
        );
    }

    /// A project's disk skills add to the bundled catalog, each row tiered by
    /// where it resolves from (#12707, tcode parity S2). The listing still
    /// matches the resolver (PR #3465): both union since #12707.
    #[tokio::test]
    async fn list_unions_disk_skills_with_bundled_entries() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("my-custom-skill");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: my-custom-skill\ndescription: Custom\n---\n\nBody.\n",
        )
        .expect("write");

        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let result = skills_list(&s, Value::Null, ctx()).await.expect("list");
        let skills = result["skills"].as_array().expect("array");
        let resolver = crate::skills::discover_skill_metadata(tmp.path());
        assert_eq!(skills.len(), resolver.len(), "listing matches the resolver");
        let tier = |name: &str| {
            skills
                .iter()
                .find(|sk| sk["name"] == name)
                .map(|sk| sk["tier"].clone())
        };
        assert_eq!(tier("my-custom-skill"), Some(json!("project")));
        assert_eq!(
            tier("verification-before-completion"),
            Some(json!("bundled"))
        );
    }

    #[tokio::test]
    async fn create_writes_file_and_returns_project_tier() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // #12707: create/delete write only beneath `.trusty-code/skills`.
        let tmp = NativeDir::new(tmp);
        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let result = skills_create(
            &s,
            json!({"name": "my-skill", "content": "---\nname: my-skill\n---\n\nBody.\n"}),
            ctx(),
        )
        .await
        .expect("create");
        assert_eq!(result["name"], "my-skill");
        assert_eq!(result["tier"], "project");
        assert!(tmp.path().join("my-skill").join("SKILL.md").exists());
    }

    #[tokio::test]
    async fn create_rejects_when_projectless() {
        let s = SkillsCatalogState::new(None);
        let err = skills_create(&s, json!({"name": "my-skill", "content": "x"}), ctx())
            .await
            .expect_err("must reject projectless create");
        assert_eq!(err.code, -32003);
    }

    #[tokio::test]
    async fn create_rejects_bundled_name_collision() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bundled_name = crate::assets::DEFAULT_SKILL_NAMES[0];
        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let err = skills_create(&s, json!({"name": bundled_name, "content": "x"}), ctx())
            .await
            .expect_err("must reject bundled collision");
        assert_eq!(err.code, -32001);
    }

    #[tokio::test]
    async fn create_rejects_existing_disk_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // #12707: create/delete write only beneath `.trusty-code/skills`.
        let tmp = NativeDir::new(tmp);
        let dir = tmp.path().join("dup-skill");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("SKILL.md"), "---\nname: dup-skill\n---\n\nBody.\n")
            .expect("write");

        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let err = skills_create(&s, json!({"name": "dup-skill", "content": "new"}), ctx())
            .await
            .expect_err("must reject existing disk skill");
        // `-32009 already_exists` — NOT `-32008 active_conflict` (code-critic
        // PR #3465 review, LOW).
        assert_eq!(err.code, -32009);
        assert_eq!(err.data.as_ref().unwrap()["error_type"], "already_exists");
    }

    /// The conflict path must go through `write_new_file`'s atomic
    /// `O_CREAT|O_EXCL` create — a losing `skills.create` can NEVER have
    /// truncated or overwritten the existing `SKILL.md`, even transiently
    /// (code-critic PR #3465 review, HIGH 2).
    #[tokio::test]
    async fn create_conflict_does_not_clobber_existing_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // #12707: create/delete write only beneath `.trusty-code/skills`.
        let tmp = NativeDir::new(tmp);
        let dir = tmp.path().join("dup-skill");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let original = "---\nname: dup-skill\ndescription: ORIGINAL\n---\n\nBody.\n";
        std::fs::write(dir.join("SKILL.md"), original).expect("write");

        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let err = skills_create(
            &s,
            json!({"name": "dup-skill", "content": "CLOBBER"}),
            ctx(),
        )
        .await
        .expect_err("must conflict");
        assert_eq!(err.code, -32009);

        let on_disk = std::fs::read_to_string(dir.join("SKILL.md")).expect("read");
        assert_eq!(on_disk, original, "existing SKILL.md must be untouched");
    }

    #[tokio::test]
    async fn delete_removes_disk_skill_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // #12707: create/delete write only beneath `.trusty-code/skills`.
        let tmp = NativeDir::new(tmp);
        let dir = tmp.path().join("my-skill");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("SKILL.md"), "---\nname: my-skill\n---\n\nBody.\n").expect("write");

        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        skills_delete(&s, json!({"name": "my-skill"}), ctx())
            .await
            .expect("delete");
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn delete_rejects_when_projectless() {
        let s = SkillsCatalogState::new(None);
        let err = skills_delete(&s, json!({"name": "my-skill"}), ctx())
            .await
            .expect_err("must reject projectless delete");
        assert_eq!(err.code, -32003);
    }

    #[tokio::test]
    async fn delete_missing_name_returns_not_found() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // #12707: create/delete write only beneath `.trusty-code/skills`.
        let tmp = NativeDir::new(tmp);
        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let err = skills_delete(&s, json!({"name": "totally-bogus"}), ctx())
            .await
            .expect_err("must 404");
        assert_eq!(err.code, -32002);
    }

    #[tokio::test]
    async fn delete_bundled_name_returns_permission_denied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bundled_name = crate::assets::DEFAULT_SKILL_NAMES[0];
        let s = SkillsCatalogState {
            dir: Some(tmp.path().to_path_buf()),
        };
        let err = skills_delete(&s, json!({"name": bundled_name}), ctx())
            .await
            .expect_err("must 403");
        assert_eq!(err.code, -32001);
    }

    #[tokio::test]
    async fn register_wires_all_three_methods() {
        use trusty_mcp::Request;

        let mut router = Router::new();
        register(&mut router, SkillsCatalogState::new(None));

        let req = Request {
            jsonrpc: Some("2.0".to_string()),
            id: Some(Value::from(1)),
            method: "skills.list".to_string(),
            params: None,
        };
        let resp = router.dispatch(req, &ctx()).await;
        assert!(resp.result.is_some(), "skills.list must be wired");
        assert!(resp.result.unwrap()["skills"].is_array());
    }

    /// `skills.list`'s `plugin` tier is independent of the bundled and
    /// project tiers (see `list_unions_disk_skills_with_bundled_entries`): a
    /// project with ONE custom skill PLUS a plugin still shows both the project's custom skill and every
    /// namespaced plugin skill (issue #3539's locked precedence-interaction
    /// requirement).
    ///
    /// Why: this is the exact test #3539 calls for — proof that neither
    /// side of the interaction suppresses the other.
    /// Test: this test.
    #[tokio::test]
    async fn list_plugin_skills_are_additive_alongside_project_custom_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skills_dir = tmp.path().join(".claude").join("skills");
        let custom_dir = skills_dir.join("my-custom-skill");
        std::fs::create_dir_all(&custom_dir).expect("mkdir");
        std::fs::write(
            custom_dir.join("SKILL.md"),
            "---\nname: my-custom-skill\ndescription: Custom\n---\n\nBody.\n",
        )
        .expect("write");

        let plugin_skill_dir = tmp
            .path()
            .join(".claude")
            .join("plugins")
            .join("my-plugin")
            .join("skills")
            .join("plugin-skill");
        std::fs::create_dir_all(&plugin_skill_dir).expect("mkdir");
        std::fs::write(
            plugin_skill_dir.join("SKILL.md"),
            "---\nname: plugin-skill\ndescription: From a plugin\n---\n\nBody.\n",
        )
        .expect("write");

        let s = SkillsCatalogState {
            dir: Some(skills_dir),
        };
        let result = skills_list(&s, Value::Null, ctx()).await.expect("list");
        let skills = result["skills"].as_array().expect("array");

        let project_entry = skills
            .iter()
            .find(|sk| sk["name"] == "my-custom-skill")
            .expect("the project's own custom skill must still be listed");
        assert_eq!(project_entry["tier"], "project");

        let plugin_entry = skills
            .iter()
            .find(|sk| sk["name"] == "my-plugin:plugin-skill")
            .expect("the namespaced plugin skill must be listed too");
        assert_eq!(plugin_entry["tier"], "plugin");

        // #12707: the bundled catalog is unioned in beside both.
        assert!(
            skills.iter().any(|sk| sk["tier"] == "bundled"),
            "bundled skills are listed beside the project and plugin tiers"
        );
    }
}

// #12707: refusal and fail-closed tests for the create/delete write guard.
#[cfg(test)]
#[path = "protocol_guard_tests.rs"]
mod guard_tests;
