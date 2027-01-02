//! `tm doctor` worktree disk-consumption probe (#2919).
//!
//! Why: the sibling `worktrees` probe counts ORPHANS — worktrees no session
//! claims. It has never reported a single byte, so on 2026-07-21 it read the
//! same whether `.base/.claude/worktrees` held 4 GiB or the 1.1 TiB it actually
//! held. Disk pressure was discovered by a human running `du`, four days after
//! a manual sweep had already reclaimed the same terabyte. This probe is the
//! early-warning half of #2919: it puts the number on screen before the volume
//! fills, and names how much of it a merged pull request has already made
//! disposable.
//!
//! What: one `worktree_disk` check driven by
//! [`crate::session_manager::worktree_reclaim_sweep::survey_scanned`], which
//! is read-only — this probe opens no destructive path and never removes
//! anything.
//!
//! #7259: the claim set arrives already probed for liveness. This probe used to
//! receive a bare `&[PathBuf]` and rebuild every path into a live unattributed
//! claim, which is the tombstone shape #7232 fixed for reclaim: one `deleted`
//! adopted record holding an ORG-level `workspace_path` covered every worktree
//! beneath it, so the disk figures counted that whole subtree as in use and the
//! probe under-reported orphaned disk. It now takes
//! [`crate::session_manager::worktree_reclaim::LiveClaims`] whole from
//! [`crate::session_manager::SessionManager::workspace_claims`] — the one
//! producer — and never constructs a claim of its own.
//! Test: `worktree_disk_check_is_ok_without_a_repos_root`,
//! `worktree_disk_check_warns_when_bytes_are_reclaimable`,
//! `worktree_disk_check_is_unknown_when_no_pr_state_resolved`,
//! `a_dead_sessions_org_level_claim_no_longer_hides_orphaned_disk`,
//! `an_unobservable_tmux_still_hides_the_same_worktree`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::doctor_bounded::ROW_BUDGET;
use crate::session_manager::prune_progress::PruneCancel;
use crate::session_manager::worktree_ownership::AgentDelegationState;
use crate::session_manager::worktree_reclaim::{LiveClaims, PrIndex, ReclaimSurvey};
use crate::session_manager::worktree_reclaim_sweep::{SurveyBudget, survey_scanned};
use crate::session_manager::worktree_registry::scan_registry;

/// Wall-clock budget for the survey this probe runs.
///
/// Why: `tm doctor` is an interactive diagnostic, and the whole
/// `/api/v1/doctor` response has to land inside the client's 10-second
/// `DEFAULT_REQUEST_TIMEOUT`. Summing bytes over a terabyte-scale worktree
/// store takes MINUTES, so this probe cannot be given "as long as it needs" —
/// an earlier 30-second budget here failed
/// `execute_doctor_against_test_daemon` with "daemon unreachable" because the
/// client gave up first. A probe that breaks the endpoint it reports on is
/// worse than a partial one.
/// What: 3 seconds. Whatever is measured in that window is reported; the rest
/// is disclosed as an explicit UNDERCOUNT naming how many worktrees went
/// unmeasured, and the message points at `tm session prune-worktrees
/// --merged-prs`, whose survey runs with NO deadline when an operator wants
/// exact numbers. Deliberately a partial-but-honest answer rather than a slow
/// exact one.
/// Test: `worktree_disk_timeout_is_a_bounded_constant`.
const SURVEY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Extra margin the outer timeout allows beyond the survey's own deadline.
///
/// Why: the survey checks its deadline between walk entries and between
/// worktrees, but cannot interrupt a `git` or `gh` subprocess already in
/// flight. Firing the outer timeout at exactly the same instant would report
/// "exceeded" for a survey that was about to return normally.
/// What: 2 seconds — long enough for an in-flight subprocess to finish, short
/// enough that the 5-second worst case still clears the client's 10-second
/// request timeout.
/// Test: `worktree_disk_timeout_is_a_bounded_constant`.
const SURVEY_TIMEOUT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

// #7313: the byte formatter moved to `crate::disk::human_bytes` so `tm session
// disk` — a separate crate from the library — renders the same figures through
// the same code.
use crate::disk::human_bytes;

/// How the row opens when the registry scan did not finish (#14380).
///
/// What: names no cause. A time limit is one; a held-open output pipe or a git
/// that did not start is another.
const SCAN_INCOMPLETE: &str = "scan incomplete — git's answer was not read for every project";

/// The pure verdict for [`check_worktree_disk`], separated for hermetic tests.
///
/// Why: the branch logic is the part worth pinning, and pinning it must not
/// require a real repos root, a real `gh`, or a terabyte of fixtures.
/// What:
/// - the registry SCAN did not read every project → `Unknown`, "scan incomplete",
///   ahead of every other verdict: unlisted worktrees are in no figure below, so
///   none of them is a total and an empty list is not an empty workspace (#14380);
/// - no worktrees at all → `Ok`;
/// - every worktree's pull-request state indeterminate → `Unknown`, because a
///   survey that resolved nothing has not established the workspace is healthy;
///   it names `gh` so the operator can fix the cause;
/// - some bytes reclaimable → `Warn` with the total, the reclaimable share, and
///   the command that reclaims it;
/// - the walk was INCOMPLETE → `Unknown`. A 3-second budget against a walk that
///   exceeds 600 seconds on this repository means the figure is a floor, not a
///   total, so a healthy-looking verdict computed from it would be exactly
///   backwards: the fuller the disk, the less of it gets measured, and the more
///   confidently the probe would report `Ok`. A disk check that reads healthy on
///   a full disk inverts its own purpose;
/// - otherwise → `Ok` with the total, still reporting the number.
///
/// #7886: the byte figure itself changes shape with coverage. Complete coverage
/// prints `<bytes> across <n> worktree(s)`, the total it is. Incomplete coverage
/// prints `total disk use UNKNOWN — at least <bytes> measured across <m> of <n>`,
/// because a budget-expired sum is a lower bound and printing it in the total's
/// position is what reported 41.8 MiB for a 146 GB store.
///
/// `Fail` is never returned: disk consumption is a pressure signal, not a
/// broken component, and a probe that fails the whole report for a large but
/// legitimate workspace would train operators to ignore it.
/// Test: `worktree_disk_check_warns_when_bytes_are_reclaimable`,
/// `worktree_disk_check_is_unknown_when_no_pr_state_resolved`,
/// `worktree_disk_check_is_unknown_when_the_walk_is_incomplete`,
/// `worktree_disk_check_never_prints_a_partial_sum_as_a_total`,
/// `worktree_disk_check_never_reports_an_incomplete_scan_as_a_total`,
/// `worktree_disk_check_is_ok_when_nothing_is_reclaimable`.
fn build_worktree_disk_check(survey: &ReclaimSurvey) -> DoctorCheck {
    let total = survey.candidates.len();
    if total == 0 {
        if survey.scan_incomplete {
            // #14380: an empty list from projects that were not all read.
            return DoctorCheck::new(
                "worktree_disk",
                CheckStatus::Unknown,
                format!("{SCAN_INCOMPLETE}, and none was listed; total disk use UNKNOWN (#14380)"),
            );
        }
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Ok,
            "no git-registered worktrees under the managed workspace root",
        );
    }
    // #7886: a budget-expired probe has a FLOOR, not a total. The headline read
    // "41.8 MiB across 212 worktree(s)" for a 146 GB store — a partial sum in
    // the grammatical position of the total, with the disclosure only after it.
    // When coverage is incomplete the figure is labelled as a lower bound and
    // counted against the worktrees actually MEASURED, never the fleet size.
    let (measured, undercount) = if survey.unmeasured > 0 {
        (
            format!(
                "total disk use UNKNOWN — at least {} measured across {} of {total} worktree(s)",
                human_bytes(survey.total_bytes),
                total.saturating_sub(survey.unmeasured)
            ),
            format!(
                " — an UNDERCOUNT: {} worktree(s) went unmeasured inside this probe's {}s \
                 budget, so this run is PARTIAL and establishes no total; \
                 `tm session prune-worktrees --merged-prs` surveys with no deadline for \
                 exact figures",
                survey.unmeasured,
                SURVEY_TIMEOUT.as_secs()
            ),
        )
    } else if survey.scan_incomplete {
        // #14380: everything listed was measured, but the list itself is short.
        (
            format!(
                "total disk use UNKNOWN — at least {} measured across the {total} \
                 worktree(s) listed",
                human_bytes(survey.total_bytes)
            ),
            String::new(),
        )
    } else {
        (
            format!(
                "{} across {total} worktree(s)",
                human_bytes(survey.total_bytes)
            ),
            String::new(),
        )
    };
    // #2919 MEDIUM: this probe reads only the most recent
    // `PR_INDEX_LIMIT` pull requests, and this repository has thousands — so a
    // worktree whose PR is older than that window reads "state unknown" and can
    // never be classified here. Saying so is the difference between "nothing is
    // reclaimable" and "we did not look far enough back".
    // #2919: the two causes of an indeterminate pull-request state are reported
    // SEPARATELY. They read identically but need opposite actions — one says
    // "check `gh`", the other says "the probe ran out of time". Conflating them
    // cost a whole review round establishing that 169 unknowns against the real
    // store were unreachable repos and detached HEADs, not a bug.
    let lookup_unknown = survey.pr_state_unknown.saturating_sub(survey.not_inspected);
    let mut clauses = String::new();
    if survey.not_inspected > 0 {
        clauses.push_str(&format!(
            "; {} worktree(s) were NOT INSPECTED before this probe's {}s classify budget \
             expired — that is a budget limit, not a `gh` problem",
            survey.not_inspected,
            SURVEY_TIMEOUT.as_secs()
        ));
    }
    if lookup_unknown > 0 {
        clauses.push_str(&format!(
            "; {lookup_unknown} worktree(s) were inspected but their pull-request state did \
             not resolve — a detached HEAD, a repository this `gh` account cannot see, or a \
             branch older than the most recent {} pull requests this probe reads; \
             `tm session prune-worktrees --merged-prs` resolves that last case \
             branch-by-branch",
            crate::session_manager::worktree_reclaim::PR_INDEX_LIMIT
        ));
    }
    // #6561: a broken lookup is its own clause, and it names `gh`'s own reason.
    // "check that `gh` is installed and authenticated" sent operators to
    // `gh auth status`, which passes in a login shell while the daemon — which
    // inherits neither `GH_TOKEN` nor `GH_CONFIG_DIR` — still cannot call `gh`.
    if survey.lookup_failed > 0 {
        clauses.push_str(&format!(
            "; the pull-request lookup FAILED for {} worktree(s) — {}",
            survey.lookup_failed,
            survey
                .lookup_failure
                .as_deref()
                .unwrap_or("no reason given")
        ));
    }
    let window = clauses;
    let reclaim = if survey.reclaimable > 0 {
        format!(
            "; {} across {} of {} worktree(s) measured sits on \
             branches whose pull request already merged and holds no uncommitted or \
             unpushed work — reclaim with `tm session prune-worktrees \
             --merged-prs`",
            human_bytes(survey.reclaimable_bytes),
            survey.reclaimable_measured,
            survey.reclaimable
        )
    } else {
        String::new()
    };
    if survey.scan_incomplete {
        // #14380: before every verdict below, all of which read the list as whole.
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Unknown,
            format!(
                "{SCAN_INCOMPLETE}, so worktrees may be missing here; \
                 {measured}{undercount}{reclaim}{window} (#14380)"
            ),
        );
    }
    if survey.pr_state_unknown + survey.lookup_failed == total {
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Unknown,
            format!(
                "{measured}{undercount}{window}; pull-request state resolved for NONE of \
                 them, so nothing could be classified reclaimable — check that `gh` is \
                 installed and authenticated for the DAEMON's environment, which \
                 inherits neither `GH_TOKEN` nor `GH_CONFIG_DIR` (#2919, #6561)"
            ),
        );
    }
    if survey.reclaimable > 0 {
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Warn,
            format!("{measured}{undercount}{reclaim}{window} (#2919)"),
        );
    }
    if survey.unmeasured > 0 {
        // #2919 HIGH: never `Ok` on a partial walk. The measured figure is a
        // floor, and the bigger the store the smaller the fraction of it that
        // fits the budget — so `Ok` here would be most confident exactly when
        // it is least justified.
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Unknown,
            format!(
                "{measured}{undercount}{window}; total disk use is therefore UNDETERMINED (#2919)"
            ),
        );
    }
    DoctorCheck::new(
        "worktree_disk",
        CheckStatus::Ok,
        format!("{measured}{undercount}{window}; none currently reclaimable"),
    )
}

/// Probe worktree disk consumption and merged-PR reclaimability (#2919).
///
/// Why: see the module doc — the existing `worktrees` probe reports counts, not
/// bytes, and never noticed a terabyte.
/// What: [`check_worktree_disk_with_index`] against the real `gh`-backed
/// pull-request index, mirroring
/// [`crate::session_manager::worktree_reclaim_sweep::survey_scanned`]'s index
/// seam. `active` is the claim set
/// [`crate::session_manager::SessionManager::workspace_claims`] produced, taken
/// whole so its liveness travels with it (#7259). #14380: this is the whole
/// row, bounded at [`ROW_BUDGET`] here; the caller adds no second timer.
/// Test: `worktree_disk_check_is_ok_without_a_repos_root`.
pub(super) async fn check_worktree_disk(
    repos_root: Option<&Path>,
    active: &LiveClaims,
) -> DoctorCheck {
    // #7357: doctor runs with no `DaemonState`, so this is one of the few
    // places that resolves the anchors from the ambient framework root. It is
    // an ENTRY POINT — the seam below takes them as a parameter so its own
    // tests never read the operator's real adoption store.
    check_worktree_disk_with_index(
        ROW_BUDGET,
        repos_root,
        active,
        PrIndex::from_gh,
        &crate::project::default_adopted_anchors(),
    )
    .await
}

/// [`check_worktree_disk`] against an injectable pull-request index (#7259).
///
/// Why: the production entry point resolves pull-request state through `gh`,
/// which a hermetic test has neither the network nor the repository for — and
/// "is this worktree reclaimable?" is exactly the question a stale claim
/// changes the answer to, so the claim wiring cannot be pinned without it. The
/// same seam `survey_scanned` takes, one layer up.
/// What: runs the read-only survey on a blocking thread (it shells out and
/// walks the filesystem) under [`SURVEY_TIMEOUT`], then renders it with
/// [`build_worktree_disk_check`]. `limit` ends the row whatever the survey is
/// doing; it is the row's only timer (#14380), so the row it renders is the one
/// the operator reads. A missing or absent `repos_root` is `Ok` —
/// an operator who runs no managed sessions has no worktrees to account for. A
/// panicked or timed-out survey is `Unknown`, never `Ok`: a probe that learned
/// nothing must not read healthy.
/// Test: `a_dead_sessions_org_level_claim_no_longer_hides_orphaned_disk`,
/// `an_unobservable_tmux_still_hides_the_same_worktree`,
/// `worktree_14380_a_scan_stuck_past_the_ceiling_reports_scan_incomplete`,
/// `worktree_14380_the_row_timer_firing_mid_scan_reports_scan_incomplete`.
async fn check_worktree_disk_with_index<F>(
    limit: Duration,
    repos_root: Option<&Path>,
    active: &LiveClaims,
    index_for: F,
    // #7357: injected, like `index_for` and for the same reason.
    adopted: &[std::path::PathBuf],
) -> DoctorCheck
where
    F: Fn(&Path) -> PrIndex + Send + 'static,
{
    let Some(root) = repos_root else {
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Ok,
            "no managed workspace root configured — worktree disk accounting skipped",
        );
    };
    if !root.exists() {
        return DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Ok,
            format!(
                "{} does not exist — no worktrees to account for",
                root.display()
            ),
        );
    }
    let root = root.to_path_buf();
    // #6806: gate 2 resolves WHOSE claim blocks a candidate. This probe is
    // report-only and names no caller of its own, so every claim it carries is
    // foreign and refuses exactly as before — what #7259 changes is that a
    // claim whose session the tmux probe found gone arrives already marked
    // `SessionGone`, and gate 2 discards it instead of obeying a tombstone.
    let active = active.clone();
    let adopted = adopted.to_vec();
    // #2919: the deadline is passed INTO the blocking task, not wrapped around
    // it. `tokio::time::timeout` cannot cancel `spawn_blocking`, so an outer
    // timeout returns a verdict on schedule while the walk keeps running — and
    // runtime shutdown then waits for that thread. Measured during this change:
    // two doctor tests each left a walk running over the operator's real ~1 TiB
    // worktree store and the binary hung for over twenty minutes. The task
    // bounds itself; the outer timeout is only a backstop for the `git`/`gh`
    // subprocesses, which a deadline check cannot interrupt mid-call.
    let deadline = std::time::Instant::now() + SURVEY_TIMEOUT;
    let budget = SurveyBudget {
        measure: Some(SURVEY_TIMEOUT),
        classify: Some(deadline),
    };
    // #2919: `per_branch_fallback: false`. Resolving a truncated index costs one
    // network call PER unresolved branch, which cannot fit a 3-second budget —
    // the probe discloses the truncation instead, and the operator-invoked
    // reclaim path does the per-branch work.
    let outer = SURVEY_TIMEOUT + SURVEY_TIMEOUT + SURVEY_TIMEOUT_GRACE;
    // #12689: every `git`/`gh` child the survey starts is killed by the time
    // the outer timeout fires, so no child holds the blocking task past it.
    let child_deadline = std::time::Instant::now() + outer;
    // #14380: read by the timeout arm, which gets no survey to ask. It fires at
    // the instant the last git call is killed, so it often wins.
    let scan_complete = Arc::new(AtomicBool::new(false));
    let scan_done = Arc::clone(&scan_complete);
    let joined = tokio::time::timeout(
        limit,
        // #5661: a REPORT-only probe with no delegation registry to consult, so
        // it says so — `Unknown` refuses, which keeps an agent-owned worktree
        // out of the reclaimable count `tm doctor` prints and out of the command
        // it advertises. Matching `worktree_reconcile::classify`, which has
        // never reported an agent tree reclaimable either.
        tokio::task::spawn_blocking(move || {
            // #6927: the same operator keep-list the reclaim path applies, read
            // the same fail-closed way, so a kept worktree is never counted
            // into the reclaimable figure this probe prints or into the command
            // it advertises — and a config that will not parse reports nothing
            // reclaimable rather than everything.
            let keep_list = crate::core::trusty_tools_config::load_disk_keep_list();
            crate::core::bounded_proc::with_deadline(child_deadline, || {
                let scan = scan_registry(&root, &adopted);
                scan_done.store(scan.complete, Ordering::Release);
                survey_scanned(
                    scan,
                    &active,
                    &index_for,
                    &|_| AgentDelegationState::Unknown,
                    budget,
                    false,
                    &keep_list,
                    // #7889: the landed-content probe fetches; never from here.
                    None,
                    &PruneCancel::never(),
                )
            })
        }),
    )
    .await;
    match joined {
        Ok(Ok(result)) => build_worktree_disk_check(&result),
        Ok(Err(e)) => {
            tracing::error!("doctor: worktree disk survey panicked: {e}");
            DoctorCheck::new(
                "worktree_disk",
                CheckStatus::Unknown,
                format!("worktree disk survey panicked ({e}) — disk state undetermined"),
            )
        }
        Err(_) => DoctorCheck::new(
            "worktree_disk",
            CheckStatus::Unknown,
            format!(
                "{}worktree disk survey exceeded its {}s ceiling ({}s classify + {}s \
                 measure + {}s subprocess grace) — disk state undetermined (#2919)",
                if scan_complete.load(Ordering::Acquire) {
                    String::new()
                } else {
                    format!("{SCAN_INCOMPLETE} (#14380); ")
                },
                limit.as_secs(),
                SURVEY_TIMEOUT.as_secs(),
                SURVEY_TIMEOUT.as_secs(),
                SURVEY_TIMEOUT_GRACE.as_secs()
            ),
        ),
    }
}

#[cfg(test)]
#[path = "doctor_worktree_disk_tests.rs"]
mod doctor_worktree_disk_tests;
