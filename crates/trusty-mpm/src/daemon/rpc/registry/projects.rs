//! The project-family RPC methods, and the transport-neutral bodies the four
//! legacy `/projects*` routes could not keep in `api.rs` (#6288 slice 5).
//!
//! Why those four bodies live HERE rather than beside their handlers: `api.rs`
//! sits on a frozen SLOC ratchet budget, so four extra `*_op` functions there
//! would push the file toward a cap it may not cross. The same reasoning put
//! slice 2's core bodies in [`crate::daemon::rpc::core_ops`]. The registry-B
//! bodies did NOT need to move — `managed_routes::project_registry_routes` and
//! `managed_routes::project_status` both had headroom, so their `*_op`
//! functions stayed next to the handlers that share them.
//!
//! What: [`register`] mounts ten methods — the four legacy `/projects*` verbs,
//! the four registry-B `/api/v1/projects*` verbs, the `/status` rollup, and
//! the `/decommission` verb (#10988).
//! Nothing here names an HTTP type.
//!
//! Test: the `parity_projects_*` and `parity_project_status_*` cases in
//! `super::tests`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use trusty_common::uds::server::RpcRouter;

use crate::core::project::{KeptRegistryRecord, ProjectInfo, RegisterProjectResponse};
use crate::daemon::api::types::{
    DiscoverProjectsResponse, DiscoveredProjectInfo, ProjectsResponse,
};
use crate::daemon::error::DaemonError;
use crate::daemon::managed_routes::ProjectStatusResponse;
use crate::daemon::managed_routes::project_registry_routes as reg;
use crate::daemon::managed_routes::project_status;
use crate::daemon::mcp_project_decommission::project_decommission_op;
use crate::daemon::state::DaemonState;
use crate::project::Project;
use crate::session_manager::project_decommission::ProjectDecommissionReport;

use super::NoParams;

/// A project name carried as an RPC parameter.
///
/// Why: `GET /api/v1/projects/{name}` puts the identity key in the path, which
/// a JSON-RPC call has nowhere to put — so it becomes a named field.
/// Test: `parity_projects_registry_get_agrees_across_transports`.
#[derive(Debug, Deserialize)]
pub struct NameParams {
    /// The registry key.
    pub name: String,
}

/// `mpm.projects.registry.patch` parameters: the path key plus the PATCH body.
///
/// Why flattened rather than nested: the body's double-`Option` fields carry
/// "absent means unchanged" semantics that a nesting level would not change but
/// would obscure. Flattening keeps the wire identical to the HTTP body with one
/// extra key.
/// Test: `parity_projects_registry_patch_agrees_across_transports`.
#[derive(Debug, Deserialize)]
pub struct PatchProjectParams {
    /// The registry key, from the HTTP route's path segment.
    pub name: String,
    /// The PATCH body, verbatim.
    #[serde(flatten)]
    pub body: reg::PatchProjectBody,
}

/// `mpm.projects.current` parameters.
///
/// Test: `parity_projects_current_agrees_across_transports`.
#[derive(Debug, Deserialize)]
pub struct PathParams {
    /// Directory whose registered project to resolve, or to announce.
    pub path: PathBuf,
}

/// `POST /projects`, `mpm.projects.register` — announce a working directory.
///
/// #7588: this is registry A — what `tm project init` calls. It used to register
/// the path and nothing else, while registry B (`tm projects register`) and the
/// `project_register` MCP tool both ran #7357's worktree backfill, so an
/// operator who reached for the singular verb got exit 0, no `worktrees.json`,
/// and every pre-existing worktree still invisible to `reconcile-worktrees`,
/// `prune-worktrees --merged-prs`, `tm doctor` and the Disk survey. It now runs
/// the SAME backfill, under the name that already owns the checkout when one
/// does — so whichever surface registers first, both end up attributing the
/// directory the same way rather than each claiming it under its own name.
///
/// NOT A GATE, exactly as #7357 established: the backfill reports failures and
/// never raises them. Registration is bookkeeping and must succeed whatever the
/// filesystem says. The report is dropped here rather than returned because
/// registry A's response type is the wire-stable `ProjectInfo` that
/// `tm project init` and the dashboard both read; the adoption counts reach the
/// log, and the records — which is what the operator was actually missing —
/// reach disk.
///
/// #10586: it also writes the registry-B record (`projects.json`) that
/// `tm project list` reads, keyed on the same name, unless a record with that
/// name or that `origin`'s `owner/repo` already exists. A registry-B record
/// needs a `repo_url`, so a directory with no `origin` remote is refused up
/// front. When a record is kept rather than written, the response's
/// `kept_existing` names it; the field is absent after a write. The registry-B
/// write runs before the in-memory insert and the worktree backfill, so a
/// failed write leaves neither behind.
///
/// #11253: `path` is canonicalized first, so a symlink, a trailing slash or a
/// case variant of one checkout gives one name, one record and one map key.
///
/// #11998: a kept record that is decommissioned or archived stays so, nothing
/// unparks, and `inactive_reason` names a session start as the way back. The
/// key is absent for an active project, and the status stays `200`.
///
/// # Errors
///
/// [`DaemonError::InvalidRequest`] when `path` cannot be canonicalized or has
/// no readable `origin` remote; [`DaemonError::Internal`], carrying the
/// store's error text, when the registry-B write fails.
///
/// Test: `post_projects_keeps_a_decommissioned_project_and_names_the_way_back_11998`,
/// `post_projects_names_the_reason_only_while_the_project_is_inactive_11998`,
/// `parity_projects_register_agrees_across_transports`,
/// `register_project_op_disables_git_auto_maintenance`,
/// `register_project_op_backfills_pre_existing_worktrees_7588`,
/// `register_project_op_adopts_under_the_owning_projects_name_7588`,
/// `project_init_then_registry_list_shows_the_project_10586`,
/// `project_init_without_origin_is_refused_and_persists_nothing_10586`,
/// `project_init_keeps_an_existing_registry_record_10586`,
/// `project_init_with_ssh_origin_keeps_the_https_record_10586`,
/// `project_init_registry_write_failure_names_the_cause_10586`,
/// `project_init_reports_the_kept_record_for_a_different_origin_10586`,
/// `project_init_spellings_of_one_checkout_yield_one_record_11253`,
/// `project_init_unresolvable_path_is_refused_11253`,
/// `project_init_builds_the_first_index_once_14528`.
pub async fn register_project_op(
    state: &Arc<DaemonState>,
    path: PathBuf,
) -> Result<RegisterProjectResponse, DaemonError> {
    // #11253: one spelling per checkout for every use below; never the raw path.
    let path = canonical_checkout(&path)?;
    // #10586: no origin, no registry-B record — refuse before any side effect.
    let repo_url = origin_url_for_init(&path)?;
    // #7171: an explicit registration is the "operator points trusty-mpm at
    // an existing repo" case `ensure_base_clone`'s equivalent write does not
    // cover — best-effort and non-fatal.
    crate::core::git_maintenance::disable_and_log(&path);
    // #8511: exclude the harness files and move legacy markers out of the trees.
    crate::session_manager::worktree_marker_migration::prepare_checkout(&path);
    // #7588: same store, same framework root, same function as registry B.
    let store_dir = crate::project::registry_data_dir_under(state.framework_root());
    let name = crate::project::project_owning_checkout(&store_dir, &path)
        .unwrap_or_else(|| crate::core::project::name_from_path(&path));
    // #10586: persist first, so a failed write leaves no in-memory project behind.
    let kept = persist_registry_record(state, &name, &repo_url).await?;
    // #11998: a kept record keeps its flags (#10988); a write is always active.
    let inactive_reason = kept
        .as_ref()
        .and_then(crate::daemon::project_adoption::inactive_reason);
    // #14528: the first registration builds the checkout's index, once.
    let index = start_index(state, kept.as_ref(), &name, &path).await;
    let kept_existing = kept.map(|p| KeptRegistryRecord::redacted(&p.name, &p.repo_url));
    let info = state.register_project(path.clone());
    let report = crate::project::backfill_checkout(&store_dir, &name, &path, chrono::Utc::now());
    if report != crate::project::BackfillReport::default() {
        tracing::info!(
            project = %name,
            checkout = %path.display(),
            recorded = report.recorded,
            already_recorded = report.already_recorded,
            claimed_by_another = report.claimed_by_another,
            skipped = report.skipped,
            "#7588: `tm project init` adopted pre-existing worktrees too"
        );
    }
    let wait = crate::daemon::search_project_ensure::REPORT_WAIT;
    let search_index_error = crate::daemon::search_project_ensure::settled(index, wait).await;
    // #10586: a kept record rides on the 200, so init never reports a silent write.
    Ok(RegisterProjectResponse {
        info,
        kept_existing,
        inactive_reason,
        search_index_error,
    })
}

/// Start the search index of the checkout `tm project init` registered
/// (#14528).
///
/// What: a `kept` record means the project was registered before, so its index
/// is only opened and reported; else the new row's first index is built. A row
/// that cannot be read back is logged and asks for nothing.
/// Test: `project_init_builds_the_first_index_once_14528`.
async fn start_index(
    state: &Arc<DaemonState>,
    kept: Option<&Project>,
    name: &str,
    path: &Path,
) -> Option<crate::daemon::search_project_ensure::RunningEnsure> {
    let by = crate::daemon::search_project_ensure::Registration::by_user(kept.is_none());
    let row = match kept {
        Some(row) => row.clone(),
        None => match state.project_registry().await.get(name).await {
            Ok(row) => row,
            Err(e) => {
                tracing::warn!(project = %name, "#14528: no search index was asked for: {e}");
                return None;
            }
        },
    };
    crate::daemon::search_project_ensure::spawn_first_index(
        state.framework_root(),
        &row,
        Some(path.to_path_buf()),
        by,
    )
}

/// The one spelling of a checkout path that registration keys on.
///
/// Why: #11253: the in-memory map, the derived name and the registry record
/// all read the path; a symlink or a trailing slash gave one checkout two of each.
/// What: [`std::fs::canonicalize`] — absolute, symlinks resolved, and the
/// on-disk case on a case-insensitive macOS volume. A failure is a 400 naming
/// the cause, never a fall back to the raw path.
/// Test: `project_init_spellings_of_one_checkout_yield_one_record_11253`,
/// `project_init_unresolvable_path_is_refused_11253`.
fn canonical_checkout(path: &Path) -> Result<PathBuf, DaemonError> {
    std::fs::canonicalize(path).map_err(|e| {
        DaemonError::InvalidRequest(format!("could not resolve '{}': {e}", path.display()))
    })
}

/// The `origin` URL `tm project init` records, or the refusal it answers.
///
/// Why (#10586, owner ruling 2026-10-31): a registry-B record requires a
/// `repo_url`, and init with no `origin` fails with a clear error rather than
/// registering a project `tm project list` can never show.
/// Test: `project_init_without_origin_is_refused_and_persists_nothing_10586`.
fn origin_url_for_init(path: &Path) -> Result<String, DaemonError> {
    let fix = "add one with `git remote add origin <url>`, or register it with \
               `tm projects register <name> --repo-url <url>`";
    match crate::core::git_origin::get_origin_url(path) {
        Ok(Some(url)) => Ok(url),
        Ok(None) => Err(DaemonError::InvalidRequest(format!(
            "'{}' has no `origin` remote; {fix}",
            path.display()
        ))),
        Err(e) => Err(DaemonError::InvalidRequest(format!(
            "could not read the `origin` remote of '{}' ({e}); {fix}",
            path.display()
        ))),
    }
}

/// Write the registry-B record `tm project init` used to skip (#10586).
///
/// Why: `tm project list` reads `projects.json`; init wrote only the in-memory
/// map, so list stayed empty. An existing record wins — the same name, or the
/// same `owner/repo` under another name and URL form (an operator's
/// `tm projects register`) — so init never overwrites configuration set
/// elsewhere or duplicates a repo.
/// What: one [`crate::project::ProjectRegistry::register_unless_present`] call,
/// so the existence check and the insert share one lock. `Ok(None)` when the
/// record was written; `Ok(Some(kept))` is the full record kept instead, its
/// flags intact (#11998); the caller redacts it. Every store error, `DuplicateProjectKey`
/// included, reaches the caller as a 500 that carries the store's own text.
/// Test: `project_init_then_registry_list_shows_the_project_10586`,
/// `project_init_keeps_an_existing_registry_record_10586`,
/// `project_init_with_ssh_origin_keeps_the_https_record_10586`,
/// `project_init_registry_write_failure_names_the_cause_10586`,
/// `project_init_reports_the_kept_record_for_a_different_origin_10586`,
/// `project_init_kept_record_url_carries_no_userinfo_10586`,
/// `explicit_routes_record_explicit_origin_12216`.
async fn persist_registry_record(
    state: &Arc<DaemonState>,
    name: &str,
    repo_url: &str,
) -> Result<Option<Project>, DaemonError> {
    let registry = state.project_registry().await;
    let project = Project {
        name: name.to_string(),
        repo_url: repo_url.to_string(),
        default_branch: "main".to_string(),
        stack_hint: None,
        tags: vec![],
        description: None,
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        worktree: None,
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        // #12216: `tm project init` is an operator command; a kept `auto` row
        // is upgraded to explicit.
        registered_via: Some(crate::project::RegistrationSource::Explicit),
    };
    // #10586: check and insert under one lock, so no writer lands between them.
    // #10586: a kept record is reported, never a silent success; the
    // `DuplicateProjectKey` arm is gone, so that error is a 500 like the rest.
    match registry.register_unless_present(project).await {
        Ok(kept) => Ok(kept),
        Err(e) => {
            tracing::warn!(error = %e, project = %name, "#10586: project registry write failed");
            Err(DaemonError::Internal(format!(
                "project registry write failed: {e}"
            )))
        }
    }
}

/// `GET /projects`, `mpm.projects.list` — every announced directory.
///
/// Test: `parity_projects_list_agrees_across_transports`.
pub fn list_projects_op(state: &Arc<DaemonState>) -> ProjectsResponse {
    ProjectsResponse {
        projects: state.list_projects(),
    }
}

/// `GET /projects/current`, `mpm.projects.current` — resolve one directory.
///
/// Why: `tm project info` must answer for any registered checkout, not only
/// one announced to this daemon process since it started (#11345).
/// What: the in-memory map first; then the persisted registry
/// (`projects.json`), matching each row's [`local_checkout_for`](crate::project::local_checkout_for) against
/// `path`; then the alias store (`project-paths.json`). Both stores are read
/// on every call, so no second cache exists to drift.
///
/// # Errors
///
/// [`DaemonError::SessionNotFound`] when `path` is not a registered project —
/// the variant this route has always used, so its `404` is unchanged.
/// [`DaemonError::Internal`] when either persisted store cannot be read: an
/// unreadable store is never reported as "not registered".
///
/// Test: `parity_projects_current_agrees_across_transports`,
/// `rpc_projects_current_unregistered_path_is_not_found`,
/// `projects_current_resolves_a_url_registration_after_restart_11345`,
/// `projects_current_resolves_an_alias_registration_after_restart_11345`,
/// `projects_current_unregistered_without_alias_store_is_not_found_11345`,
/// `projects_current_unreadable_alias_store_is_internal_error_11345`,
/// `projects_current_unreadable_registry_is_internal_error_11345`,
/// `projects_current_answers_init_spelling_for_an_alias_path_11253`.
pub async fn current_project_op(
    state: &Arc<DaemonState>,
    path: &Path,
) -> Result<ProjectInfo, DaemonError> {
    // #11253: register keys on the canonical path, so look it up the same way.
    // A path that no longer exists is looked up as given: an unregistered one
    // is still a 404, and a removed checkout's entry can still be read.
    let canonical = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_path_buf(),
        Err(e) => {
            return Err(DaemonError::InvalidRequest(format!(
                "could not resolve '{}': {e}",
                path.display()
            )));
        }
    };
    let (raw, path) = (path, canonical.as_path());
    // Other writers of the map (session start) may hold the raw spelling.
    if let Some(info) = state.project(path).or_else(|| state.project(raw)) {
        return Ok(info);
    }
    // #11345: the in-memory map holds only paths announced since start; the
    // persisted stores are the source of truth. A read failure is an error
    // (fail closed), never a silent "not registered".
    let projects = state
        .project_registry()
        .await
        .list()
        .await
        .map_err(|e| DaemonError::Internal(format!("project registry read failed: {e}")))?;
    let registered = projects.iter().find(|p| {
        crate::project::local_checkout_for(p)
            .is_some_and(|checkout| trusty_common::identifies_same_path(&checkout, path))
    });
    let name = match registered {
        Some(p) => Some(p.name.clone()),
        None => crate::core::project_aliases::ProjectAliasStore::load(state.framework_root())
            .map_err(|e| DaemonError::Internal(format!("project alias store read failed: {e}")))?
            .list()
            .into_iter()
            .find(|a| trusty_common::identifies_same_path(&a.path, path))
            .map(|a| a.alias),
    };
    match name {
        Some(name) => Ok(ProjectInfo {
            name,
            ..ProjectInfo::new(path.to_path_buf())
        }),
        None => Err(DaemonError::SessionNotFound {
            id: raw.display().to_string(),
        }),
    }
}

/// `GET /projects/discover`, `mpm.projects.discover` — the projects Claude Code
/// already knows about.
///
/// Test: `parity_projects_discover_agrees_across_transports`.
pub fn discover_projects_op() -> DiscoverProjectsResponse {
    let projects = crate::core::project_discovery::ProjectDiscovery::discover()
        .into_iter()
        .map(|p| DiscoveredProjectInfo {
            path: p.path.display().to_string(),
            session_count: p.session_count,
            last_session: p.last_session.map(system_time_to_iso8601),
        })
        .collect();
    DiscoverProjectsResponse { projects }
}

/// Render a `SystemTime` as an ISO-8601 / RFC3339 UTC string.
fn system_time_to_iso8601(time: std::time::SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.to_rfc3339()
}

/// Mount the nine project methods.
///
/// Test: `rpc_router_registers_every_documented_method`.
pub fn register(router: RpcRouter, state: &Arc<DaemonState>) -> RpcRouter {
    let held = Arc::clone(state);
    let r = router.typed::<NoParams, ProjectsResponse, _, _>("mpm.projects.list", move |_| {
        let s = Arc::clone(&held);
        async move { Ok(list_projects_op(&s)) }
    });

    let held = Arc::clone(state);
    let r =
        r.typed::<PathParams, RegisterProjectResponse, _, _>("mpm.projects.register", move |p| {
            let s = Arc::clone(&held);
            async move { register_project_op(&s, p.path).await.map_err(Into::into) }
        });

    let held = Arc::clone(state);
    let r = r.typed::<PathParams, ProjectInfo, _, _>("mpm.projects.current", move |p| {
        let s = Arc::clone(&held);
        async move { current_project_op(&s, &p.path).await.map_err(Into::into) }
    });

    let r = r.typed::<NoParams, DiscoverProjectsResponse, _, _>(
        "mpm.projects.discover",
        move |_| async move { Ok(discover_projects_op()) },
    );

    let held = Arc::clone(state);
    let r = r.typed::<NoParams, reg::ProjectsListResponse, _, _>(
        "mpm.projects.registry.list",
        move |_| {
            let s = Arc::clone(&held);
            async move { reg::list_projects_registry_op(&s).await.map_err(Into::into) }
        },
    );

    let held = Arc::clone(state);
    // #7357: the response carries the worktree-adoption report beside the
    // record, identically on both transports.
    let r = r.typed::<reg::RegisterProjectBody, crate::daemon::project_adoption::RegisterProjectResponse, _, _>(
        "mpm.projects.registry.register",
        move |p| {
            let s = Arc::clone(&held);
            async move {
                reg::register_project_registry_op(&s, p)
                    .await
                    .map_err(Into::into)
            }
        },
    );

    let held = Arc::clone(state);
    let r = r.typed::<NameParams, Project, _, _>("mpm.projects.registry.get", move |p| {
        let s = Arc::clone(&held);
        async move {
            reg::get_project_registry_op(&s, &p.name)
                .await
                .map_err(Into::into)
        }
    });

    let held = Arc::clone(state);
    let r = r.typed::<PatchProjectParams, Project, _, _>("mpm.projects.registry.patch", move |p| {
        let s = Arc::clone(&held);
        async move {
            reg::patch_project_registry_op(&s, &p.name, p.body)
                .await
                .map_err(Into::into)
        }
    });

    // #10988: the same body as the MCP tool and the HTTP route.
    let held = Arc::clone(state);
    let r = r.typed::<NameParams, ProjectDecommissionReport, _, _>(
        "mpm.projects.registry.decommission",
        move |p| {
            let s = Arc::clone(&held);
            async move {
                project_decommission_op(&s, &p.name)
                    .await
                    .map_err(Into::into)
            }
        },
    );

    let held = Arc::clone(state);
    r.typed::<NameParams, ProjectStatusResponse, _, _>("mpm.projects.status", move |p| {
        let s = Arc::clone(&held);
        async move {
            project_status::project_status_op(&s, &p.name)
                .await
                .map_err(Into::into)
        }
    })
}
