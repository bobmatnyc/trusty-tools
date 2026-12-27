//! Transport-agnostic session-lifecycle core shared by the HTTP routes and the
//! MCP tools (#1221).
//!
//! Why: both the HTTP `…/managed/*` handlers (in this module's `mod.rs`) and the
//! MCP session-lifecycle tools (in `crate::daemon::mcp_session`) must spawn and
//! resume managed sessions with IDENTICAL semantics. Keeping the spawn/resume
//! flow here — rather than duplicating it per transport — guarantees they cannot
//! diverge, and keeps the route file under the 500-SLOC production cap.
//! What: the `SpawnParams` input struct, the `spawn_managed` flow
//! (provision → create tmux host → launch harness), the typed `ResumeManagedError`
//! (so callers map failures to HTTP 404/409/500 by VARIANT, never by `Display`
//! substring), and the `resume_managed` flow (single-round-trip resume + respawn,
//! no TOCTOU pre-flight `get`).
//! Test: `spawn_managed`/`resume_managed` are exercised by the HTTP spawn/resume
//! handler tests and the MCP `session_new_invalid_runtime_errors` /
//! `session_resume_unknown_id_errors` tests, plus the typed-error regression
//! tests `resume_managed_typed_*` in tests/session_manager_mvp.rs.

use std::sync::Arc;

pub(super) use super::session_prep::prepare_inproject_session;

use tracing::{info, warn};

use super::deployment_check::{RepairHost, ensure_deployment_complete};
use super::inproject::try_inproject_spawn;
use super::local_only_spawn::SessionSource;
use super::managed_checkout::deny_worktree_fallback;
use super::reconnect_runtime::reconnect_for_runtime; // #13775: every reconnect site
use super::resume_error::ResumeManagedError;
use crate::daemon::state::DaemonState;
use crate::runtime::{RuntimeKind, build_launch_adapter};
use crate::session_manager::{ManagedSessionId, ManagedSessionState, SessionRecord};
// `ManagedError` moved out of this file's non-test code with the #2577 review
// enum split (see `resume_error.rs`); it is still used by this module's own
// `#[cfg(test)]` `StubTmux` double below.
#[cfg(test)]
use crate::session_manager::ManagedError;

/// Resolve the #3025 `GH_TOKEN`/`GH_USER` spawn-env override for `cwd`,
/// consulting the daemon's shared `ProjectRegistry` (review follow-up — the
/// actual persistence target for a pinned `gh_account`, not the static
/// config file).
///
/// Why: every `adapter.spawn`/`spawn_resume` call site below needs the
/// identical "get the registry, resolve for this workspace" sequence;
/// centralising it here keeps each call site a single `.await` line and
/// guarantees they cannot diverge.
/// What: delegates to `core::gh_account::resolve_gh_account_env_for_registry`,
/// which runs its blocking work (git origin probe, `gh auth token`) via
/// `tokio::task::spawn_blocking` — safe to call directly from these async
/// handlers without stalling the executor.
/// Test: exercised indirectly via the existing `handler_spawn_*`/
/// `resume_managed_*` tests in `tests/session_manager_mvp.rs` (empty-registry
/// case — no regression); the registry-matching logic itself is unit-tested
/// in `core::gh_account_spawn_env_tests`.
pub(super) async fn resolve_gh_env(
    state: &Arc<DaemonState>,
    cwd: &std::path::Path,
) -> Vec<(String, String)> {
    let registry = state.project_registry().await;
    crate::core::gh_account::resolve_gh_account_env_for_registry(&registry, cwd).await
}

/// Transport-agnostic inputs for spawning a managed session.
///
/// Why: both the HTTP `POST /…/managed` handler and the MCP `session_new` tool
/// need to spawn a session with the same semantics; a shared struct lets one
/// [`spawn_managed`] function serve both without the MCP path re-implementing
/// the provision→create→spawn ritual.
/// What: the same fields as `super::SpawnRequest` but plain owned types (no
/// axum/serde extraction), so non-HTTP callers can build it directly.
/// Test: `spawn_managed` is exercised via `crate::daemon::mcp_session`'s
/// `session_new_invalid_runtime_errors` and the HTTP spawn tests.
#[derive(Debug, Clone)]
pub struct SpawnParams {
    /// Absolute path to an EXISTING local directory the session runs in (ADR-0055).
    pub repo_url: String,
    /// #12077: the client's Claude Code sandbox opt-in (`TM_CLAUDE_SANDBOX=1`);
    /// `false` for every non-client caller. Stored on the record.
    pub claude_sandbox: bool,
    /// Git branch or ref to check out.
    pub git_ref: String,
    /// Human-readable task description for the session.
    pub task: String,
    /// Optional name hint overriding the auto-generated tmux session name.
    pub name_hint: Option<String>,
    /// Optional runtime selector (`"claude-code"` | `"tcode"` | `"tcode-micro"`).
    pub runtime: Option<String>,
    /// Whether the spawned session is EPHEMERAL (a test/throwaway session) (#1508).
    ///
    /// Why: e2e harnesses (and any caller that knows it is creating a disposable
    /// session) set this so the bulk-teardown and age-based reap paths may clean
    /// the session up automatically. `None`/`Some(false)` → a normal, durable
    /// session that the automatic paths never touch.
    pub ephemeral: Option<bool>,
    /// Whether this spawn originates from the MCP tool surface (#1836, #1837).
    ///
    /// Why: an MCP-triggered `session_new` call can mint real infrastructure
    /// for any repo an LLM caller names, with zero operator confirmation (the
    /// ARIA incident). `true` subjects the spawn to the two-layer MCP spawn
    /// gate (off-by-default + registry allowlist,
    /// [`super::mcp_spawn_gate::ensure_mcp_spawn_allowed`]) BEFORE any
    /// provisioning begins. `false` — set by the HTTP route (`tm launch`/`tm
    /// ticket` clients) and the SM-STDIO adapter (`sm.sessions.launch`) — never
    /// gates; those are trusted, explicitly-operator-driven paths.
    pub mcp_initiated: bool,
    /// Whether to AUTO-INJECT `task` into the spawned pane once the runtime is
    /// ready (issues #1903 / #1299).
    ///
    /// Why: `--task` is meant to be turnkey — the session should start working
    /// on the task immediately after spawn. `None`/`Some(true)` inject (the
    /// default, so `tm session new`, `tm ticket`, and MCP/SM callers are all
    /// turnkey without opting in). `Some(false)` selects the legacy
    /// metadata-only behavior (`tm session new --no-inject`), for callers that
    /// deliver the task themselves via `tm session send`. Injection is
    /// additionally gated by [`crate::session_manager::should_inject_task`]
    /// (non-empty task, Claude Code runtime, session reached `Active`).
    pub inject_task: Option<bool>,
    /// Optional Deliverable id to bind this session to (DOC-35 §10.6, #2379).
    ///
    /// Why: `tm sessions new --deliverable <id>` links a session to a
    /// Deliverable so its status/ls output can surface which unit of work the
    /// session is advancing (§10.6: 1 Deliverable ↔ many Sessions). Carried as
    /// the raw stringified id here — the HTTP route (`spawn_session`) is
    /// responsible for validating the Deliverable exists AND belongs to the
    /// spawning project BEFORE any provisioning side effect (a 404-style
    /// [`crate::daemon::error::DaemonError::DeliverableNotFound`] otherwise);
    /// [`spawn_managed`] trusts that pre-validation and just persists the
    /// pointer post-creation via
    /// [`crate::session_manager::SessionManager::set_deliverable_id`]. A
    /// malformed or absent id is silently a no-op link (`None`) — never a
    /// reason to fail an otherwise-successful spawn.
    pub deliverable_id: Option<String>,
    /// Whether to FORCE a brand-new session even when a live in-project session
    /// for the same project already exists (#2450).
    ///
    /// Why: the #1707 in-project reconnect pre-flight silently ADOPTS an
    /// existing live session for the same `source_id` (returning it instead of
    /// spawning). A surface that explicitly means "launch a NEW session" — the
    /// `tm` picker's "\[N\] launch new session" choice, `tm session new`/`session
    /// start` — would otherwise have its `--task` injected into an unrelated
    /// live session. `true` SKIPS the reconnect pre-flight (always spawns
    /// fresh); `false` (the default, so programmatic/idempotent callers — MCP
    /// `session_new`, the SM-STDIO adapter, the chat surfaces — keep
    /// reconnecting) preserves #1707.
    pub force_new: bool,
    /// Whether the CALLER EXPLICITLY ASKED for a per-session git worktree (#5274).
    ///
    /// Why: a PM session runs on the project's main checkout, and the project's
    /// `worktree` flag cannot change that — that flag governs whether the AGENTS
    /// a PM dispatches get isolated, which is a different question with a
    /// different answer (owner ruling, 2026-08-09: "`worktree: false` means that
    /// the entire project works on the main checkout"). Placement therefore needs
    /// an input that only a person can supply, and this is it: a launch-time
    /// request carried from `tm launch --worktree` / a `"worktree": true` HTTP
    /// spawn body down to [`spawn_managed_routed`]'s branch point. Reading the
    /// registry there instead is the defect this field exists to prevent — it
    /// would let a machine-global config decide where a human's session runs.
    /// What: `true` provisions the per-session worktree (the pre-#5274 in-project
    /// behaviour); `false` — the default for every programmatic caller — spawns
    /// on the main checkout via
    /// [`super::launch_on_main::spawn_managed_on_main`]. Only the in-project
    /// branch reads it; a remote `repo_url` has no main checkout to sit on and
    /// still clones.
    /// Test: `super::tests::spawn_request_worktree_wire_shape` pins the wire
    /// shape this field is fed from; the placement behaviour it selects is
    /// covered on the CLI twin of the same rule by
    /// `provision_for_launch_ignores_a_registered_worktree_true_project`,
    /// `provision_for_launch_without_a_request_uses_the_main_checkout`, and
    /// `provision_for_launch_explicit_request_creates_worktree` in
    /// `bin/tm/commands/managed_workspace_tests.rs`.
    pub worktree: bool,
}

/// Spawn a managed session, shared by the HTTP handler and the MCP tool.
///
/// Why: the spawn flow (resolve runtime → provision workspace → create tmux host
/// → launch harness) must be identical across transports; centralising it here
/// means the MCP `session_new` tool is a true thin wrapper rather than a
/// divergent copy.
/// What: in order — (0) parses the runtime selector (an unknown value is an early
/// `Err` before any side effect); (1) provisions an isolated workspace; (2)
/// creates the tmux session rooted at that workspace; (3) spawns the selected
/// runtime in the pane (a spawn failure marks the record errored but is not
/// fatal — the record still exists); (4) clears the project's decommissioned
/// state (#10988), returning `Err` when that fails. Returns the final
/// [`SessionRecord`].
/// Test: `crate::daemon::mcp_session::tests::session_new_invalid_runtime_errors`
/// covers the early runtime-rejection path; the HTTP spawn tests cover the
/// provision/create/spawn path; `a_launch_on_main_spawn_reactivates_a_decommissioned_project`
/// and `a_spawn_reports_a_failed_reactivation` cover step 4.
///
/// #2605: the session id is now a CALLER-SUPPLIED parameter rather than minted
/// internally, so the asynchronous-spawn path (`background: true`) can learn it
/// BEFORE provisioning starts — it returns that id to the client immediately
/// (to poll `provision-status`), keys the
/// [`crate::daemon::provisioning::ProvisioningRegistry`] on it, and correlates
/// the `provisioning_stage` SSE frames the background task streams by it. NOTE:
/// on the reconnect-to-existing-session outcome (#1707) the returned record's
/// id may DIFFER from `session_id`; callers that keyed anything on `session_id`
/// must read the final id off the returned record. Synchronous callers simply
/// pass a fresh [`ManagedSessionId::new()`].
pub async fn spawn_managed(
    state: &Arc<DaemonState>,
    session_id: ManagedSessionId,
    params: SpawnParams,
) -> Result<SessionRecord, String> {
    // Config is loaded ONCE here and reused below for both the MCP spawn gate
    // and the workspace-root resolution, so the two cannot read divergent
    // snapshots of `config.yaml` within a single spawn.
    let config = crate::core::trusty_tools_config::TrustyToolsConfig::load();

    // Step 0: resolve the runtime backend (default claude-code). Reject unknown
    // selectors BEFORE any provisioning so a typo never leaves an orphan
    // workspace.
    let runtime = match params.runtime.as_deref() {
        None => RuntimeKind::default(),
        Some(raw) => raw.parse::<RuntimeKind>().map_err(|e| e.to_string())?,
    };

    // Step 0.2 — ADR-0055 / #6000: a `repo_url` that is not an existing local
    // directory has nowhere to route now that trusty-mpm clones nothing. Refuse
    // it here, ahead of the MCP spawn gate below, because this is the more
    // specific defect: no daemon configuration can make a remote URL work, and
    // the message names the two-step remedy that does.
    crate::core::local_repo_url::require_local_repo_url(&params.repo_url)
        .map_err(|e| e.to_string())?;
    // #12077 AC3: an opted-in spawn that cannot run on its workspace tmux server
    // (the daemon's `TM_WORKSPACE_TMUX` and tmux decide) is refused before any
    // worktree, tmux session or record exists.
    let mgr = state.session_manager().await;
    mgr.require_launch_target(params.repo_url.as_ref(), params.claude_sandbox)
        .map_err(|e| e.to_string())?;

    // Step 0.4 — MCP SPAWN GATE (#1836, #1837): an MCP-triggered spawn (never a
    // `tm launch`/`tm ticket`/SM-STDIO call — see `SpawnParams::mcp_initiated`)
    // must be refused BEFORE any side effect when MCP spawning is disabled
    // (the default) or the target repo is not an already-known project. This
    // runs before `ManagedSessionId::new()` so a refusal mints nothing.
    if params.mcp_initiated {
        let registry = state.project_registry().await;
        super::mcp_spawn_gate::ensure_mcp_spawn_allowed(&registry, &config, &params.repo_url)
            .await?;
    }

    // Wrap the ENTIRE spawn dispatch — in-project, local-path, AND clone-based
    // — in a `provisioning_stage` scope (issue #1904 stretch goal; #1919 fix).
    // Before #1919 only the (since removed, ADR-0055) clone-based tail was
    // wrapped here, so the `is_local_workdir` branch below — covering BOTH
    // `spawn_managed_inproject` and `spawn_managed_local` — returned before
    // this scope was ever installed. Since #1916 unified `tm session start`
    // onto `spawn_managed_inproject`, that branch is now the dominant path,
    // so every `emit(...)` call anywhere in ITS call tree (including
    // `try_inproject_spawn`'s `ensure_base_clone` first-run clone, several
    // layers deep in `inproject.rs`) now also broadcasts on the daemon's
    // existing SSE channel — no signature changes needed anywhere in that
    // call tree, per `core::provisioning_stage`'s module doc. The client
    // correlates by `repo_url` (it cannot know `session_id` until this whole
    // call returns).
    let emitter = crate::core::provisioning_stage::StageEmitter::new(
        session_id.to_string(),
        params.repo_url.clone(),
        state.event_tx.clone(),
    );
    // Capture the injection opt-out and the (already HTTP-layer-validated)
    // Deliverable link before `params` is moved into the routed dispatch.
    // inject_task: `None`/`Some(true)` → turnkey (inject); `Some(false)` →
    // metadata-only (`--no-inject`).
    let inject_flag = params.inject_task != Some(false);
    let deliverable_id = params.deliverable_id.clone();
    let mut record = crate::core::provisioning_stage::scoped(
        emitter,
        spawn_managed_routed(state, session_id, params, runtime, config),
    )
    .await?;

    // Deliverable linkage (DOC-35 §10.6, #2379): the HTTP route already
    // validated `deliverable_id` exists and belongs to this project BEFORE
    // provisioning started, so this is a trusting, non-fatal persist of a
    // PURE POINTER — never a reason to fail an otherwise-successful spawn,
    // and never a mutation of the Deliverable itself (§11 forbids
    // auto-transitions). The local `record` is updated too so the immediate
    // spawn response already reflects the link, not just later `GET`s.
    if let Some(raw_id) = deliverable_id {
        match raw_id.parse::<crate::deliverable::DeliverableId>() {
            Ok(did) => match state
                .session_manager()
                .await
                .set_deliverable_id(&record.id, did)
                .await
            {
                Ok(()) => record.deliverable_id = Some(did),
                Err(e) => warn!(
                    id = %record.id,
                    "spawn_managed: set_deliverable_id failed: {e}; deliverable link not recorded"
                ),
            },
            Err(e) => warn!(
                id = %record.id,
                "spawn_managed: deliverable_id {raw_id:?} failed to re-parse (already validated by the HTTP layer): {e}"
            ),
        }
    }

    // Turnkey task injection (#1903 / #1299): once the pane is up and the
    // runtime is ready, deliver the task through the same seam `tm session send`
    // uses, so `tm session new --task` / `tm ticket` start working immediately
    // instead of sitting idle at an empty prompt.
    spawn_task_injection(state.clone(), record.clone(), inject_flag);

    // #10988: every spawn path (launch-on-main, worktree, local-only) returns
    // through here, so this is the one place a new session reactivates its
    // decommissioned project. A failure is the caller's error: the session
    // runs, but the project still reads decommissioned.
    let registry = state.project_registry().await;
    reactivate_project(&registry, &record).await?;
    // #10989: undo a decommission park of this project's index. #14528: it is
    // opened without a reindex, and its state never fails the spawn.
    state
        .session_manager()
        .await
        .restore_parked_index(&registry, &record)
        .await?;

    Ok(record)
}

/// Reactivate the project `record` binds to, naming a failure (#10988).
///
/// Why: spawn and operator resume (#11983) both return a reactivation failure
/// as the route error, so the operator sees the project still reads
/// decommissioned. What: [`crate::project::ProjectRegistry::reactivate_for_session`]
/// with its error worded for the caller.
/// Test: `a_failed_reactivation_on_operator_resume_is_the_route_error`.
async fn reactivate_project(
    registry: &crate::project::ProjectRegistry,
    record: &SessionRecord,
) -> Result<Vec<String>, String> {
    registry.reactivate_for_session(record).await.map_err(|e| {
        format!(
            "session {} ({}) is running, but its project could not be reactivated and \
             still reads decommissioned (#10988): {e}",
            record.id, record.tmux_name
        )
    })
}

/// Kick off turnkey `--task` injection for a freshly-spawned session (#1903 / #1299).
///
/// Why: `--task` must be turnkey — after the runtime launches, the task is typed
/// into the pane so the session starts working immediately. Delivery has to WAIT
/// for the runtime to be ready (keystrokes sent before `claude` execs are lost),
/// which can take a few seconds; blocking the spawn response on that would make
/// every caller wait, so this runs in a detached background task (mirroring
/// `daemon::services::session_service::spawn_pid_capture`).
/// What: gates on [`crate::session_manager::should_inject_task`] (opt-out flag,
/// non-empty task, Claude Code runtime — `tcode` injects the task in its own
/// launch command — and a session that reached `Active`); when it passes, spawns
/// a Tokio task that awaits
/// [`crate::session_manager::SessionManager::inject_task_when_ready`]. A skip or
/// failure is non-fatal: the task remains on the record as metadata, deliverable
/// via `tm session send`.
/// Test: the gate is unit-tested in `session_manager::task_inject`; the delivery
/// via the fake seam is covered there too. This wiring is side-effect-only
/// (fire-and-forget) and exercised by the live `#[ignore]` e2e flow.
fn spawn_task_injection(state: Arc<DaemonState>, record: SessionRecord, inject_flag: bool) {
    if !crate::session_manager::should_inject_task(
        inject_flag,
        &record.task,
        record.runtime,
        &record.state,
    ) {
        return;
    }
    tokio::spawn(async move {
        let mgr = state.session_manager().await;
        match mgr.inject_task_when_ready(&record.id, &record.task).await {
            Ok(true) => {}
            Ok(false) => warn!(
                id = %record.id,
                name = %record.tmux_name,
                "turnkey task injection skipped (runtime never became ready); task retained as metadata"
            ),
            Err(e) => warn!(
                id = %record.id,
                name = %record.tmux_name,
                "turnkey task injection failed: {e}; task retained as metadata"
            ),
        }
    });
}

/// Route a spawn to the in-project, local-path, or clone-based branch (#1919).
///
/// Why: extracted from [`spawn_managed`] so the `provisioning_stage::scoped`
/// wrapper installed there covers ALL THREE spawn branches uniformly — this
/// function is exactly the routing logic `spawn_managed` used to run inline
/// after `is_local_workdir` detection, before #1919 moved the scope to cover it.
/// What: local-path fast path (#1433) — if `repo_url` is an existing local
/// absolute directory, tries in-project DETECTION (#1706, via
/// `try_inproject_spawn`, which since #2032 only ensures the base clone and
/// returns `(base_path, owner, repo)` — it no longer creates the worktree
/// itself). On a match, this function resolves the SEMANTIC tmux name here —
/// BEFORE the per-session worktree exists — via
/// `SessionManager::resolve_session_name`, folding in
/// `inproject::worktree_name_collides` as the extra collision predicate so a
/// name whose worktree dir/branch already exists is retried with the next
/// free serial instead of silently colliding. It then creates the worktree at
/// that resolved name (`inproject::create_session_worktree`) and dispatches to
/// `spawn_managed_inproject`, threading the resolved name through so
/// `create_with_id` never re-derives it (issue #2032 — a session's tmux name
/// is derived in exactly ONE place). A failure in detection, name resolution,
/// or worktree creation is an ERROR when this launch asked for a worktree and
/// falls through to `spawn_managed_local` only when it did not — see
/// [`super::managed_checkout::deny_worktree_fallback`]. A `repo_url` that is
/// not a local directory never reaches here — [`spawn_managed`] refuses it
/// (ADR-0055).
///
/// The no-worktree branch runs in the MANAGED checkout
/// (`<workspace-root>/<owner>/<repo>`), not in the launch directory:
/// [`super::managed_checkout::resolve_placement`] compares the two and
/// provisions the managed checkout when the launch came from anywhere else. The
/// launch directory is never written to.
/// Test: exercised transitively by the same tests that covered the inline
/// version before extraction (HTTP spawn tests, MCP session tests); the
/// stage-emission behaviour added by #1919 is covered by
/// `prepare_inproject_session_emits_stage_events_in_order` in this module's
/// `tests` submodule and `ensure_base_clone_emits_cloning_repo_only_on_fresh_clone`
/// in `inproject::tests`.
async fn spawn_managed_routed(
    state: &Arc<DaemonState>,
    session_id: ManagedSessionId,
    params: SpawnParams,
    runtime: RuntimeKind,
    config: crate::core::trusty_tools_config::TrustyToolsConfig,
) -> Result<SessionRecord, String> {
    // Detection heuristic (documented): the string is an ABSOLUTE path that EXISTS
    // and is a DIRECTORY on the daemon host. Anything else (a `https://…` /
    // `git@…` URL, a relative path, a non-existent path) falls through to the
    // existing clone-based provisioning below, so remote-URL callers are unaffected.
    if is_local_workdir(&params.repo_url) {
        // In-project path (#1706): if the local directory is a git repo with a
        // GitHub remote, spawn against a per-session worktree of a protected base
        // clone rather than using the directory directly. If it is NOT a git repo
        // with a GitHub remote (no `.git`, no remote origin, non-GitHub URL), fall
        // through to the existing local-path spawn.
        let local_path = std::path::Path::new(&params.repo_url);

        // #5274: a PM session runs on the project's main checkout. Decided
        // BEFORE `try_inproject_spawn` (which would otherwise establish a base
        // clone as a side effect even when it's never going to be used) so the
        // default placement creates neither a base clone NOR a worktree — the
        // wasted-disk-space complaint #3455 raised, now the common case rather
        // than an opt-out. Only a GitHub-remote-having local checkout can reach
        // `spawn_managed_on_main` (it needs `owner`/`repo` for the source id),
        // which mirrors `try_inproject_spawn`'s own detection.
        // #4734: the `?` propagates a git-read failure rather than letting it
        // read as "not a GitHub checkout" and silently pick a different placement.
        if let Some(origin_url) = super::inproject::get_origin_url(local_path)?
            && let Some(gh) = trusty_common::github_path::parse_github_path(&origin_url)
        {
            // #5274: `params.worktree` is the ONLY input here, and that is the
            // point. The project's `worktree` flag (`.trusty-mpm.toml`, then the
            // registry — `project::worktree_enabled_for_project`) governs whether
            // the AGENTS this session dispatches get isolated; it does not decide
            // where the session itself runs. Consulting it here is what let a
            // machine-global config silently relocate a human's session, so the
            // branch reads the launch-time request instead — see
            // `SpawnParams::worktree`.
            if !params.worktree {
                info!(
                    id = %session_id,
                    launch_dir = %local_path.display(),
                    "spawn_managed: no explicit worktree request (#5274); \
                     launching the session in the managed checkout"
                );
                // Same reconnect pre-flight the worktree branch runs below
                // (#1707 + `force_new` opt-out, #2450): a live session for
                // this repo reconnects instead of spawning a duplicate.
                {
                    let mgr = state.session_manager().await;
                    let existing = mgr.list().await;
                    let source_id = format!("{}/{}", gh.owner, gh.repo);
                    if let Some(live) = reconnect_for_runtime(runtime, &existing, |r| {
                        reconnect_candidate(params.force_new, r, &source_id, &*mgr.tmux_driver())
                    }) {
                        info!(
                            id = %live.id,
                            source_id = %source_id,
                            "spawn_managed (launch-on-main): reconnecting to existing live session"
                        );
                        return Ok(live);
                    }
                }
                // ADR-0037: "the project's main checkout" is the MANAGED
                // checkout, not wherever the operator typed `tm`. Resolved
                // after the reconnect check so a reconnect never provisions.
                let placement =
                    super::managed_checkout::resolve_placement(local_path, &gh, &origin_url)?;
                super::foreign_harness::warn_for_launch(local_path, &placement);
                return super::launch_on_main::spawn_managed_on_main(
                    state,
                    &session_id,
                    &params,
                    runtime,
                    super::launch_on_main::Dirs {
                        placement: &placement,
                        launch: local_path,
                    },
                    &SessionSource::github(&gh.owner, &gh.repo),
                )
                .await;
            }
        }

        // #8934: a repository root with no `origin` runs local-only.
        if crate::core::remote_mode::is_local_only_root(local_path)? {
            return super::local_only_spawn::spawn_managed_local_only(
                state,
                &session_id,
                &params,
                runtime,
                local_path,
                &config,
            )
            .await;
        }
        match try_inproject_spawn(local_path) {
            Ok(Some((base, owner, repo))) => {
                // Reconnect pre-flight (#1707), HOISTED AHEAD of worktree
                // reservation (#2450): the reconnect used to live inside
                // `spawn_managed_inproject`, which meant `reserve_inproject_worktree`
                // had already created (then left for pruning) a fresh
                // `.worktrees/<name>` slice before the reconnect returned the
                // existing session — worktree litter, including a locked orphan.
                // Running the check here, before any worktree is reserved, means
                // a reconnect creates ZERO worktrees. Gated by `force_new` so an
                // explicit "launch new" surface always spawns fresh instead of
                // adopting an unrelated live session for the same project.
                {
                    let mgr = state.session_manager().await;
                    let existing = mgr.list().await;
                    let source_id = format!("{owner}/{repo}");
                    if let Some(live) = reconnect_for_runtime(runtime, &existing, |r| {
                        reconnect_candidate(params.force_new, r, &source_id, &*mgr.tmux_driver())
                    }) {
                        info!(
                            id = %live.id,
                            source_id = %source_id,
                            "spawn_managed (inproject): reconnecting to existing live session"
                        );
                        return Ok(live);
                    }
                }
                match reserve_inproject_worktree(
                    state,
                    &session_id,
                    &params,
                    local_path,
                    &base,
                    &repo,
                    &config,
                )
                .await
                {
                    Ok((worktree, reserved_name)) => {
                        return spawn_managed_inproject(
                            state,
                            &session_id,
                            &params,
                            runtime,
                            worktree,
                            SessionSource::github(&owner, &repo),
                            reserved_name,
                        )
                        .await;
                    }
                    // ADR-0037: an explicit worktree request that cannot be
                    // honoured is an error, never a quiet different placement.
                    Err(e) => deny_worktree_fallback(&session_id, params.worktree, &e)?,
                }
            }
            Ok(None) => {
                // Not a git repo with a GitHub remote — use local-path fast path.
            }
            // Same rule as the reservation arm above: see `deny_worktree_fallback`.
            Err(e) => deny_worktree_fallback(&session_id, params.worktree, &e)?,
        }
        return Err(super::local_only_spawn::spawn_managed_local(
            &session_id,
            &params,
        ));
    }

    // #6000 / ADR-0055: `spawn_managed` refuses a non-local `repo_url` before
    // any side effect, so this arm is unreachable in production. It returns the
    // same refusal rather than panicking, so a future caller that bypasses that
    // gate fails loudly instead of taking the daemon down.
    Err(crate::core::local_repo_url::NonLocalRepoUrl {
        repo_url: params.repo_url.clone(),
    }
    .to_string())
}

/// Resolve the semantic tmux name and create the per-session worktree for the
/// in-project spawn path (issue #2032).
///
/// Why: split out of [`spawn_managed_routed`] so the name-resolution-then-
/// worktree-creation sequence — the actual #2032 hoist — reads as one clear
/// step, and so its two fallible sub-steps (name resolution, worktree
/// creation) share one error-formatting path back to the caller's
/// fall-through-to-local-path handling.
/// What: (1) resolves a collision-free tmux name via
/// `SessionManager::resolve_session_name`, using `params.name_hint`, the
/// detected repo name as the GitHub-project fallback (`cwd` is passed only as
/// the third-priority basename fallback — it is never actually reached here
/// since the repo name is always `Some`), and
/// `inproject::worktree_name_collides(base, candidate)` as the extra
/// collision predicate (so a name whose `.worktrees/<name>` dir or
/// `session/<name>` branch already exists is retried with the next serial,
/// not silently reused); (2) creates the worktree at that name via
/// `inproject::create_session_worktree`; (3) best-effort syncs the
/// operator's allowlisted untracked/secret files (`.env*` by default, #2196)
/// from `local_path` (the operator's live checkout) into the new worktree via
/// [`super::inproject::untracked_sync::sync_untracked_files`] — resolved
/// per-project-over-global-over-default via
/// `trusty_tools_config::resolve_untracked_sync(config, Some(repo))`, and
/// SKIPPED entirely (not even attempted) when resolution says `enabled ==
/// false`. Step 3 can never fail this function: sync failures are `warn!`-
/// logged inside `sync_untracked_files` itself and never propagate. Returns
/// `(worktree_path, reserved_name)` so the caller can create the tmux
/// session under the SAME name without re-deriving it.
/// Test: exercised transitively by the in-project spawn integration tests;
/// the sync step's own behaviour (matching, size cap, path-escape guard,
/// `.git/info/exclude` append) is unit-tested directly in
/// `inproject::untracked_sync::tests`.
pub(super) async fn reserve_inproject_worktree(
    state: &Arc<DaemonState>,
    session_id: &ManagedSessionId,
    params: &SpawnParams,
    local_path: &std::path::Path,
    base: &std::path::Path,
    repo: &str,
    config: &crate::core::trusty_tools_config::TrustyToolsConfig,
) -> Result<(std::path::PathBuf, String), String> {
    let mgr = state.session_manager().await;
    let reserved_name = mgr
        .resolve_session_name(
            params.name_hint.as_deref(),
            Some(repo),
            local_path,
            |candidate| super::inproject::worktree_name_collides(base, candidate),
        )
        .await
        .map_err(|e| format!("name resolution failed for session {session_id}: {e}"))?;

    // #8994: recorded in the worktree ledger; a ledger it cannot write refuses.
    let worktree =
        super::inproject::create_daemon_session_worktree(base, &reserved_name, session_id)
            .map_err(|e| format!("worktree creation failed for session {session_id}: {e}"))?;

    // #2196: best-effort sync of the operator's allowlisted untracked/secret
    // files (default `.env*`) from the live checkout into the fresh
    // worktree. Never fails the spawn — see the doc above.
    let resolved_sync =
        crate::core::trusty_tools_config::resolve_untracked_sync(config, Some(repo));
    if resolved_sync.enabled {
        super::inproject::untracked_sync::sync_untracked_files(
            local_path,
            &worktree,
            &resolved_sync.patterns,
        );
    }

    Ok((worktree, reserved_name))
}

/// Whether `s` names an EXISTING local directory usable as a session workspace
/// directly, i.e. without a git clone (#1433).
///
// #6000 / ADR-0055: the rule moved to `core::local_repo_url`, where it now sits
// beside the refusal every `session_new` entry point shares. Re-exported so the
// long-standing `daemon::managed_routes::is_local_workdir` path keeps working.
pub use crate::core::local_repo_url::is_local_workdir;

/// Write the task description to `TASK.md` in a workspace directory (both paths).
///
/// Why: the agent's initial brief must be available as a file in the workspace
/// so it can be read without interactive input (closes #1693). This helper is
/// shared by the in-project and launch-on-main spawn paths so the call sites
/// cannot diverge. Writing is non-fatal: a failed write is logged but never aborts the
/// spawn. Overwrite semantics are intentional — the caller's task always wins.
/// What: when `task` is non-empty, writes `task` to `<workspace>/TASK.md` and
/// logs a warning on I/O failure. When `task` is empty, does nothing (avoids
/// writing an empty file that would mislead the agent).
/// Test: `local_path_spawn_writes_task_md` in tests/local_spawn.rs.
pub fn write_task_md(workspace: &std::path::Path, task: &str, session_id: &ManagedSessionId) {
    if task.is_empty() {
        return;
    }
    let task_file = workspace.join("TASK.md");
    if let Err(e) = std::fs::write(&task_file, task) {
        tracing::warn!(
            session = %session_id,
            path = %task_file.display(),
            "failed to write TASK.md (local-path spawn): {e}"
        );
    }
}

/// Find an existing Active managed session for `source_id` whose tmux session
/// is still live, so [`spawn_managed_inproject`] can reconnect instead of
/// provisioning a duplicate worktree (#1707).
///
/// Why (issue #1931): extracted out of `spawn_managed_inproject` so the
/// reconnect PREDICATE — the exact rule the operator relies on to avoid
/// duplicate clones/worktrees for the same project — is unit-testable without
/// a live `DaemonState`, tmux, or git worktree. `find` (not the async
/// `SessionManager`/tmux calls themselves) is the only logic that can drift
/// and cause the "existing clone not detected" symptom, so this is the seam
/// worth pinning down with a hermetic regression test.
/// What: returns the first record in `records` whose `source_id` matches
/// `source_id` exactly, whose `state` is [`ManagedSessionState::Active`], and
/// whose `tmux_name` reports alive via `tmux.session_exists(...)`. `None` when
/// no record satisfies all three.
/// Test: `find_reusable_inproject_session_matches_active_live_session`,
/// `find_reusable_inproject_session_ignores_stopped_or_dead_or_other_project`.
fn find_reusable_inproject_session(
    records: &[SessionRecord],
    source_id: &str,
    tmux: &dyn crate::session_manager::ManagedTmuxDriver,
) -> Option<SessionRecord> {
    records
        .iter()
        .find(|r| {
            r.source_id.as_deref() == Some(source_id)
                && r.state == ManagedSessionState::Active
                && crate::session_manager::tmux_route::session_exists_on_own_server(tmux, r)
        })
        .cloned()
}

/// Decide whether an in-project spawn should RECONNECT to an existing live
/// session rather than provision a fresh worktree (#1707 + `force_new` opt-out).
///
/// Why (issue #2450): the reconnect decision is exactly what the `force_new`
/// opt-out gates — an explicit "launch new" surface (the `tm` picker's "launch
/// new session" choice) must be able to bypass it, otherwise its task is
/// injected into an unrelated live session for the same project. Keeping the
/// decision a pure function (the `force_new` short-circuit composed with
/// [`find_reusable_inproject_session`]) makes BOTH branches — skip-when-forced
/// AND still-reconnect-when-not-forced — unit-testable without a live
/// `DaemonState`, tmux, or git worktree.
/// What: returns `None` immediately when `force_new` is set (never reconnect);
/// otherwise delegates to [`find_reusable_inproject_session`] (the unchanged
/// #1707 predicate).
/// Test: `reconnect_candidate_none_when_force_new`,
/// `reconnect_candidate_reconnects_when_not_forced`.
fn reconnect_candidate(
    force_new: bool,
    records: &[SessionRecord],
    source_id: &str,
    tmux: &dyn crate::session_manager::ManagedTmuxDriver,
) -> Option<SessionRecord> {
    if force_new {
        return None;
    }
    find_reusable_inproject_session(records, source_id, tmux)
}

/// Spawn a managed session rooted at a per-session git worktree (#1706).
///
/// Why: the in-project spawn path gives every managed session its own isolated
/// branch worktree of a protected base clone, rather than operating directly on
/// the operator's working directory. This mirrors `spawn_managed_local` but uses
/// the `worktree` path as both the session workspace and cwd, records the
/// `source_id` (`owner/repo`) on the record so `tm` can reconnect to existing
/// sessions for the same project, and sets `workspace_owned = false` (the
/// worktree is inside the base clone dir, which the operator should manage; the
/// session does NOT own it for decommission purposes).
///
/// #1913: this path performs no clone step of its own — the worktree already
/// exists via `try_inproject_spawn` +
/// `reserve_inproject_worktree`), so it must call
/// [`crate::core::session_launch::prepare_session_with_repo_url`] itself.
/// Before this fix it never did, so every in-project session silently got no
/// statusline, no deployed agents/skills, no injected trusty-memory/
/// trusty-search MCP config, and no merged CLAUDE.md.
/// What: in order — (1) writes `TASK.md` into the worktree; (2) runs
/// [`prepare_inproject_session`] (best-effort: a prep failure is a warning,
/// never a failed spawn); (3) creates the tmux session rooted at the
/// worktree via `create_with_reserved_name` (issue #2032 — `reserved_name` was
/// already resolved by `reserve_inproject_worktree` and used to name the
/// worktree/branch, so this step reuses it verbatim instead of re-deriving);
/// (4) sets `source_id` via `set_source_id` when `source` has one (#8934: a
/// local-only repository has none); (5) runs the FRONT gate
/// (fail-open); (6) marks `Active`; (7) spawns the runtime. A spawn failure
/// marks the record errored (non-fatal).
/// Test: covered transitively by the in-project spawn integration tests;
/// `prepare_inproject_session_runs_the_prep_12077` in this module's `tests`
/// submodule exercises the new prep-call in isolation (hermetic — no daemon,
/// tmux, or git required).
pub(super) async fn spawn_managed_inproject(
    state: &std::sync::Arc<crate::daemon::state::DaemonState>,
    session_id: &crate::session_manager::ManagedSessionId,
    params: &SpawnParams,
    runtime: crate::runtime::RuntimeKind,
    worktree: std::path::PathBuf,
    source: SessionSource,
    reserved_name: String,
) -> Result<crate::session_manager::SessionRecord, String> {
    use crate::core::provisioning_stage::{ProvisioningStage, emit};
    use crate::session_manager::ManagedSessionState;

    // NOTE (#2450): the #1707 reconnect pre-flight that used to run here has
    // been hoisted into `spawn_managed_routed`, AHEAD of the worktree
    // reservation, so a reconnect no longer creates-then-prunes a worktree and
    // the `force_new` opt-out can skip it before any side effect. By the time
    // this function runs, the caller has already decided a fresh session is
    // wanted and reserved its worktree.

    info!(
        id = %session_id,
        worktree = %worktree.display(),
        source = ?source.source_id,
        "spawn_managed: in-project worktree spawn"
    );

    write_task_md(&worktree, &params.task, session_id);

    // `source.repo_url` is a canonical GitHub HTTPS URL, so the session-manager can
    // derive the project name (`tm-<repo>[-NN]`, issue #1955, formerly
    // `tmpm-<repo>-<8hex>` per #1789) for the tmux session name. Using a
    // synthetic HTTPS URL is safe: `parse_github_path`
    // normalises both SSH and HTTPS forms to the same `{ owner, repo }` pair, and
    // this URL is the real origin of the base clone (it was derived from the
    // operator's local `remote.origin.url`). The record stores it as `repo_url`
    // which gives `tm session ls` useful project context even for in-project
    // sessions that did not clone a fresh workspace. It also doubles as the
    // `repo_url` threaded into `prepare_inproject_session` below, for the same
    // trusty-memory palace-pinning reason the session's `repo_url` is threaded.
    // #8934: `None` for a local-only repository, which has no GitHub URL.

    // Prepare the session BEFORE spawning the runtime (#1913). See the
    // function-level doc for why this call is required here specifically (no
    // clone step wraps it, unlike the other two spawn paths).
    //
    // #1931: use `for_managed_workspace(&worktree)`, NOT `default()` — the
    // harness cwd for this session IS `worktree`, so deployed agents/skills
    // must land in `<worktree>/.claude/{agents,skills}` (where Claude Code's
    // project-skill discovery looks), not the real `$HOME/.claude`.
    let fw = crate::core::paths::FrameworkPaths::for_managed_workspace(&worktree);
    let repo_url = source.repo_url.as_deref();
    // #10025: the user tier `CLAUDE_CONFIG_DIR` names; the repair below reuses it.
    let host = RepairHost::for_state(state);
    prepare_inproject_session(&fw, session_id, &worktree, &worktree, repo_url, &host)?;

    // #1919: announce the tmux
    // stage right before the record (and its tmux session name) is created.
    emit(ProvisioningStage::CreatingTmuxSession);
    let mgr = state.session_manager().await;
    let record = mgr
        .create_with_reserved_name_sandboxed(
            *session_id,
            reserved_name,
            params.task.clone(),
            Some(worktree.clone()),
            Some(worktree.clone()),
            source.repo_url.clone(),
            None,
            runtime,
            params.ephemeral.unwrap_or(false),
            false, // workspace_owned: worktrees are inside the base clone; not auto-deletable
            params.claude_sandbox, // #12077 AC3: refused, never the default server
        )
        .await
        .map_err(|e| {
            warn!(id = %session_id, "spawn_managed (inproject): create failed: {e}");
            e.to_string()
        })?;
    // #12077: the request's sandbox opt-in rides on the record, for every resume;
    // a failed write refuses the spawn (fail closed).
    let record = mgr
        .set_claude_sandbox_noted(record, params.claude_sandbox)
        .await
        .map_err(|e| format!("TM_CLAUDE_SANDBOX=1 opt-in not stored, spawn refused: {e}"))?;

    // Record the source project identity so callers can reconnect later.
    if let Some(source_id) = &source.source_id
        && let Err(e) = mgr.set_source_id(session_id, source_id).await
    {
        warn!(id = %session_id, "spawn_managed (inproject): set_source_id failed: {e}");
    }

    // #3649: see `worktree_ownership::set_worktree_owner_best_effort`.
    mgr.set_worktree_owner_best_effort(session_id, *session_id)
        .await;

    // #3822: explicit spawn-time project registration — the one-shot boot
    // pass never sees a session created after the registry's first touch.
    let registered = state
        .project_registry()
        .await
        .register_from_session(&record)
        .await;
    // #14528: only a project this spawn newly registered gets a first index.
    if let Some(name) = registered
        && let Err(why) =
            crate::daemon::search_project_ensure::spawn_for_new_row(state.framework_root(), &name)
    {
        warn!(project = %name, "#14528: no search index was asked for: {why}");
    }

    // Front gate with the original repo_url so GitHub identity is parseable.
    if let Some(record) =
        front_gate_or_escalate(&mgr, &record, &params.repo_url, &params.task).await?
    {
        return Ok(record);
    }

    if let Err(e) = mgr
        .set_workspace(session_id, worktree.clone(), ManagedSessionState::Active)
        .await
    {
        warn!(id = %session_id, "spawn_managed (inproject): set_workspace failed: {e}");
    }

    // Deployment-completeness check (#2158, made non-blocking by #2172): a
    // false positive must never withhold the runtime launch. Reuses the `fw`
    // already resolved above for `prepare_inproject_session`, and its `host`.
    let url = record.repo_url.as_deref();
    if let Err(reason) = ensure_deployment_complete(&fw, &worktree, url, session_id, host) {
        warn!(id = %session_id, "spawn_managed (inproject): deployment incomplete after auto-repair (non-blocking, launch proceeds): {reason}");
    }

    // Workstream-activity label ensure (issue #3726): idempotent, best-effort,
    // detached — see `session_launch::spawn_workstream_label_ensure`.
    crate::core::session_launch::spawn_workstream_label_ensure(
        record.repo_url.clone(),
        worktree.clone(),
        record.tmux_name.clone(),
    );

    emit(ProvisioningStage::LaunchingRuntime);
    let tmux_arc = mgr.tmux_driver_for(&record).map_err(|e| e.to_string())?; // See #10101
    // #8233: the post-send launch check below needs the driver after the adapter
    // has taken ownership of its Arc.
    let tmux_driver = tmux_arc.clone();
    // #12077: the record carries the sandbox opt-in.
    // #13775: a micro launch's version probe runs off the async worker.
    let adapter = build_launch_adapter(&record, tmux_arc, state.framework_root()).await;
    let gh_env = resolve_gh_env(state, &worktree).await;
    if let Err(e) = adapter.spawn(
        &record.tmux_name,
        &worktree,
        &params.task,
        &record.id.to_string(),
        &gh_env,
    ) {
        warn!(
            id = %record.id,
            name = %record.tmux_name,
            "spawn_managed (inproject): runtime adapter spawn failed: {e}"
        );
        let _ = mgr
            .mark_errored(&record.id, &format!("spawn failed: {e}"))
            .await;
    } else {
        // #8233: `spawn` returning Ok means tmux took the keystrokes, not that
        // `claude` started — the launch-spec shim can still fail after this.
        super::launch_verify::record_spawn_outcome(&mgr, tmux_driver.as_ref(), &record).await;
    }

    emit(ProvisioningStage::Complete);
    Ok(mgr.get(&record.id).await.unwrap_or(record))
}

/// Run the intent-conformance FRONT gate for a freshly-created session record.
///
/// Why: factored out of [`spawn_managed`] so the gate's escalate-vs-proceed
/// decision (and the #1269 degraded operator-confirm branch) is a single, named,
/// testable step rather than inlined in the spawn ritual (spec §5.1, #1360). It
/// keeps `spawn_managed` linear and under the 500-SLOC production cap.
/// What: derives owner/repo from the repo URL, builds the production
/// [`IsrConformanceGate`] rooted at the provisioned workspace, composes the
/// conformance disposition with the pre-work autonomy disposition (stricter-wins,
/// via [`run_front_gate`]), and —
/// - on **auto-accept** → returns `Ok(None)`; the caller proceeds to spawn;
/// - on **escalate** → writes `pending_decision`/`proposed_default` (so the
///   escalation surfaces through `…/activity`, MCP `session_status`, the
///   supervisor, and the `tm` CLI), withholds the spawn, logs the divergence,
///   and returns `Ok(Some(record))` so the caller returns early WITHOUT spawning.
///
/// #1269 degradation: until the headless auto-spawn approval path lands
/// ([`HeadlessApproval::current`] returns `OperatorConfirm`), an escalation
/// degrades to the operator-confirm path — the pending decision is recorded and a
/// human resolves it via `POST …/answer` (which then unblocks the spawn). The
/// gate itself always functions; only the *resolution channel* is degraded.
///
/// Fail-open: the gate never `Err`s on its own resolution failures (it returns an
/// `AutoAccept`); this function only returns `Err` if persisting the escalation
/// fails — in which case the caller surfaces the store error rather than silently
/// spawning.
/// Test: `front_gate_escalation_sets_pending_decision` /
/// `front_gate_clean_match_spawns` in tests/session_manager_mvp.rs, plus the unit
/// matrix in `managed_routes::front_gate::tests`.
pub(super) async fn front_gate_or_escalate(
    mgr: &Arc<crate::session_manager::SessionManager>,
    record: &SessionRecord,
    repo_url: &str,
    task: &str,
) -> Result<Option<SessionRecord>, String> {
    use super::front_gate::{
        HeadlessApproval, IsrConformanceGate, prework_autonomy_disposition, run_front_gate,
    };

    let (owner, repo) = match trusty_common::github_path::parse_github_path(repo_url) {
        Some(gh) => (gh.owner, gh.repo),
        // No GitHub identity → no ticket backend to resolve against; fail-open.
        None => return Ok(None),
    };

    let repo_root = record
        .workspace_path
        .clone()
        .unwrap_or_else(|| record.cwd.clone());
    let gate = IsrConformanceGate::new(repo_root);
    let autonomy = prework_autonomy_disposition(task);
    let approval = HeadlessApproval::current();

    let outcome = run_front_gate(&gate, &owner, &repo, task, autonomy, approval).await;

    if outcome.may_spawn() {
        return Ok(None);
    }

    let reason = outcome
        .escalation_reason()
        .unwrap_or_else(|| "conformance escalation".to_string());
    warn!(
        id = %record.id,
        approval = ?outcome.approval,
        "spawn_managed: FRONT gate escalated; withholding spawn: {reason}"
    );
    mgr.set_pending_decision(&record.id, &reason, outcome.proposed_default.as_deref())
        .await
        .map_err(|e| {
            warn!(id = %record.id, "spawn_managed: set_pending_decision failed: {e}");
            e.to_string()
        })?;

    // Return the updated record (now carrying the pending decision), withholding
    // the spawn. The session stays in `Provisioning` until a human answers.
    Ok(Some(
        mgr.get(&record.id).await.unwrap_or_else(|_| record.clone()),
    ))
}

/// Resume a stopped session and re-spawn its runtime, shared across transports.
///
/// Why: the HTTP resume handler and the MCP `session_resume` tool must both
/// resume the record AND re-spawn the runtime so the session is actually live;
/// centralising avoids the MCP path silently resuming without re-spawning.
/// What: takes the #8233 in-flight claim for the WHOLE route (see the body),
/// then calls `SessionManager::resume_inner` (which performs the existence +
/// state check in a SINGLE round-trip — no pre-flight `get`, so
/// no TOCTOU window) and maps its typed [`ManagedError`](crate::session_manager::ManagedError) into a typed
/// [`ResumeManagedError`] (`NotFound`/`InvalidState`/`AlreadyResuming`/`Other`).
/// #8233 r7 correction: this route is now the ONLY production path that
/// resumes a managed session, so `SessionManager::resume` — the crate's public
/// claiming one-shot, which takes the claim and releases it the moment the
/// record transition returns — has no production caller left. It is kept as
/// public API and as the seam the manager-level resume tests drive; deleting it
/// would rewrite ten test modules to open-code the three calls it composes,
/// which buys nothing this issue is about. The claim
/// SPAN is what differs: this route holds it past the transition, through the
/// prompt refresh, the spawn and the post-send check. It then re-spawns
/// the SAME runtime backend in the fresh tmux session (no re-clone) and returns
/// the final record.
///
/// #12077: the #1913 resume `statusLine` self-heal is retired; the resumed
/// launch's `--settings` body carries tm's `statusLine`, and the resume writes
/// it into no file. The broader prep pipeline is only PARTLY skipped here —
/// see the next paragraph.
///
/// #4873 correction. This comment used to claim that "agent/skill redeploy,
/// CLAUDE.md merge, MCP injection" were all intentionally NOT re-run on
/// resume. Two thirds of that was false, and it misled a defect report into
/// blaming this function for stale skills. `resume_managed` calls no
/// `prepare_session*` itself, true — but it calls `adapter.spawn_resume`, and
/// `ClaudeCodeAdapter::spawn_resume` calls
/// `runtime::claude_code::prepare_managed_config`, which runs the agent
/// redeploy AND the skill redeploy (via
/// [`crate::core::managed_config::ensure_managed_config_dir`]) and re-runs
/// every MCP injector. Agents, skills, and MCP entries therefore DO refresh on
/// every resume, satisfying the deploy-on-every-run ruling.
///
/// What is genuinely not re-run is the per-WORKSPACE half of `prepare_session`
/// — the `CLAUDE.md` merge and the project-tier `.claude/` payload — because
/// those steps are not all confirmed safe to repeat against an already-running
/// workspace. `ensure_deployment_complete` below still repairs that tier when
/// it is MISSING files, just not when it is merely stale.
///
/// #2647 worktree/upstream sync: before the statusline self-heal, every
/// resume also calls
/// `crate::core::session_launch::sync_worktree_with_upstream` (fetch +
/// fast-forward-only merge — never resets the branch, never touches
/// uncommitted changes) and
/// `crate::core::session_launch::self_heal_claude_md` (strips legacy #2170
/// delegation-directive pollution from `CLAUDE.md`, including when it is an
/// uncommitted diff the fast-forward alone cannot touch). Both are
/// best-effort and never block the resume — a long-lived session worktree
/// that was previously frozen at its creation commit now catches up to
/// `origin/main` on every resume instead of silently drifting forever.
/// Test: `the_claim_is_still_held_when_the_route_types_into_the_pane` pins the
/// claim's SPAN — that it is still held at the first driver call made after the
/// record reads `Active` on disk, which is the whole of this issue's P0;
/// `a_second_operator_resume_is_refused_while_one_is_in_flight` covers
/// the route's own refusal, and
/// `a_supervisor_tick_does_nothing_to_a_session_being_resumed` /
/// `the_reaper_leaves_a_session_whose_resume_is_in_flight_alone` cover the two
/// consequences of the #8233 claim's span; the HTTP `resume_managed_session` tests and the MCP
/// `session_resume_unknown_id_errors` test cover the route;
/// `resume_managed_writes_no_status_line_12077` in
/// `tests/session_manager_mvp.rs` covers the retired self-heal (#12077);
/// `core::session_launch::worktree_sync`'s own unit tests cover the sync/
/// self-heal primitives; `an_operator_resume_reactivates_the_bound_decommissioned_project`,
/// `an_operator_resume_leaves_an_unbound_decommissioned_project_decommissioned`
/// `a_failed_reactivation_on_operator_resume_is_the_route_error` and
/// `a_failed_launch_on_operator_resume_leaves_the_project_decommissioned`
/// cover the #11983 reactivation.
pub async fn resume_managed(
    state: &Arc<DaemonState>,
    id: &ManagedSessionId,
) -> Result<SessionRecord, ResumeManagedError> {
    let mgr = state.session_manager().await;
    // #8233 item 4: the claim spans THIS WHOLE FUNCTION, not just the record
    // transition. `SessionManager::resume` released it the moment it returned,
    // leaving the self-heal, the prompt refresh, the pane handshake, the spawn
    // and the post-send check to run unclaimed over a record already written
    // `Active` with a bare shell behind it — which the reaper stopped and the
    // next supervisor tick launched a second time. Dropped on every exit path,
    // including each `?` below and a cancelled request future.
    let _in_flight = mgr.begin_resume(id).map_err(ResumeManagedError::from)?;
    let record = mgr
        .resume_inner(id)
        .await
        .map_err(ResumeManagedError::from)?;
    mgr.note_operator_resume(id).await;
    // #10989 F3: undo a decommission park before the launch. #14528: the index
    // is opened without a reindex; only an unread project registry is this
    // resume's error, once the runtime is up, as on the spawn path.
    let registry = state.project_registry().await;
    let restored = mgr.restore_parked_index(&registry, &record).await;

    let workspace = record
        .workspace_path
        .clone()
        .unwrap_or_else(|| record.cwd.clone());

    // Worktree/upstream sync + legacy CLAUDE.md self-heal (#2647): fast-forward
    // -only, best-effort, never blocks the resume — see
    // `core::session_launch::resume_self_heal` for the full safety contract
    // (never resets the branch, never touches uncommitted changes). This is
    // the resume-time counterpart to `GitBackend::fetch_and_reset`
    // for the shared base checkout, closing the gap that let a session
    // worktree silently drift from `origin/main` forever.
    crate::core::session_launch::resume_self_heal(&workspace, &record.id.to_string()).await;

    // #12077: the #1913 statusLine self-heal is retired; the resumed launch's
    // `--settings` body carries tm's `statusLine`, so no file is written.

    // Deployment-completeness check (#2158, made non-blocking by #2172): a
    // false positive must never withhold the runtime launch.
    // `ensure_deployment_complete` itself no-ops for an unresolved (`/unknown`)
    // workspace — an adopted session with no known cwd is handled separately by
    // the reconcile-on-boot fix, not here.
    // #8233: the root THIS daemon runs on, never `$HOME` — `for_managed_workspace`
    // resolves the base through `default()`, so the deployment repair below wrote
    // its agent and skill manifests into the operator's own
    // `~/.trusty-tools/trusty-mpm/claude-config/` on every test run of this route.
    let fw_root = state.framework_root();
    let fw = crate::core::paths::FrameworkPaths::for_managed_project(fw_root, &workspace);
    let host = RepairHost::for_state(state);
    let url = record.repo_url.as_deref();
    if let Err(reason) = ensure_deployment_complete(&fw, &workspace, url, &record.id, host) {
        warn!(id = %record.id, "resume_managed: deployment incomplete after auto-repair (non-blocking, launch proceeds): {reason}");
    }

    // #4752: the resume path never runs `prepare_session*`, so the compiled PM
    // prompt is refreshed here — fatal, exactly as on the start path; #4832
    // scopes it to this session's id. See `session_prep`'s own doc.
    // #8233 r7: the root-taking seam, anchored to the root THIS daemon runs on
    // (`~/.trusty-mpm` in production, a tempdir under test) rather than
    // re-deriving `FrameworkPaths::default()`. Production behaviour is
    // unchanged — `DaemonState::new` sets exactly that root — and a test that
    // drives this route no longer writes a usage fold into the operator's own
    // home, which is what kept `resume_managed` untestable past this line.
    if let Err(msg) =
        super::session_prep::refresh_resume_compiled_prompt_in(fw_root, &workspace, &record.id)
    {
        warn!(id = %record.id, "resume_managed: refusing to resume: {msg}");
        let _ = mgr.mark_errored(&record.id, &msg).await;
        return Err(ResumeManagedError::Other(msg));
    }

    // #6766: the post-send launch check below takes its own driver handle.
    // #12077: the record carries the sandbox opt-in.
    // #13775: a micro launch's version probe runs off the async worker.
    let adapter = build_launch_adapter(
        &record,
        mgr.tmux_driver_for(&record)
            .map_err(|e| ResumeManagedError::Other(e.to_string()))?,
        fw_root,
    )
    .await;
    // #1744: prefer --resume <id> when a claude_session_id was captured at
    // SessionStart; launch fresh when the id is absent or stale (#6765 — no
    // --continue fallback). ClaudeCodeAdapter overrides spawn_resume
    // to implement this; TcodeAdapter's default delegates to plain spawn.
    // Sibling-window hijack fix (follow-up to #2456): pass the record's OWN
    // `record.pane_id` through so the adapter targets that SPECIFIC pane
    // instead of a session-scoped target that tmux could resolve to an
    // unrelated active sibling pane. #9101: the helper proves the pane is
    // the record's on the live server again, since the self-heal above ran.
    let gh_env = resolve_gh_env(state, &workspace).await;
    // #14511: a relaunch that cannot resume says so on the record.
    let claude_id = record.claude_session_id.as_deref();
    mgr.note_relaunch(&record, fw_root, &workspace, claude_id)
        .await;
    let granted = state.grant_resume_of(&record); // #8983: before the launch line
    if let Err(e) = super::auto_relaunch::spawn_resume_into_owned_pane(
        &mgr,
        adapter.as_ref(),
        &record,
        &workspace,
        &gh_env,
    ) {
        warn!(
            id = %record.id,
            name = %record.tmux_name,
            runtime = %record.runtime.as_str(),
            "resume_managed: runtime adapter spawn_resume failed: {e}"
        );
        state.revoke_resume_grant(granted); // #8983: no claude was launched
        // #8233 review round 2 (finding 7): this arm marked the record errored
        // and then fell through to `Ok(record)`, so the caller saw a successful
        // resume and had to notice the state itself. `guided_resume` did not,
        // and printed "restarted but runtime failed to start" from a later read.
        let msg = format!("resume spawn failed: {e}");
        let _ = mgr.mark_errored(&record.id, &msg).await;
        return Err(ResumeManagedError::Other(msg));
    } else if let Some(msg) = super::launch_verify::record_resume_outcome(
        // #6766: `spawn_resume` returning Ok means tmux accepted the keystrokes,
        // not that `claude` started. A launch-time refusal leaves the pane at a
        // bare shell, and this arm used to log a resume that never happened.
        &mgr,
        &*mgr
            .tmux_driver_for(&record)
            .map_err(|e| ResumeManagedError::Other(e.to_string()))?,
        &record,
        &workspace,
    )
    .await
    {
        // #8233 finding 7: same rule — the record is errored, so the resume is
        // an error.
        return Err(ResumeManagedError::Other(msg));
    }
    // #11983: reactivate only once every launch gate passed, as spawn does, so
    // a failed launch leaves the project decommissioned; ahead of the unpark.
    reactivate_project(&registry, &record)
        .await
        .map_err(ResumeManagedError::Other)?;
    restored.map_err(ResumeManagedError::Other)?;

    Ok(mgr.get(id).await.unwrap_or(record))
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
