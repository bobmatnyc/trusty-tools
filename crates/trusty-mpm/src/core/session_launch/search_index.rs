//! trusty-search project-index registration/reindex helper.
//!
//! Why: split out of `settings.rs` (issue #610 SLOC cap) — the trusty-search
//! index lifecycle (find-or-create the index, then best-effort trigger a
//! reindex so it is actually populated) is a cohesive concern distinct from the
//! output-style/hook/trust-preseed helpers that remain in `settings.rs`.
//! What: [`register_project_index`] is a thin wrapper over the shared
//! [`trusty_common::search_index::ensure_project_indexed`] entry point, which
//! find-or-creates the daemon-side index and ensures it is populated (issue
//! #1908). That register+reindex logic was PROMOTED into trusty-common so
//! trusty-code can reuse the ONE implementation (common entry-point rule) —
//! this module keeps only the wrapper.
//!
//! // #4181: this module also held `trusty_search_mcp_value` /
//! `inject_trusty_search_mcp`, which wrote a `serve --index <id>` stub into the
//! workspace `.mcp.json`. ADR-0042 deleted both — the id this module returns is
//! now exported as `TRUSTY_INDEX` by the spawn instead
//! ([`crate::core::mcp_session_env`]), which `trusty-search serve` honours since
//! #5394.
//! Test: `register_project_index` is covered in `tests_search_index.rs`.

use std::path::Path;

/// Find-or-create the trusty-search index for `project_root`, best-effort
/// trigger a reindex so it is actually populated, and return its id (issues
/// #1373, #1908).
///
/// Why: pinning the serve stub to an index id is only useful if that index
/// actually exists in the daemon — otherwise a query against it returns nothing
/// and the LLM falls back to guessing (the very bug #1373 fixes). The
/// register-and-populate logic was PROMOTED into
/// [`trusty_common::search_index::ensure_project_indexed`] so trusty-code can
/// reuse the ONE implementation (common entry-point rule); this wrapper keeps
/// the session-launch call site and name stable. Derive the canonical index id,
/// best-effort `POST /indexes` + freshness-gated reindex when the daemon is
/// reachable, and never propagate an error (the session must still launch).
///
/// `None` on an unconfirmed registration (#5091): the shared helper used to hand
/// the derived id back even when the create failed or never happened, so this
/// wrapper pinned `.mcp.json` to an index the daemon had never heard of and
/// every `search` in that session answered `404 unknown index` — permanently,
/// invisibly, with the `search` health check still green. It now returns the id
/// only when the daemon confirmed it; otherwise the caller writes the unpinned
/// stub, which `tm doctor`'s `search_index_pin` check reports as a warning
/// instead of a silent dead end.
/// What: delegates to [`trusty_common::search_index::ensure_project_indexed`]
/// with `allow_sensitive_path: false` (issue #2914). A trusty-mpm session
/// workspace is always either the user's checked-out repository or a
/// `.worktrees/<uuid>` leaf inside it — never a legitimate OS-temp path — so
/// this caller, unlike trusty-code's task-start caller, has no reason to
/// bypass the daemon's `SENSITIVE_PATH_PREFIXES` denylist. Before this fix the
/// bypass was unconditional, so a session-launch test standing in a `tempfile`
/// fixture for `project_root` (e.g. a workspace under `/var/folders/…`)
/// silently registered that throwaway directory against whatever trusty-search
/// daemon happened to be running on the developer/CI machine — the root cause
/// of the ephemeral-index leak this issue reports.
///
/// `skip_vector` (#5065 review): forwarded from [`worktree_skip_vector`] rather
/// than left at its `false` default, so launching a session in a worktree
/// cannot undo the BM25+KG-only decision worktree creation made. See that
/// function for why the ordering made this a real drift and not a theoretical
/// one.
/// Test: `register_project_index_withholds_id_when_registration_is_unconfirmed`
/// (#5091) and `register_project_index_never_bypasses_sensitive_path_denylist`
/// (issue #2914 regression) in `tests.rs`; the promoted logic is unit-tested in
/// `trusty_common::search_index::tests`.
pub(crate) fn register_project_index(project_root: &Path) -> Option<String> {
    register_project_index_reporting(project_root).id
}

/// What a launch learned about its project's index (#14185).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LaunchIndex {
    /// The id to pin, or `None` when the daemon confirmed none.
    pub(super) id: Option<String>,
    /// The launch notice when a running daemon refused the index or its
    /// reindex; `None` when it did not, or when no daemon is running.
    pub(super) problem: Option<String>,
}

/// [`register_project_index`], keeping why the index is missing or not
/// refreshed (#14185).
///
/// Why: `prepare_session` dropped every refusal, so a session started on a
/// stale or absent index with nothing on the terminal.
/// What: a refusal of `search.project.ensure` stays the `problem` even when the
/// older path then finds an id, since the index was not refreshed; on the older
/// path, a daemon that did not confirm the index is the `problem`.
/// Test: `a_launch_reports_a_refused_index_and_reindex_14185`.
pub(super) fn register_project_index_reporting(project_root: &Path) -> LaunchIndex {
    let skip_vector = worktree_skip_vector(project_root);
    if skip_vector {
        // #5069: a worktree's index carries no vectors, so launching a session
        // in one must also ensure the base checkout — the facet that owns the
        // embedding lane — actually exists. Worktrees created before #5069 never
        // run the creation-time path again, so launch is the only hook they hit.
        crate::core::base_facet_index::ensure_base_facet_indexed_in_background(
            trusty_common::resolve_project_root(project_root),
        );
    }
    // #10530: pass the registry project; the id is the legacy basename until
    // `REGISTRY_IDS_ADOPTED` flips, so this names the index trusty-code names.
    let registered = registered_project_for(project_root, &crate::project::registry_data_dir());
    // #10531: a registered, non-worktree project asks the daemon the same
    // question registration does; any failure falls through to the older path.
    let ensured = match &registered {
        Some(r) if !skip_vector => ensure_via_daemon(project_root, r).unwrap_or_default(),
        _ => LaunchIndex::default(),
    };
    if ensured.id.is_some() {
        return ensured;
    }
    let report = trusty_common::search_index::ensure_project_indexed_reporting_as(
        project_root,
        registered.as_ref(),
        trusty_common::search_index::IndexOptions::default().with_skip_vector(skip_vector),
    );
    fallback_outcome(ensured.problem, report)
}

/// Fold the older find-or-create path's report into the launch outcome (#14185).
///
/// What: only a confirmed registration yields an id to pin (#5091). An earlier
/// `problem` is kept; without one, `NotConfirmed` is the problem.
/// Test: `an_unconfirmed_registration_is_a_launch_problem_14185`.
pub(super) fn fallback_outcome(
    problem: Option<String>,
    report: trusty_common::search_index::EnsureIndexReport,
) -> LaunchIndex {
    use trusty_common::search_index::IndexRegistration;
    let confirmed = report.registration == IndexRegistration::Confirmed;
    if !confirmed {
        tracing::warn!("trusty-search index not confirmed, so none is pinned (#5091): {report:?}");
    }
    let unconfirmed = (report.registration == IndexRegistration::NotConfirmed).then(|| {
        "trusty-search did not confirm this project's index, so searches are unpinned; \
         see the log and run `tm doctor`"
            .to_string()
    });
    LaunchIndex {
        id: report.index_id.filter(|_| confirmed),
        problem: problem.or(unconfirmed),
    }
}

/// `search.project.ensure` for a registered project at session launch (#10531).
///
/// Why: registration and launch must find-or-create through one daemon call, so
/// they agree on the id and the overlap guard applies to both.
/// What: `None` in a test harness or with no socket, when nothing was asked;
/// otherwise [`ensure_and_refresh`]'s answer. Without an id the caller takes the
/// older client-side path, which the same guards refuse.
/// Test: `ensure_via_daemon_is_silent_under_the_test_harness`.
pub(super) fn ensure_via_daemon(
    project_root: &Path,
    registered: &trusty_common::RegisteredProject,
) -> Option<LaunchIndex> {
    if trusty_common::running_under_test_harness() {
        return None;
    }
    let socket = trusty_common::search_rpc::search_socket().ok()?;
    if !socket.exists() {
        return None;
    }
    Some(ensure_and_refresh(&socket, project_root, registered))
}

/// Ensure the index over `socket`, then refresh a pre-existing one if stale.
///
/// Why: the older launch path also ran a freshness-gated reindex; `ensure`
/// queues one only for an index it just created, so a found index that is empty,
/// stale, or whose first queue failed would otherwise never be populated.
/// What: `created: true` with `reindex_queued: true` already has its reindex.
/// For any other reply (found, or created with a failed first queue), runs
/// [`refresh_if_stale`]. #14185: a refused ensure (except by a daemon that
/// predates the method) or a refused reindex is the `problem`.
/// Test: `a_found_but_empty_index_gets_a_reindex_on_launch`,
/// `a_found_fresh_index_gets_no_reindex_on_launch`,
/// `a_created_index_gets_no_second_reindex_on_launch`,
/// `a_created_index_whose_first_queue_failed_gets_a_reindex_on_launch`,
/// `a_launch_reports_a_refused_index_and_reindex_14185`.
pub(super) fn ensure_and_refresh(
    socket: &Path,
    project_root: &Path,
    registered: &trusty_common::RegisteredProject,
) -> LaunchIndex {
    let root = trusty_common::resolve_project_root(project_root);
    let answer = trusty_common::search_rpc::ensure_project_blocking(
        socket,
        &registered.project_key,
        &registered.name,
        &root,
        None,
        std::time::Duration::from_secs(30),
    );
    let body = match answer {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!("#10531: search.project.ensure at launch: {e:#}");
            let old_daemon = e
                .downcast_ref::<trusty_common::search_rpc::SearchRpcError>()
                .is_some_and(|rpc| rpc.code == trusty_common::uds::server::CODE_METHOD_NOT_FOUND);
            return LaunchIndex {
                id: None,
                problem: (!old_daemon)
                    .then(|| format!("trusty-search refused this project's index: {e:#}")),
            };
        }
    };
    let Some(id) = body.get("index_id").and_then(serde_json::Value::as_str) else {
        return LaunchIndex {
            id: None,
            problem: Some("trusty-search answered without an index id".to_string()),
        };
    };
    let flag = |key: &str| body.get(key).and_then(serde_json::Value::as_bool);
    // A created index whose first queue failed (`reindex_queued` false) is empty
    // and nothing else would populate it.
    let queued = flag("created") == Some(true) && flag("reindex_queued") == Some(true);
    LaunchIndex {
        id: Some(id.to_string()),
        problem: (!queued).then(|| refresh_if_stale(socket, id)).flatten(),
    }
}

/// Queue a reindex of `index_id` unless it is fresh; the problem when none is
/// queued.
///
/// Why: #14185 — `trusty_common`'s `best_effort_trigger_reindex` logs a refusal
/// and returns nothing, so a launch could not report it.
/// What: skips an index with chunks indexed within the hour
/// (`index_is_fresh`); a failed status probe counts as stale. A reindex that is
/// already running is not a failure.
/// Test: `a_found_fresh_index_gets_no_reindex_on_launch`,
/// `a_launch_reports_a_refused_index_and_reindex_14185`,
/// `a_running_reindex_is_no_launch_problem_14185`.
fn refresh_if_stale(socket: &Path, index_id: &str) -> Option<String> {
    use trusty_common::search_rpc::{METHOD_INDEX_REINDEX, METHOD_INDEX_STATUS, call_blocking};
    const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    let params = serde_json::json!({ "index_id": index_id });
    let fresh = call_blocking(socket, METHOD_INDEX_STATUS, params.clone(), CALL_TIMEOUT)
        .is_ok_and(|status| trusty_common::search_index::index_is_fresh(&status));
    if fresh {
        return None;
    }
    let refused = call_blocking(socket, METHOD_INDEX_REINDEX, params, CALL_TIMEOUT).err()?;
    let problem =
        format!("search index {index_id} may be stale; its reindex was not queued: {refused:#}");
    if problem.contains("reindex_already_running") {
        return None;
    }
    tracing::warn!("{problem}");
    Some(problem)
}

/// The registry project whose checkout is `project_root`'s project root (#10530).
///
/// Why: registration and the published active set must derive from the same
/// stored key; both resolve the root first, so this does too.
/// What: [`crate::project::registered_project_for_root_in`] over
/// [`trusty_common::resolve_project_root`]; `None` for an unregistered root.
/// Test: `index_id_matches_between_registration_publication_and_trusty_code` in
/// `project/project_key_tests.rs`.
pub(crate) fn registered_project_for(
    project_root: &Path,
    registry_dir: &Path,
) -> Option<trusty_common::RegisteredProject> {
    let root = trusty_common::resolve_project_root(project_root);
    crate::project::registered_project_for_root_in(registry_dir, &root)
}

/// Should the index for `project_root` be registered BM25+KG-only (#5065 review)?
///
/// Why: BM25+KG-only was not an invariant, only the behaviour of whichever call
/// happened to land first. #5060 registers a worktree's index with
/// `skip_vector: true` at CREATION, but session launch reached the same
/// worktree path through [`register_project_index`] with `skip_vector` at its
/// `false` default. `POST /indexes` is find-or-create and short-circuits on an
/// existing id, so ordering decided the outcome: whenever creation-time
/// indexing failed, was skipped, or simply lost the race, launch minted a
/// vector-bearing index for the worktree and the daemon persisted that choice.
/// Deciding it from the path — the one thing both call sites agree on — removes
/// the ordering dependence entirely.
/// What: resolves the git-root the index will actually be keyed to (the same
/// `resolve_project_root` hop `ensure_project_indexed_with` performs
/// internally) and asks whether THAT directory is a git worktree. Testing
/// `project_root` itself would answer `false` for a session launched from a
/// SUBDIRECTORY of a worktree, whose index is still keyed to the worktree root
/// — reintroducing the same drift through a narrower door. #12813: the rule is
/// [`trusty_common::index_skips_vector`], which trusty-code's registration
/// applies too, so the setting no longer depends on who registers first.
/// Test: `worktree_skip_vector_true_for_worktree_root`,
/// `worktree_skip_vector_true_from_worktree_subdirectory`,
/// `worktree_skip_vector_false_for_plain_clone`.
pub(super) fn worktree_skip_vector(project_root: &Path) -> bool {
    trusty_common::index_skips_vector(project_root)
}
