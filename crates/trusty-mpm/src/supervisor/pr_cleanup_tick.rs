//! The supervisor's periodic post-merge cleanup sweep (#7275, owner scope
//! amendment 2026-09-09).
//!
//! Why: `tm pr merge` cleans up after the merge it performs, but a PR merged
//! any other way — the GitHub UI, `--auto` firing hours later, another
//! contributor — leaves its worktree, branches and session claim behind with
//! nothing scheduled to notice. The owner's ruling is that the merge is "the
//! most likely determiner of the obsolescence of those items", so the daemon
//! watches the pull requests this harness opened and acts on the transition.
//!
//! What: [`SessionClaims`] is the daemon-side [`ClaimEnder`] — it reads the
//! session store directly and tombstones a record through
//! [`SessionManager::decommission_record_only`], the one path that is
//! record-only by construction and cannot kill a process. [`due`] is the
//! cadence gate the supervisor's tick calls. #12409: [`BoundGh`] gives each
//! repo's reads the identity the PR watch binds.
//!
//! Test: the sweep's decisions are covered in
//! `core::pr_cleanup::sweep::sweep_tests`; the cadence gate is
//! `pr_cleanup_is_due_only_after_the_interval` in `super::tests`; the identity
//! is `pr_cleanup_tick_tests.rs`.

use std::path::Path;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::core::gh_identity::GhEnv;
use crate::core::pr_cleanup::auth_backoff::AuthBackoff;
use crate::core::pr_cleanup::sweep::{GhFor, SameGh};
use crate::core::pr_cleanup::{
    ClaimEnder, ClaimOwnership, CleanupRegistry, Gh, HolderState, RealGh, RealGit, RealLanding,
    auth_backoff, holder_state_of, host_tree_gate, sweep,
};
use crate::session_manager::SessionManager;
use crate::session_manager::worktree_ignored_output::inspect_dirt_with_ignored_output;

// #12409: the PR watch's `IdentityResolver` shape, named here so the sweep imports no PR watch path.
type IdentityResolver = std::sync::Arc<dyn Fn(&str) -> Result<GhEnv, String> + Send + Sync>;

/// The session claims the daemon can see and end, read straight from the store.
///
/// Why: the daemon owns the session store, so it answers the claim question
/// without an HTTP hop — and, crucially, ends a claim through the record-only
/// path rather than the full teardown, which would remove the workspace outside
/// cleanup's own dirty gate.
/// What: `claims_on` keeps each record whose `workspace_path` names the same
/// tree (`identifies_same_path`); `end_claim` calls
/// [`SessionManager::decommission_record_only`].
/// Test: `session_claims_match_a_workspace_spelled_through_a_symlink`; the
/// engine-side behaviour is
/// `cleanup_ends_a_session_claim_before_removing_the_worktree`.
pub struct SessionClaims<'a> {
    /// The store the claims are read from and tombstoned in.
    mgr: &'a SessionManager,
}

impl<'a> SessionClaims<'a> {
    /// Bind a claim ender to one session manager.
    pub fn new(mgr: &'a SessionManager) -> Self {
        Self { mgr }
    }
}

#[async_trait::async_trait]
impl ClaimEnder for SessionClaims<'_> {
    async fn claims_on(&self, path: &Path) -> anyhow::Result<Vec<String>> {
        Ok(self
            .mgr
            .list()
            .await
            .into_iter()
            // #8301 critic: a symlinked or `/private`-prefixed spelling is
            // still this tree's claim.
            .filter(|r| {
                r.workspace_path
                    .as_deref()
                    .is_some_and(|w| trusty_common::identifies_same_path(w, path))
            })
            .map(|r| r.id.to_string())
            .collect())
    }

    async fn end_claim(&self, id: &str) -> anyhow::Result<()> {
        let parsed = crate::session_manager::ManagedSessionId(
            id.parse::<uuid::Uuid>()
                .map_err(|e| anyhow::anyhow!("`{id}` is not a managed session id: {e}"))?,
        );
        self.mgr
            .decommission_record_only(&parsed)
            .await
            .map_err(|e| anyhow::anyhow!("cannot tombstone session {id}: {e}"))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl ClaimOwnership for SessionClaims<'_> {
    // #8301: the supervisor runs for no session, so only the #7652 evidence
    // that a holder ENDED lets its claim go.
    async fn holder_state(&self, id: &str) -> HolderState {
        let owners = self.mgr.workspace_claims(None).await.owners;
        holder_state_of(owners.session_end(id))
    }

    // #7771: the prune sweep's ownership rule, condition (d) from the store.
    async fn tree_gate(&self, path: &Path) -> Result<(), String> {
        let owners = self.mgr.workspace_claims(None).await.owners;
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            host_tree_gate(&path, &|id: &str| owners.session_end(id))
        })
        .await
        .map_err(|e| format!("the ownership gate did not complete: {e}"))?
    }

    // #7771: the lock is judged again at the moment it would be released.
    async fn release_stale_lock(&self, path: &Path) -> Result<(), String> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            crate::session_manager::worktree_owner_gate::release_stale_lock(&path)
        })
        .await
        .map_err(|e| format!("the lock judgement did not complete: {e}"))?
    }
}

/// Run the cleanup sweep when its own cadence says it is due.
///
/// Why: the fleet sweep runs every 30 seconds by default and the cleanup sweep
/// costs a `gh` call per pending pull request, so the two cadences have to be
/// independent. Keeping the gate here — rather than a second timer — means the
/// sweep can never run concurrently with itself.
/// What: with `interval` `None` the sweep is off. Otherwise it runs when `last`
/// is `None` (the first tick, so a daemon restart cleans up promptly) or when
/// at least `interval` has elapsed, and returns the new `last` to store.
/// Test: `pr_cleanup_is_due_only_after_the_interval`.
pub fn due(interval: Option<Duration>, last: Option<Instant>, now: Instant) -> bool {
    let Some(interval) = interval else {
        return false;
    };
    match last {
        None => true,
        Some(prev) => now.duration_since(prev) >= interval,
    }
}

/// The daemon's per-repo `gh` for the cleanup sweep (#12409).
///
/// Why: the sweep ran one `gh` under `resolve_gh_env(None)` — the empty
/// overlay launchd's environment gives — so every read exited 4 (#11673 fixed
/// the same defect for the PR watch only).
/// What: resolves each repo through the PR watch's own resolver
/// ([`daemon_identity`](crate::daemon::services::pr_watch_ports::daemon_identity))
/// and builds a [`RealGh`] over it. A refusal, or an overlay that selects no
/// credential, is `Err`: the sweep runs no `gh` without a bound identity.
/// Test: `a_pinned_repo_sweeps_through_its_bound_identity`,
/// `an_unbound_repo_is_swept_with_no_gh`.
pub struct BoundGh {
    identity: IdentityResolver,
}

impl BoundGh {
    /// A `gh` source over `identity`.
    pub fn new(identity: IdentityResolver) -> Self {
        Self { identity }
    }
}

impl GhFor for BoundGh {
    type Gh = RealGh;

    fn gh_for(&self, repo: &str) -> Result<RealGh, String> {
        let env = (self.identity)(repo)?;
        // #12409: an empty overlay is the launchd environment that exited 4.
        if !binds_credential(env.vars()) {
            return Err(env.describe());
        }
        Ok(RealGh::new(env.vars().to_vec(), env.unset_vars().to_vec()))
    }
}

/// Does an overlay select a credential (`GH_CONFIG_DIR` or `GH_TOKEN`)?
fn binds_credential(vars: &[(String, String)]) -> bool {
    vars.iter()
        .any(|(k, v)| (k == "GH_CONFIG_DIR" || k == "GH_TOKEN") && !v.trim().is_empty())
}

/// One cleanup sweep, wired to production `gh`, `git` and session store.
///
/// Why: this is the only place the daemon assembles the real drivers, so the
/// sweep's own logic stays testable against fakes.
/// What: resolves each repo's `gh` through [`BoundGh`] over the project
/// registry (#12409), runs the sweep over the production registry, and returns
/// how many pull requests it cleaned up. The backoff gate is the process-wide
/// [`auth_backoff::shared`] one (#8058) — the strike count has to outlive a
/// single tick, and `/health` reads that same instance.
/// Test: the loop is `sweep_stamps_only_a_fully_successful_run`; the gate is
/// `sweep_stops_calling_gh_after_repeated_auth_failures`; the identity is
/// `a_pinned_repo_sweeps_through_its_bound_identity`.
pub async fn run_sweep(mgr: &SessionManager) -> usize {
    // #11821: the sweep stamps the registry; a broken install.toml skips it.
    let registry = match CleanupRegistry::production() {
        Ok(registry) => registry,
        Err(e) => {
            warn!("pr cleanup sweep: the config dir is unresolved ({e}); skipping the sweep");
            return 0;
        }
    };
    // #12409: the PR watch's resolver, never the empty launchd overlay.
    #[cfg(feature = "daemon")]
    let identity = crate::daemon::services::pr_watch_ports::daemon_identity(
        crate::project::registry_data_dir(),
    );
    // #12409: the resolver lives in the `daemon` feature; without it no identity binds, so no `gh` runs.
    #[cfg(not(feature = "daemon"))]
    let identity: IdentityResolver =
        std::sync::Arc::new(|_: &str| Err("the daemon feature is off".to_string()));
    let ghs = BoundGh::new(identity);
    run_sweep_with(mgr, &ghs, &registry, auth_backoff::shared()).await
}

/// [`run_sweep`] with the `gh` seam, registry and backoff gate passed in.
///
/// Why (#8335): a test has to drive the supervisor's real cleanup path with a
/// `gh` that hangs, against a temp registry, without touching the process-wide
/// backoff gate.
/// What: the production `git`, landing matcher, dirt probe and session-store
/// claims around the caller's `gh`, `registry` and `backoff`.
/// Test: `a_hung_gh_in_the_cleanup_sweep_is_abandoned_and_the_loop_continues`.
pub async fn run_sweep_with_gh<G: Gh>(
    mgr: &SessionManager,
    gh: &G,
    registry: &CleanupRegistry,
    backoff: &AuthBackoff,
) -> usize {
    run_sweep_with(mgr, &SameGh(gh), registry, backoff).await
}

/// [`run_sweep_with_gh`] with a per-repo `gh` source (#12409).
///
/// Test: `a_pinned_repo_sweeps_through_its_bound_identity`.
pub async fn run_sweep_with<S: GhFor>(
    mgr: &SessionManager,
    ghs: &S,
    registry: &CleanupRegistry,
    backoff: &AuthBackoff,
) -> usize {
    let claims = SessionClaims::new(mgr);
    sweep::run_sweep_with(
        ghs,
        &RealGit,
        &claims,
        &claims,
        // #7275: the merged-pull-request matcher decides "landed", never an
        // ahead-of-upstream count.
        &RealLanding,
        // #8534: `git worktree remove` deletes gitignored output; the probe counts it.
        &inspect_dirt_with_ignored_output,
        registry,
        backoff,
    )
    .await
}

#[cfg(test)]
#[path = "pr_cleanup_tick_tests.rs"]
mod tick_tests;
