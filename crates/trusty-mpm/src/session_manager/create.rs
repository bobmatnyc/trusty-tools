//! Session creation: derive/accept a tmux name, create the host, persist the
//! record (issue #2032; extracted from `manager.rs` to keep it under its
//! 500-SLOC production cap — same pattern as `reactivate.rs`/`hook_sync.rs`).
//!
//! Why: issue #2032 needs a THIRD create path — alongside the existing
//! derive-the-name [`SessionManager::create`]/[`SessionManager::create_with_id`]
//! — for the in-project spawn routing layer, which must resolve the semantic
//! tmux name BEFORE the per-session git worktree exists (the worktree is now
//! named after the tmux name, not the raw session UUID) and therefore cannot
//! let `create_with_id` re-derive a (possibly different) name afterwards.
//! [`SessionManager::create_with_reserved_name_sandboxed`] accepts that pre-reserved
//! name directly. All three converge on one private tail,
//! [`SessionManager::create_with_resolved_name`], so the
//! tmux-guard/correlation/persist dance is written exactly once.
//! What: `create_with_id` (derives via [`super::naming`]'s
//! `resolve_session_name`, then delegates), `create_with_reserved_name`
//! (skips derivation, trusts the caller), `create_with_resolved_name` (shared
//! tail: create tmux session, arm the orphan-reaping guard, build and persist
//! the [`SessionRecord`]).
//! Test: `manager_create_record`, `manager_create_persists_runtime`,
//! `manager_create_persists_ephemeral_flag` in `tests.rs`; the in-project
//! spawn integration tests exercise `create_with_reserved_name` transitively.

use std::path::PathBuf;

use chrono::Utc;
use tracing::{info, warn};

use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord};

/// How many names [`SessionManager::create_with_resolved_name`] may have tmux
/// refuse before it gives up (#3707).
///
/// Why: each refusal proves another creator won that exact name in the last
/// few instructions. A handful of retries absorbs the burst of concurrent
/// creates this window is made of; an unbounded loop would turn a genuinely
/// wedged server into a spin, and `resolve_session_name`'s own allocator
/// already bounds its attempts the same way.
const MAX_CREATE_ATTEMPTS: usize = 4;

impl SessionManager {
    /// Create a new managed session with a caller-supplied session id.
    ///
    /// Why: the `spawn_session` handler must provision the workspace BEFORE
    /// creating the tmux session so that the tmux pane is rooted in the
    /// provisioned directory (not `$HOME`). Provisioning requires the session id
    /// upfront (it is embedded in the workspace path). This method lets the
    /// handler pre-generate the id, provision, and then call here with `cwd =
    /// Some(workspace_path)` so `tmux new-session -c <workspace>` is issued.
    /// What: identical to [`SessionManager::create`] except the id and runtime
    /// backend are supplied by the caller. Derives the tmux name (issue #1955
    /// priority: `name_hint` > GitHub-parseable `repo_url` > `cwd` basename)
    /// via [`SessionManager::resolve_session_name`] (`naming.rs`, shared
    /// verbatim with the in-project spawn path's pre-worktree name
    /// reservation — see [`Self::create_with_reserved_name_sandboxed`]), then delegates
    /// to [`Self::create_with_resolved_name`] for the actual tmux-create +
    /// persist steps. The `ephemeral` flag (#1508) tags test/throwaway
    /// sessions so the bulk-teardown and age-based reap paths may
    /// decommission them automatically; real callers pass `false`, and a
    /// `tcode-micro` record is ephemeral whatever they pass (#13775). The
    /// `owned` flag (#1511) must be `true` ONLY when the SM provisioned the
    /// workspace via git clone; local-path spawn, adopt, and reconcile all
    /// pass `false` (safe default — never delete).
    /// Test: `spawn_session_tmux_cwd_is_workspace` in session_manager/tests.rs;
    /// `handler_spawn_creates_tmux_at_workspace_cwd` in session_manager_mvp.rs;
    /// `manager_create_persists_runtime` in session_manager/tests.rs;
    /// `manager_create_persists_ephemeral_flag` in session_manager/tests.rs;
    /// `a_micro_record_is_ephemeral_by_default`,
    /// `an_on_main_micro_record_is_reaped_beside_an_active_pm_on_a_dirty_checkout` (#13775).
    #[allow(clippy::too_many_arguments)]
    pub async fn create_with_id(
        &self,
        id: ManagedSessionId,
        task: String,
        cwd: Option<PathBuf>,
        name_hint: Option<String>,
        workspace_path: Option<PathBuf>,
        repo_url: Option<String>,
        branch: Option<String>,
        runtime: crate::runtime::RuntimeKind,
        ephemeral: bool,
        owned: bool,
    ) -> Result<SessionRecord, ManagedError> {
        // #3886: the #3823 server-up guard this flow used to issue here now
        // lives inside `resolve_session_name` (below), adjacent to the
        // `list-sessions` probe it protects, so the in-project launch routes
        // that bypass this function inherit it too. Nothing between here and
        // that call touches tmux, so the guarantee is unchanged.

        // Never run (and therefore never recursively watch/scan) a managed
        // session in `$HOME` or a TCC-protected folder — that triggers a cascade
        // of macOS "trusty-mpm would like to access …" folder prompts (#2758).
        // A missing or unsafe cwd resolves to a neutral scratch dir, never $HOME.
        let cwd = crate::core::protected_dirs::safe_session_cwd(cwd);
        let github_project = repo_url
            .as_deref()
            .and_then(trusty_common::github_path::parse_github_path)
            .map(|gh| gh.repo);
        let tmux_name = self
            .resolve_session_name(
                name_hint.as_deref(),
                github_project.as_deref(),
                &cwd,
                |_| false,
            )
            .await?;
        self.create_with_resolved_name(
            id,
            tmux_name,
            task,
            cwd,
            workspace_path,
            repo_url,
            branch,
            runtime,
            ephemeral,
            owned,
            false,
        )
        .await
    }

    /// Create a new managed session using a PRE-RESOLVED, pre-reserved tmux
    /// session name (issue #2032).
    ///
    /// Why: the in-project spawn path (`daemon::managed_routes::inproject`)
    /// must name the per-session git worktree/branch after the SEMANTIC tmux
    /// name rather than the raw session UUID, and the worktree has to exist
    /// BEFORE the tmux session does. That forces name resolution to happen
    /// earlier than [`Self::create_with_id`] normally would derive it (via
    /// [`SessionManager::resolve_session_name`], with the worktree-dir/branch
    /// check folded in as an extra collision predicate). This method accepts
    /// that already-reserved name directly instead of re-deriving it, so a
    /// single session is never named twice.
    /// What: identical to [`Self::create_with_id`] except `reserved_name` is
    /// used verbatim as the tmux session name — no `name_hint`/`repo_url`/`cwd`
    /// derivation runs here at all.
    /// Test: exercised transitively by the in-project spawn integration tests;
    /// `create_with_reserved_name_suffixes_stale_reservation` in
    /// `super::naming_tests` (the #3692 stale-reservation safety net).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_with_reserved_name(
        &self,
        id: ManagedSessionId,
        reserved_name: String,
        task: String,
        cwd: Option<PathBuf>,
        workspace_path: Option<PathBuf>,
        repo_url: Option<String>,
        branch: Option<String>,
        runtime: crate::runtime::RuntimeKind,
        ephemeral: bool,
        owned: bool,
    ) -> Result<SessionRecord, ManagedError> {
        self.create_with_reserved_name_sandboxed(
            id,
            reserved_name,
            task,
            cwd,
            workspace_path,
            repo_url,
            branch,
            runtime,
            ephemeral,
            owned,
            false,
        )
        .await
    }

    /// [`Self::create_with_reserved_name`] for a launch whose sandbox opt-in
    /// is `claude_sandbox`; an opted-in launch never falls back to the default
    /// tmux server (#12077 AC3, [`super::launch_server::launch_target`]).
    /// Test: `a_spawn_opted_in_off_a_reachable_workspace_server_creates_nothing_12077`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_with_reserved_name_sandboxed(
        &self,
        id: ManagedSessionId,
        reserved_name: String,
        task: String,
        cwd: Option<PathBuf>,
        workspace_path: Option<PathBuf>,
        repo_url: Option<String>,
        branch: Option<String>,
        runtime: crate::runtime::RuntimeKind,
        ephemeral: bool,
        owned: bool,
        claude_sandbox: bool,
    ) -> Result<SessionRecord, ManagedError> {
        // #3823: same server-up guarantee as `create_with_id` — this path's
        // first tmux call is `create_with_resolved_name`'s
        // `dedupe_session_name`, which also issues a raw `list-sessions`.
        // Same accepted redundant-but-idempotent round-trip note as
        // `create_with_id`'s call above: a no-op `tmux start-server` when
        // the server is already up, still cheaper than risking the FIRST
        // tmux call racing an absent socket.
        self.tmux.ensure_server_up()?;

        // Never run (and therefore never recursively watch/scan) a managed
        // session in `$HOME` or a TCC-protected folder — that triggers a cascade
        // of macOS "trusty-mpm would like to access …" folder prompts (#2758).
        // A missing or unsafe cwd resolves to a neutral scratch dir, never $HOME.
        let cwd = crate::core::protected_dirs::safe_session_cwd(cwd);
        self.create_with_resolved_name(
            id,
            reserved_name,
            task,
            cwd,
            workspace_path,
            repo_url,
            branch,
            runtime,
            ephemeral,
            owned,
            claude_sandbox,
        )
        .await
    }

    /// Shared tail of [`Self::create_with_id`] / [`Self::create_with_reserved_name`]:
    /// create the tmux host at an ALREADY-RESOLVED name and persist the record.
    ///
    /// Why: extracting this (#2032) means the name-derivation callers and the
    /// pre-reserved-name caller share one create+persist implementation instead
    /// of two near-duplicate copies of the tmux-guard/correlation/upsert dance.
    /// What: re-checks the resolved name for collision immediately before the
    /// tmux create — auto-suffixing via
    /// [`SessionManager::dedupe_session_name`], never rejecting (#3692) — then
    /// creates the tmux session at `cwd` via the driver, arms a
    /// [`super::session_guard::TmuxSessionGuard`] so a failed persist reaps the
    /// orphaned session (#1452/#1453), builds the [`SessionRecord`] in state
    /// `Provisioning`, and persists it. The dedupe is the create path's FINAL
    /// safety net: `resolve_session_name`'s snapshot and this tmux create are
    /// separated by real work (clone/worktree provisioning — the documented
    /// TOCTOU window), and `create_with_reserved_name` trusts a name reserved
    /// even earlier; re-checking here narrows that window to a few
    /// instructions.
    /// #3707 closes what that dedupe alone could not. The create runs through
    /// [`super::driver::ManagedTmuxDriver::create_session_exclusive`], whose
    /// `new-session` carries no `-A`, so a creator that loses the name gets a
    /// refusal rather than an attach to the winner's pane — the failure mode
    /// was two persisted records driving one terminal, with no error anywhere.
    /// The refusal is retried [`MAX_CREATE_ATTEMPTS`] times, each attempt
    /// re-deduping with every name already refused folded in, so a name the
    /// stale snapshot keeps proposing cannot spin. The
    /// [`super::session_guard::TmuxSessionGuard`] is armed only after a create
    /// that actually created something, so a loser can never reap the winner's
    /// session — the hazard that made a post-create re-verify unworkable.
    /// Test: `two_creators_of_one_name_never_share_a_pane`,
    /// `create_gives_up_after_repeated_name_refusals`,
    /// `create_with_reserved_name_suffixes_stale_reservation` in
    /// `super::naming_tests`; covered transitively by every
    /// `create_with_id`/`create_with_reserved_name` test.
    #[allow(clippy::too_many_arguments)]
    async fn create_with_resolved_name(
        &self,
        id: ManagedSessionId,
        tmux_name: String,
        task: String,
        cwd: PathBuf,
        workspace_path: Option<PathBuf>,
        repo_url: Option<String>,
        branch: Option<String>,
        runtime: crate::runtime::RuntimeKind,
        ephemeral: bool,
        owned: bool,
        claude_sandbox: bool,
    ) -> Result<SessionRecord, ManagedError> {
        // #3692 final safety net: the name was resolved/reserved some time ago
        // (clone + worktree provisioning may have run in between) — re-check
        // and auto-suffix at the last moment before the tmux session springs
        // into existence, so a reservation gone stale never yields a second
        // live session under an already-taken name.
        let resolved_name = tmux_name;
        let workdir = cwd.to_string_lossy().to_string();
        // #10101: under `TM_WORKSPACE_TMUX=1` a fresh PM gets its workspace's
        // own tmux server, started first; its socket is what the record
        // stores. `None` is the default server, the default since the owner
        // ruling of 2026-11-18.
        // #12077 AC3: an opted-in launch is refused here, never put on the default server.
        let launch = super::launch_server::launch_target(self.tmux.as_ref(), &cwd, claude_sandbox)?;
        let host: std::sync::Arc<dyn super::ManagedTmuxDriver> = match &launch {
            Some((driver, _)) => {
                driver.ensure_server_up()?;
                std::sync::Arc::clone(driver)
            }
            None => std::sync::Arc::clone(&self.tmux),
        };
        let tmux_socket = launch.map(|(_, socket)| socket);
        // #3707: names tmux refused on an earlier attempt, remembered across
        // the loop so a stale snapshot cannot keep proposing one of them.
        let mut refused: std::collections::HashSet<String> = std::collections::HashSet::new();
        let tmux_name = loop {
            let candidate = self
                .dedupe_session_name(&resolved_name, None, &refused)
                .await?;
            if candidate != resolved_name {
                warn!(
                    id = %id,
                    requested = %resolved_name,
                    actual = %candidate,
                    "resolved/reserved session name went stale before the tmux create; auto-suffixed (#3692)"
                );
            }
            // #3707: no `-A`, so a lost race refuses instead of attaching this
            // record to somebody else's pane.
            match host.create_session_exclusive(&candidate, &workdir) {
                Ok(()) => break candidate,
                Err(ManagedError::NameCollision(why))
                    if refused.len() + 1 < MAX_CREATE_ATTEMPTS =>
                {
                    warn!(
                        id = %id,
                        name = %candidate,
                        "tmux refused the session name to a concurrent creator; retrying under a \
                         fresh name (#3707): {why}"
                    );
                    refused.insert(candidate);
                }
                Err(ManagedError::NameCollision(why)) => {
                    return Err(ManagedError::NameCollision(format!(
                        "could not claim a tmux session name for `{resolved_name}` in \
                         {MAX_CREATE_ATTEMPTS} attempts (sustained concurrent creates): {why}"
                    )));
                }
                Err(e) => return Err(ManagedError::TmuxUnavailable(e.to_string())),
            }
        };

        // Capture the freshly-created pane's stable tmux `pane_id` (#2453
        // review finding 1, round 2) — best-effort; `None` when the driver
        // does not support it (fake drivers in tests) or the call fails.
        // This is the ONLY signal the bare-`tm` in-pane relaunch's
        // nested-session guard can trust to confirm pane-level identity; a
        // session-scoped env var is inherited by sibling panes/windows and
        // therefore insufficient (see `SessionRecord::pane_id`'s doc).
        // #9004: with the server it was read on, or the record never owns it.
        let (pane_id, tmux_server, tmux_session_id) =
            super::pane_identity::capture(host.as_ref(), &tmux_name);

        // OWN the freshly-created tmux session immediately (#1453). From here
        // until the record is durably persisted, this guard is the session's
        // sole owner: any early return (e.g. a failing `store.upsert`) drops the
        // guard and reaps the otherwise-orphaned tmux session. Ownership is
        // transferred to the persistent store via `disarm` only AFTER upsert
        // succeeds — closing the window that let 159 orphans accumulate (#1452).
        let mut tmux_guard =
            super::session_guard::TmuxSessionGuard::new(tmux_name.clone(), host.clone());

        // Seed the session↔artifact correlation from what we know at creation
        // time (worktree path + branch). PR / issue ids accrue later as the
        // driver pushes work and opens a PR.
        let mut correlation = crate::driver::SessionCorrelation::new();
        if let Some(ref ws) = workspace_path {
            correlation = correlation.with_worktree(ws.clone());
        }
        if let Some(ref b) = branch {
            correlation = correlation.with_branch(b.clone());
        }

        let record = SessionRecord {
            context_usage: None,
            parent_session_id: None,
            tmux_session_id,
            id,
            tmux_name: tmux_name.clone(),
            cwd,
            task,
            state: ManagedSessionState::Provisioning,
            created_at: Utc::now(),
            last_activity_at: None,
            workspace_path,
            repo_url,
            branch,
            pending_decision: None,
            proposed_default: None,
            pending_decision_id: None,
            last_answer: None,
            blocked_prompt: None,
            correlation,
            runtime,
            // #13775: a micro run is one-shot, so its record is always
            // ephemeral and the 24 h reap tears it down; `false` cannot opt out.
            ephemeral: ephemeral || runtime == crate::runtime::RuntimeKind::TcodeMicro,
            // Ownership is set atomically at creation: `true` ONLY when the SM
            // provisioned the workspace via git clone; local-path spawn (#1502),
            // adopt (#1433), and reconcile all pass `false` (safe default —
            // prefer NOT deleting over accidental deletion).
            workspace_owned: owned,
            // source_id is set post-creation by the in-project spawn path
            // (via SessionManager::set_source_id); this constructor never
            // knows the source project — it is set by the caller.
            source_id: None,
            conversation: Default::default(),
            claude_session_id: None,
            scrollback_path: None,
            last_cwd: None,
            deliverable_id: None,
            pane_id,
            tmux_server,
            tmux_socket,
            injection_status: Default::default(),
            // #3649: owner-unknown by default. The two real provisioning call
            // sites (`spawn_managed_inproject`, `spawn_managed_on_main` in
            // `daemon::managed_routes::lifecycle`) call
            // `SessionManager::set_worktree_owner` immediately after this
            // constructor returns, mirroring the existing `set_workspace_owned`
            // post-creation-setter precedent rather than threading yet another
            // parameter through every `create_with_id`/`create_with_reserved_name`
            // call site.
            worktree_owner: None,
            terminal_at: None,
            stop_cause: None,
            kind: super::SessionKind::Ordinary,
            claude_sandbox: false,
            sandbox_not_enforcing: None,
        };

        // Persist the record. On failure the freshly-created tmux session has
        // NO registry owner — the armed `tmux_guard` above reaps it on the early
        // return below, preventing the orphan (#1457). The reap itself happens
        // silently in the guard's `Drop`; log here first so the rollback is
        // visible in the daemon's stderr logs alongside the other lifecycle
        // events (never stdout — that carries MCP JSON-RPC framing).
        if let Err(e) = self.store.write().await.upsert(record.clone()).await {
            warn!(
                id = %id,
                name = %tmux_name,
                "registry upsert failed; rolling back (reaping) the orphaned tmux session: {e}"
            );
            // Returning here drops the still-armed `tmux_guard`, which kills the
            // session. The original store error propagates unchanged.
            return Err(ManagedError::from(e));
        }

        // #7087: a new session can join the active-project set; bump so a
        // residency consumer polling `mpm.residency.active` notices.
        self.bump_residency_generation();

        // The record is durably persisted; the store/registry now owns the
        // session's lifetime. Disarm so the guard's drop is a no-op and the
        // tracked session is NOT reaped at the end of this request scope (#1453).
        tmux_guard.disarm();
        // #14699: the root and palace, resolved once, before the agent runs.
        self.scope_register_spawned(host.as_ref(), &record);

        info!(id = %id, name = %tmux_name, runtime = %runtime.as_str(), "managed session created");
        Ok(record)
    }
}
