//! The periodic trigger: clean up each pull request that has newly MERGED
//! (#7275, owner scope amendment 2026-09-09).
//!
//! Why: `tm pr merge` runs cleanup as its own final step, but a PR merged any
//! other way — the GitHub UI, `--auto` firing hours later, another
//! contributor — leaves its worktree, branches and session claim behind with
//! nothing scheduled to notice. The owner's ruling is that a merge is "the most
//! likely determiner of the obsolescence of those items", so the daemon watches
//! the PRs this harness opened and acts on the transition.
//!
//! What: [`sweep_decision`] is the whole trigger as a pure function — given a
//! registry entry and what `gh` says about it, decide whether to run cleanup.
//! [`run_sweep`] is the loop around it: read the pending entries, ask `gh`
//! once each, run cleanup on the merged ones, and stamp each success so no
//! later sweep repeats it.
//!
//! IDEMPOTENCE has two independent guards, deliberately. The registry stamp
//! stops a second sweep from considering an entry at all, and
//! [`SweepDecision::AlreadyCleaned`] stops one that somehow still arrives. A
//! destructive sequence re-run against a repository it already cleaned reports
//! failures for work that succeeded, which is worse than not running.
//!
//! Test: the sibling `sweep_tests.rs`.

use std::time::Instant;

use chrono::Utc;
use tracing::{info, warn};

use super::auth_backoff::{AuthBackoff, is_auth_failure};
use super::driver::{ClaimEnder, Gh, Git, Landing};
use super::read_budget::is_rate_limit;
use super::registry::{CleanupRegistry, CleanupScope, OpenedPr};
use super::{CallerOwnership, ClaimOwnership, CleanupRequest, DirtProbe, plan};

/// Where the sweep gets the `gh` it reads one repo's pull requests with (#12409).
///
/// Why: the daemon's identity is per repo — the registry pin, then the static
/// `github:` binding — so one `gh` for the whole sweep ran every repo under the
/// launchd environment, which has no credential, and every read exited 4.
/// What: `Err` is why no identity binds `repo`; the sweep then spawns no `gh`
/// and runs no `git` for that repo's entries.
/// Test: `an_unbound_repo_spawns_no_gh_and_touches_nothing`.
pub trait GhFor {
    /// The `gh` one repo's reads run through.
    type Gh: Gh;

    /// The `gh` bound to `repo`'s identity, or why none binds.
    ///
    /// # Errors
    /// No identity resolves for `repo`.
    fn gh_for(&self, repo: &str) -> Result<Self::Gh, String>;
}

/// A [`GhFor`] lending every repo the same `gh` — `tm pr cleanup` and tests.
pub struct SameGh<'a, G: ?Sized>(pub &'a G);

impl<'a, G: Gh + ?Sized> GhFor for SameGh<'a, G> {
    type Gh = &'a G;

    fn gh_for(&self, _repo: &str) -> Result<&'a G, String> {
        Ok(self.0)
    }
}

/// What the periodic trigger decided about one registry entry.
///
/// Test: `sweep_decision_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepDecision {
    /// Run cleanup: the PR is MERGED and has not been cleaned.
    Clean,
    /// The entry carries a `cleaned_at` stamp; never re-run it.
    AlreadyCleaned,
    /// The PR has not merged yet — the reason, for the log.
    NotMerged(String),
}

/// Decide whether the periodic trigger should clean up one entry.
///
/// Why: the whole trigger is this judgment, and keeping it pure is what makes
/// "newly merged fires once, an already-cleaned PR never fires" testable
/// without a daemon, a `gh`, or a repository to delete from.
/// What: an entry already stamped answers [`AlreadyCleaned`](SweepDecision::AlreadyCleaned)
/// BEFORE the state is even consulted — the stamp outranks whatever GitHub says
/// now. Otherwise the same [`plan::merge_refusal`] the executor applies decides,
/// so the trigger and `tm pr cleanup <n>` can never disagree about what
/// "merged" means.
/// Test: `sweep_decision_cleans_a_newly_merged_pr`,
/// `sweep_decision_never_reruns_a_cleaned_pr`,
/// `sweep_decision_leaves_an_open_pr_alone`.
pub fn sweep_decision(entry: &OpenedPr, view: &plan::PrView) -> SweepDecision {
    if !entry.pending() {
        return SweepDecision::AlreadyCleaned;
    }
    match plan::merge_refusal(view, entry.pr) {
        Some(reason) => SweepDecision::NotMerged(reason),
        None => SweepDecision::Clean,
    }
}

/// One periodic sweep: clean up every pending PR that has merged.
///
/// Why: the loop is separated from [`sweep_decision`] so the judgment can be
/// tested exhaustively while this stays a thin, readable driver — read, ask,
/// decide, execute, stamp.
/// What: for each pending registry entry, reads the PR once, applies
/// [`sweep_decision`], and on [`SweepDecision::Clean`] runs [`super::run`] in
/// the entry's own checkout. A run whose every step succeeded is stamped
/// `cleaned_at`; a run with ANY failed step is left pending and logged at
/// `warn`, so a refused dirty worktree is retried after the operator saves
/// their work rather than being silently forgotten.
/// Returns the number of entries cleaned this sweep.
///
/// #8301: an entry's recorded [`CleanupScope`] bounds the run — a deferred
/// entry is never read at all, and a head-only one is cleaned head-only. The
/// scope and stamp are re-read from disk immediately before cleaning, so a
/// deferral recorded while `gh` answered is still honoured.
///
/// #8058: every `gh` call passes `backoff` first. An authentication failure is
/// not a per-entry problem the next entry can succeed at — it is host-wide — so
/// without the gate one tick spawned one doomed `gh` per pending entry, every
/// tick, and logged one `warn!` per doomed call. The gate suspends the calls and
/// caps the log at a constant per backoff window; `/health` reads the same
/// gate's [`AuthBackoff::degraded_reason`]. Only an auth failure is gated — a
/// per-entry error still `continue`s untouched, or one stale registry row would
/// stop the whole sweep.
/// Test: `sweep_stamps_only_a_fully_successful_run`,
/// `sweep_leaves_a_dirty_worktree_pending`,
/// `sweep_stops_calling_gh_after_repeated_auth_failures`,
/// `a_non_auth_failure_never_suspends_the_sweep`,
/// `sweep_never_touches_a_deferred_entry`,
/// `sweep_honours_a_recorded_head_only_scope`,
/// `sweep_rereads_a_deferral_written_during_the_pr_read`.
pub async fn run_sweep<G: Gh, T: Git, C: ClaimEnder>(
    gh: &G,
    git: &T,
    claims: &C,
    landing: &dyn Landing,
    probe_dirt: DirtProbe<'_>,
    registry: &CleanupRegistry,
    backoff: &AuthBackoff,
) -> usize {
    // #8301: a caller with no session store proves only its own session ids.
    // #7771: and reads no Claude registry. The supervisor's sweep reads it
    // through its session store (`supervisor::pr_cleanup_tick::run_sweep`).
    let ownership = CallerOwnership::from_env();
    run_sweep_with(
        &SameGh(gh),
        git,
        claims,
        &ownership,
        landing,
        probe_dirt,
        registry,
        backoff,
    )
    .await
}

/// [`run_sweep`], with the #8301 ownership answers supplied — the supervisor
/// passes its session store — and #12409: each entry's `gh` from `ghs`.
///
/// #12409: an entry whose repo binds no identity is skipped before any `gh` or
/// `git` runs, and [`AuthBackoff::report_unbound`] logs it once per gate. An
/// entry whose checkout is gone is never read. The rest are read through the
/// gate's [`ReadBudget`](super::read_budget::ReadBudget): due entries only,
/// least recently read first, one token per read, and a rate limit ends the
/// tick. No skipped or failed read can reach cleanup.
/// Test: `sweep_stamps_only_a_fully_successful_run`,
/// `an_unbound_repo_spawns_no_gh_and_touches_nothing`,
/// `a_missing_checkout_is_never_read`,
/// `the_read_cap_bounds_each_tick_and_rotation_reaches_every_entry`,
/// `a_not_merged_entry_is_not_reread_next_tick`,
/// `a_rate_limit_ends_the_tick`,
/// `a_repeated_read_error_is_logged_once`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_sweep_with<S: GhFor, T: Git, C: ClaimEnder>(
    ghs: &S,
    git: &T,
    claims: &C,
    ownership: &dyn ClaimOwnership,
    landing: &dyn Landing,
    probe_dirt: DirtProbe<'_>,
    registry: &CleanupRegistry,
    backoff: &AuthBackoff,
) -> usize {
    let mut cleaned = 0usize;
    let budget = backoff.budget();
    // #12409: a checkout that no longer exists cannot be cleaned (`repo_mismatch`
    // refuses before any step), so reading its PR from GitHub buys nothing.
    let (live, missing): (Vec<_>, Vec<_>) = registry
        .pending()
        .into_iter()
        .partition(|e| e.repo_root.is_dir());
    if budget.should_log_missing_roots(missing.len()) {
        info!(
            count = missing.len(),
            "pr cleanup sweep: pending entries name a checkout that no longer exists; \
             skipping them without reading GitHub (`tm pr cleanup <n>` still acts by hand)"
        );
    }
    // #12409: only entries due a read, least recently read first.
    for entry in budget.due(Instant::now(), live) {
        if !backoff.may_poll(Instant::now()) {
            // Suspended: the reason was logged once when the window opened and
            // is published on /health for as long as it stays open.
            break;
        }
        // #12409: no identity, no `gh`: skip quietly, never fall back to ambient.
        let gh = match ghs.gh_for(&entry.repo) {
            Ok(gh) => {
                backoff.clear_unbound(&entry.repo);
                gh
            }
            Err(reason) => {
                if backoff.report_unbound(&entry.repo, &reason) {
                    info!(
                        repo = %entry.repo,
                        "pr cleanup sweep: no GitHub identity binds this repo; skipping its \
                         pull requests until one does: {reason}"
                    );
                }
                continue;
            }
        };
        let req = CleanupRequest {
            pr: entry.pr,
            repo: Some(entry.repo.clone()),
            repo_root: entry.repo_root.clone(),
            dry_run: false,
            // #8301: a merge-chained cleanup's head-only scope outlives the
            // merge; a deferred entry never reaches here (`pending` drops it).
            head_only: entry.scope == CleanupScope::HeadOnly,
        };
        // #12409: every `gh` read spends one token; an empty bucket or a
        // rate-limit suspension ends the tick.
        if !budget.take(Instant::now()) {
            break;
        }
        let view = match super::view_pr(&gh, &req) {
            Ok(v) => {
                backoff.record_answer();
                budget.record_answer();
                v
            }
            Err(e) => {
                let detail = format!("{e:#}");
                if is_rate_limit(&detail) {
                    // #12409: every further read deepens the limit; stop the tick.
                    let window = budget.record_rate_limit(Instant::now());
                    warn!(
                        "pr cleanup sweep: GitHub rate limit; no reads for {}s: {detail}",
                        window.as_secs()
                    );
                    break;
                }
                if is_auth_failure(&detail) {
                    if backoff.record_auth_failure(Instant::now(), &detail) {
                        warn!(
                            pr = entry.pr,
                            repo = %entry.repo,
                            "pr cleanup sweep: `gh` authentication failed: {detail}"
                        );
                    }
                    continue;
                }
                backoff.record_answer();
                budget.record_answer();
                // #12409: back off this entry; log each wording once per window.
                budget.record_miss(Instant::now(), &entry);
                if budget.should_log_error(Instant::now(), &detail) {
                    warn!(pr = entry.pr, repo = %entry.repo, "pr cleanup sweep: cannot read PR: {detail}");
                }
                continue;
            }
        };
        match sweep_decision(&entry, &view) {
            SweepDecision::AlreadyCleaned => continue,
            SweepDecision::NotMerged(reason) => {
                budget.record_miss(Instant::now(), &entry);
                info!(pr = entry.pr, repo = %entry.repo, "pr cleanup sweep: skipping — {reason}");
            }
            SweepDecision::Clean => {
                // #8301: `gh pr view` took time; re-read this entry so a
                // deferral or stamp written meanwhile wins, and so does a
                // newly recorded head-only scope.
                let Some(fresh) = registry
                    .entry(&entry.repo, entry.pr)
                    .filter(OpenedPr::pending)
                else {
                    info!(pr = entry.pr, repo = %entry.repo, "pr cleanup sweep: skipping — deferred or cleaned since it was read");
                    continue;
                };
                let req = CleanupRequest {
                    head_only: fresh.scope == CleanupScope::HeadOnly,
                    ..req
                };
                let report =
                    super::run_with(&gh, git, claims, landing, probe_dirt, &req, ownership).await;
                if report.failed() {
                    warn!(
                        pr = entry.pr,
                        repo = %entry.repo,
                        "pr cleanup sweep: cleanup did not complete; leaving it pending:\n{}",
                        report.render()
                    );
                    budget.record_miss(Instant::now(), &entry);
                    continue;
                }
                if let Err(e) = registry.mark_cleaned(&entry.repo, entry.pr, Utc::now()) {
                    // Not stamping is the dangerous half: the next sweep would
                    // re-run a destructive sequence against an already-clean
                    // repository. Say so loudly rather than counting a success.
                    warn!(
                        pr = entry.pr,
                        repo = %entry.repo,
                        "pr cleanup sweep: cleaned #{} but could not stamp the registry: {e:#}; \
                         the next sweep will retry it",
                        entry.pr
                    );
                    continue;
                }
                budget.forget(&entry);
                info!(pr = entry.pr, repo = %entry.repo, "pr cleanup sweep: cleaned up after merge");
                cleaned += 1;
            }
        }
    }
    cleaned
}

#[cfg(test)]
#[path = "sweep_tests.rs"]
mod sweep_tests;
