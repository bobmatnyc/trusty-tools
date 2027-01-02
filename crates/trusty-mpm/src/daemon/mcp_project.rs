//! Daemon-side implementation of the project-registry MCP tools
//! (WI-2 + WI-5, #1519 / #1517).
//!
//! Why: the MCP `StateBackend` (in `mcp_backend.rs`) must service project-registry
//! and NL-resolver tools, but inlining their bodies there would push that file
//! over the 500-SLOC production cap. This module holds the wrapping logic,
//! mirroring the `mcp_session.rs` / `mcp_console.rs` pattern.
//!
//! Four free async functions are exposed:
//! `project_list`, `project_register`, `project_get` (registry CRUD, WI-2) and
//! `project_resolve` (NL→project resolver, WI-5).
//! Each takes `&Arc<DaemonState>` plus parsed arguments and returns a JSON value
//! or a human-readable error string.
//!
//! Test: the dispatch-level tests in `crate::mcp::tests` exercise these
//! functions through the mock backend. `project_register`'s merge-with-
//! existing behaviour (#3025 review follow-up item 4) needs a REAL
//! `DaemonState`/`ProjectRegistry` (a mock cannot observe persistence), so
//! that is covered by this module's own inline `#[cfg(test)]` instead.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::daemon::project_adoption::finish_registration;
use crate::daemon::state::DaemonState;
use crate::project::record::Project;
use crate::project::resolver;

/// Return all registered projects as a JSON array.
///
/// Why: `project_list` gives the driver skill and operators a typed,
/// JSON-native inventory of known repos without scraping CLI text.
/// What: delegates to `DaemonState::project_registry` and serializes all
/// entries; an empty registry returns `{ "projects": [] }`.
/// Test: `dispatch_project_list_tool` in `crate::mcp::tests`.
pub async fn project_list(state: &Arc<DaemonState>) -> Result<Value, String> {
    let registry = state.project_registry().await;
    let projects = registry
        .list()
        .await
        .map_err(|e| format!("project_list: registry error: {e}"))?;
    let values = projects
        .into_iter()
        .map(|p| serde_json::to_value(p).map_err(|e| format!("project_list: serialize error: {e}")))
        .collect::<Result<Vec<Value>, String>>()?;
    let count = values.len();
    Ok(json!({ "projects": values, "count": count }))
}

/// Register or update a project in the registry.
///
/// Why: `project_register` is the typed, JSON-native way to add a project
/// without editing `config.yaml` or restarting the daemon. `gh_user` (#2081)
/// lets an operator declare the project's preferred `gh` account so callers
/// can scope `gh` operations to it instead of relying on a per-session
/// reminder. `gh_account` (#3025) is the SEPARATE spawn-time pinning field:
/// when set, every session spawn/relaunch for this project resolves and
/// injects `GH_TOKEN`/`GH_USER` via
/// [`crate::core::gh_account::resolve_gh_account_env`].
/// What: builds a `Project` from the supplied fields (defaulting
/// `default_branch` to `"main"` when omitted); a `None` param for
/// `stack_hint`/`tags`/`description`/`gh_user`/`gh_account` PRESERVES the
/// current persisted value rather than clearing it (#3025 review follow-up
/// item 4 — mirrors [`crate::daemon::managed_routes::project_registry_routes::register_project_registry_route`](crate::daemon::managed_routes::register_project_registry_route)'s
/// identical fix; see that function's doc for the full rationale and the
/// deliberate `default_branch` exception). Calls `registry.register`, then runs
/// the SHARED [`finish_registration`] (#7357 — the CLI transport runs
/// the same function, so neither can adopt what the other does not), and
/// returns the persisted record with that adoption report beside it as
/// [`crate::daemon::project_adoption::RegisterProjectResponse`]. A decommissioned or archived project keeps
/// both flags, and the response's `inactive_reason` names a session start as
/// the way back (#11969).
/// Test: `dispatch_project_register_tool` in `crate::mcp::tests`;
/// `mcp_project_register_keeps_a_decommissioned_project_and_names_the_way_back`;
/// `project_register_backfills_pre_existing_worktrees`,
/// `project_register_backfill_is_idempotent`,
/// `parity_register_adopts_the_same_worktrees_across_transports`.
#[allow(clippy::too_many_arguments)]
pub async fn project_register(
    state: &Arc<DaemonState>,
    name: &str,
    repo_url: &str,
    default_branch: Option<&str>,
    stack_hint: Option<&str>,
    tags: Option<Vec<String>>,
    description: Option<&str>,
    gh_user: Option<&str>,
    gh_account: Option<&str>,
) -> Result<Value, String> {
    let registry = state.project_registry().await;
    // #2184: `register` REPLACES the whole record and `project_register`'s
    // params don't carry the github/commit-identity binding (operators set
    // those via `config_write`'s per-project fields instead) — preserve any
    // existing binding across a `project_register` call rather than silently
    // wiping it.
    let existing = registry.get(name).await.ok();
    let project = Project {
        name: name.to_string(),
        repo_url: repo_url.to_string(),
        default_branch: default_branch.unwrap_or("main").to_string(),
        stack_hint: stack_hint
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|p| p.stack_hint.clone())),
        tags: tags
            .or_else(|| existing.as_ref().map(|p| p.tags.clone()))
            .unwrap_or_default(),
        description: description
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|p| p.description.clone())),
        gh_user: gh_user
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|p| p.gh_user.clone())),
        gh_account: gh_account
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|p| p.gh_account.clone())),
        github: existing.as_ref().and_then(|p| p.github.clone()),
        commit_name: existing.as_ref().and_then(|p| p.commit_name.clone()),
        commit_email: existing.as_ref().and_then(|p| p.commit_email.clone()),
        // #3455: no param for this tool (set via `tm projects config` /
        // `config_write` instead) — preserve any existing value rather than
        // silently resetting it back to worktree-ON.
        worktree: existing.as_ref().and_then(|p| p.worktree),
        // #10530: carried forward; the store assigns it on first register.
        project_key: existing.as_ref().and_then(|p| p.project_key.clone()),
        // #10988: an upsert never clears a decommissioned state.
        decommissioned_at: existing.as_ref().and_then(|p| p.decommissioned_at),
        archived_at: existing.as_ref().and_then(|p| p.archived_at),
        // #12216: an MCP `project_register` call is an explicit registration.
        registered_via: Some(crate::project::RegistrationSource::Explicit),
    };
    registry
        .register(project.clone())
        .await
        .map_err(|e| format!("project_register: registry error: {e}"))?;
    // #10530: answer with the stored record, which carries the minted key.
    let project = registry.get(name).await.unwrap_or(project);
    // #7357: the SAME function the CLI transport calls, so the two surfaces
    // cannot diverge on what registration adopts.
    // #11969: a decommissioned project stays so; the response says how to revive it.
    // #14185: it also carries a refused search index.
    // #14528: only the first registration builds an index.
    let done = finish_registration(state, project, existing.is_none()).await;
    serde_json::to_value(done).map_err(|e| e.to_string())
}

/// Look up a single project by name.
///
/// Why: `project_get` is the typed point-lookup that lets a driver retrieve
/// a project's `repo_url` and `default_branch` without listing all projects.
/// What: calls `registry.get(name)` and serializes the result; returns a
/// descriptive error string when the name is not registered.
/// Test: `dispatch_project_get_tool` in `crate::mcp::tests`.
pub async fn project_get(state: &Arc<DaemonState>, name: &str) -> Result<Value, String> {
    let registry = state.project_registry().await;
    let project = registry
        .get(name)
        .await
        .map_err(|e| format!("project `{name}` not found: {e}"))?;
    serde_json::to_value(&project).map_err(|e| e.to_string())
}

/// Resolve a natural-language query to the best-matching registered project.
///
/// Why: `project_resolve` is the NL→repo entry point for all surfaces
/// (Telegram free-text, coordinator chat, driver skills) that need to route a
/// human-written query to a specific project without knowing its exact name or
/// URL. Centralising it here keeps routing logic in one testable place.
/// What: lists all registered projects, calls [`resolver::resolve_project`],
/// and serialises the result as:
/// ```json
/// {
///   "primary": {
///     "project": { "name": "…", "repo_url": "…", … },
///     "confidence": 0.95,
///     "reason": "url match"
///   },
///   "needs_disambiguation": false,
///   "matches": [
///     { "project": { … }, "confidence": 0.95, "reason": "url match" }
///   ]
/// }
/// ```
/// On no-match or empty registry `primary` is `null` and `error` explains
/// the failure.
/// Test: `dispatch_project_resolve_tool` in `crate::mcp::tests`.
pub async fn project_resolve(state: &Arc<DaemonState>, query: &str) -> Result<Value, String> {
    let registry = state.project_registry().await;
    let projects = registry
        .list()
        .await
        .map_err(|e| format!("project_resolve: registry error: {e}"))?;

    match resolver::resolve_project(query, &projects) {
        Ok(resolution) => {
            let primary_val = resolution.primary.as_ref().map(|m| {
                json!({
                    "project": serde_json::to_value(&m.project)
                        .unwrap_or(Value::Null),
                    "confidence": m.confidence,
                    "reason": m.reason.label(),
                })
            });
            let all_matches: Vec<Value> = resolution
                .matches
                .iter()
                .map(|m| {
                    json!({
                        "project": serde_json::to_value(&m.project)
                            .unwrap_or(Value::Null),
                        "confidence": m.confidence,
                        "reason": m.reason.label(),
                    })
                })
                .collect();
            Ok(json!({
                "primary": primary_val,
                "needs_disambiguation": resolution.needs_disambiguation(),
                "matches": all_matches,
            }))
        }
        Err(resolver::ResolverError::NoMatch { query: q }) => Ok(json!({
            "primary": null,
            "needs_disambiguation": false,
            "matches": [],
            "error": format!("no project matched query: {q:?}"),
        })),
        Err(resolver::ResolverError::EmptyRegistry) => Ok(json!({
            "primary": null,
            "needs_disambiguation": false,
            "matches": [],
            "error": "project registry is empty; register at least one project first",
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn isolated_state() -> Arc<DaemonState> {
        let root = tempfile::tempdir().expect("tempdir").keep();
        Arc::new(DaemonState::with_root_isolated_managed(root).await)
    }

    /// AC 1 (#12216): the `project_register` MCP tool is an explicit writer.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_records_explicit_origin_12216() {
        let state = isolated_state().await;
        let result = project_register(
            &state,
            "widget",
            "https://github.com/acme/widget",
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("register");
        assert_eq!(result["registered_via"], "explicit", "{result}");
    }

    /// Why (#3025 review follow-up item 4): a `project_register` call that
    /// omits `stack_hint`/`tags`/`description`/`gh_user` must PRESERVE the
    /// currently-persisted values, not wipe them — the MCP-tool counterpart
    /// of `register_preserves_unspecified_optional_fields_on_existing_project`
    /// in `tests/project_registry_routes.rs`.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_preserves_unspecified_optional_fields() {
        let state = isolated_state().await;
        project_register(
            &state,
            "widget",
            "https://github.com/acme/widget",
            None,
            Some("rust"),
            Some(vec!["backend".to_string()]),
            Some("the widget project"),
            Some("bobmatnyc"),
            None,
        )
        .await
        .expect("initial register");

        // Second call carries ONLY gh_account.
        let result = project_register(
            &state,
            "widget",
            "https://github.com/acme/widget",
            None,
            None,
            None,
            None,
            None,
            Some("bob-work"),
        )
        .await
        .expect("gh_account-only re-register");

        assert_eq!(result["gh_account"], "bob-work");
        assert_eq!(result["stack_hint"], "rust");
        assert_eq!(result["description"], "the widget project");
        assert_eq!(result["gh_user"], "bobmatnyc");
        assert_eq!(result["tags"][0], "backend");
    }

    /// Why: a value the SECOND call DOES supply must still override the
    /// existing one — merge-with-existing must never become
    /// merge-that-ignores-new-values.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_explicit_fields_still_override_existing() {
        let state = isolated_state().await;
        project_register(
            &state,
            "widget",
            "https://github.com/acme/widget",
            None,
            Some("rust"),
            None,
            None,
            None,
            Some("bobmatnyc"),
        )
        .await
        .expect("initial register");

        let result = project_register(
            &state,
            "widget",
            "https://github.com/acme/widget",
            None,
            Some("python"),
            None,
            None,
            None,
            Some("bob-work"),
        )
        .await
        .expect("overriding re-register");

        assert_eq!(result["stack_hint"], "python");
        assert_eq!(result["gh_account"], "bob-work");
    }

    /// Register a project whose checkout ALREADY has worktrees, and both get a
    /// record naming it (#7357).
    ///
    /// Why: this is the reported bug end to end. Before the fix registration
    /// wrote a `Project` record and nothing else, so every worktree already on
    /// disk stayed invisible to `reconcile-worktrees`, the `--merged-prs` sweep
    /// and `tm doctor` — all three read one scan that reaches a project only at
    /// `<repos_root>/<owner>/<repo>`.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_backfills_pre_existing_worktrees() {
        let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
        let a = fx.add_worktree("pre-one");
        let b = fx.add_worktree("pre-two");
        let state = isolated_state().await;

        project_register(
            &state,
            "gnomish",
            fx.repo.to_str().expect("utf8 checkout"),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("register");

        let store = crate::project::AdoptionStore::load(&crate::project::registry_data_dir_under(
            state.framework_root(),
        ));
        let paths: Vec<&std::path::PathBuf> = store.entries().iter().map(|e| &e.path).collect();
        for wt in [&a, &b] {
            let canonical = std::fs::canonicalize(wt).expect("canonical worktree");
            assert!(
                paths.contains(&&canonical),
                "{} must have an adoption record; got {paths:?}",
                canonical.display()
            );
        }
        assert!(store.entries().iter().all(|e| e.project == "gnomish"));
    }

    /// Re-registering an already-registered project adds no duplicate records.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_backfill_is_idempotent() {
        let fx = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
        fx.add_worktree("pre-one");
        fx.add_worktree("pre-two");
        let state = isolated_state().await;
        let checkout = fx.repo.to_str().expect("utf8 checkout");

        for _ in 0..2 {
            project_register(
                &state, "gnomish", checkout, None, None, None, None, None, None,
            )
            .await
            .expect("register");
        }

        let store = crate::project::AdoptionStore::load(&crate::project::registry_data_dir_under(
            state.framework_root(),
        ));
        assert_eq!(store.entries().len(), 2, "two worktrees, two records");
    }

    /// The backfill is not a gate: a `repo_url` that is not a local repository
    /// leaves registration succeeding and writes no records.
    /// Test: itself.
    #[tokio::test]
    async fn project_register_succeeds_when_the_checkout_is_not_a_repository() {
        let plain = tempfile::tempdir().expect("tempdir");
        let state = isolated_state().await;

        let result = project_register(
            &state,
            "plainly",
            plain.path().to_str().expect("utf8 path"),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("register must still succeed");

        assert_eq!(result["name"], "plainly");
        let store = crate::project::AdoptionStore::load(&crate::project::registry_data_dir_under(
            state.framework_root(),
        ));
        assert!(store.entries().is_empty());
    }
}
