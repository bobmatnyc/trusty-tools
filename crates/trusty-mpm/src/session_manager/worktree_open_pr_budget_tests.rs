//! Tests for the open-PR gate's GitHub budget (#12640).
//!
//! Every listing here is a fake `fn` pointer that counts its calls in a
//! thread-local, so no test reaches `gh` or the network, and parallel tests
//! never share a count. The repository key is the worktree path's parent
//! directory name, so `/r/a/wt1` and `/r/a/wt2` are two worktrees of repo `a`.
//! Test: this file.

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{INDEX_MAX_AGE, LookupCounts, OPEN_TTL, PrLookupBudget, REFUSAL_BASE, refusal_wait};
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_open_pr_gate::open_pr_skip;
use crate::session_manager::worktree_reclaim::{BranchPrState, PrIndex};

thread_local! {
    static LISTINGS: Cell<u32> = const { Cell::new(0) };
    /// When set, the fake listing answers with no open rows (the PR merged).
    static MERGED: Cell<bool> = const { Cell::new(false) };
}

fn listings() -> u32 {
    LISTINGS.with(Cell::get)
}

fn repo_of(path: &Path) -> Result<String, String> {
    path.parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "no repository (fixture)".to_string())
}

/// Repo `a` has PR 11 open on `feat-open`; every other repo has none open.
fn open_listing(path: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    let open_row =
        r#"[{"number":11,"headRefName":"feat-open","state":"OPEN","isCrossRepository":false}]"#;
    if repo_of(path).as_deref() == Ok("a") && !MERGED.with(Cell::get) {
        PrIndex::from_json(open_row, 1000)
    } else {
        PrIndex::from_json("[]", 1000)
    }
}

const RATE_LIMITED: &str =
    "`gh` exited 1: GraphQL: API rate limit already exceeded for user ID 1234.";

fn refused_listing(_: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    PrIndex::unavailable_because(RATE_LIMITED.to_string())
}

fn refused_with_retry_after(_: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    PrIndex::unavailable_because(
        "`gh` exited 1: HTTP 429: Too Many Requests; Retry-After: 300".to_string(),
    )
}

fn auth_failure(_: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    PrIndex::unavailable_because("`gh` exited 4: gh auth login required".to_string())
}

/// A full page: the listing is truncated, so an absent branch is not proof.
fn truncated_listing(_: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    PrIndex::from_json(
        r#"[{"number":5,"headRefName":"other","state":"OPEN","isCrossRepository":false}]"#,
        1,
    )
}

fn ask(budget: &PrLookupBudget, path: &str, branch: &str, at: Instant) -> BranchPrState {
    budget.state_for_at(Path::new(path), branch, at)
}

/// #12640 AC1 + AC4: one listing per repository answers every branch of a
/// pass, and the pass's counts say so.
#[test]
fn one_listing_per_repo_answers_every_branch_of_a_pass_12640() {
    let budget = PrLookupBudget::new(open_listing, repo_of);
    let t0 = Instant::now();
    assert_eq!(
        ask(&budget, "/r/a/wt1", "feat-open", t0),
        BranchPrState::Open { pr: 11 }
    );
    assert_eq!(
        ask(&budget, "/r/a/wt2", "feat-done", t0),
        BranchPrState::NoPr
    );
    assert_eq!(
        ask(&budget, "/r/a/wt3", "feat-other", t0),
        BranchPrState::NoPr
    );
    assert_eq!(ask(&budget, "/r/b/wt1", "feat-b1", t0), BranchPrState::NoPr);
    assert_eq!(ask(&budget, "/r/b/wt2", "feat-b2", t0), BranchPrState::NoPr);
    assert_eq!(
        listings(),
        2,
        "one listing per repository, not one per branch"
    );
    assert_eq!(
        budget.take_counts(),
        LookupCounts {
            made: 2,
            cached: 3,
            skipped: 0
        }
    );
    assert_eq!(
        budget.take_counts(),
        LookupCounts::default(),
        "counts reset per pass"
    );
}

/// #12640 AC2 + fail-open check: an open answer is reused across passes, and a
/// listing older than its max age is asked again before it can clear a tree.
#[test]
fn an_open_answer_is_cached_across_passes_and_only_keeps_12640() {
    let budget = PrLookupBudget::new(open_listing, repo_of);
    let t0 = Instant::now();
    ask(&budget, "/r/a/wt1", "feat-open", t0);
    assert_eq!(listings(), 1);
    // Next pass, listing stale: the open answer still answers with no call.
    let t1 = t0 + INDEX_MAX_AGE + Duration::from_secs(1);
    assert_eq!(
        ask(&budget, "/r/a/wt1", "feat-open", t1),
        BranchPrState::Open { pr: 11 }
    );
    assert_eq!(listings(), 1, "a cached open answer needs no listing");
    // A branch that would be cleared is never cleared from the stale listing.
    assert_eq!(
        ask(&budget, "/r/a/wt2", "feat-done", t1),
        BranchPrState::NoPr
    );
    assert_eq!(
        listings(),
        2,
        "a clearing answer comes from a fresh listing"
    );
    // The PR merges; after the open answer expires only a fresh listing clears.
    MERGED.with(|m| m.set(true));
    let t2 = t0 + OPEN_TTL + Duration::from_secs(1);
    assert_eq!(
        ask(&budget, "/r/a/wt1", "feat-open", t2),
        BranchPrState::NoPr
    );
    assert_eq!(listings(), 3);
}

/// #12640 AC3 + AC5: a rate-limit refusal stops every lookup, for every
/// repository, for 60 s; the next refusal doubles the pause.
#[test]
fn a_rate_limit_refusal_stops_every_lookup_for_60s_12640() {
    let budget = PrLookupBudget::new(refused_listing, repo_of);
    let t0 = Instant::now();
    assert!(matches!(
        ask(&budget, "/r/a/wt1", "feat-1", t0),
        BranchPrState::LookupFailed { .. }
    ));
    assert_eq!(listings(), 1);
    let just_before = t0 + REFUSAL_BASE - Duration::from_millis(1);
    for (path, branch) in [("/r/a/wt2", "feat-2"), ("/r/b/wt1", "feat-b")] {
        match ask(&budget, path, branch, just_before) {
            BranchPrState::LookupFailed { reason } => {
                assert!(reason.contains("not asked"), "{reason}");
            }
            other => panic!("a refusal pause must keep the tree, got {other:?}"),
        }
    }
    assert_eq!(listings(), 1, "no call while the refusal pause is in force");
    let after = t0 + REFUSAL_BASE;
    ask(&budget, "/r/b/wt1", "feat-b", after);
    assert_eq!(listings(), 2, "the pause ends after 60 s");
    // A second refusal in a row: 120 s.
    ask(
        &budget,
        "/r/b/wt1",
        "feat-b",
        after + 2 * REFUSAL_BASE - Duration::from_millis(1),
    );
    assert_eq!(listings(), 2, "the second pause doubles");
    assert_eq!(
        budget.take_counts(),
        LookupCounts {
            made: 2,
            cached: 0,
            skipped: 3
        }
    );
}

/// #12640 AC3: a refusal that names a Retry-After is waited out for it.
#[test]
fn a_refusal_waits_out_its_retry_after_12640() {
    let budget = PrLookupBudget::new(refused_with_retry_after, repo_of);
    let t0 = Instant::now();
    ask(&budget, "/r/a/wt1", "feat-1", t0);
    ask(&budget, "/r/a/wt1", "feat-1", t0 + Duration::from_secs(299));
    assert_eq!(listings(), 1, "no call inside the Retry-After");
    ask(&budget, "/r/a/wt1", "feat-1", t0 + Duration::from_secs(300));
    assert_eq!(listings(), 2);
    assert_eq!(refusal_wait("no hint", None, 1), REFUSAL_BASE);
    assert_eq!(refusal_wait("no hint", None, 2), REFUSAL_BASE * 2);
    assert_eq!(
        refusal_wait("retry-after=7", None, 3),
        Duration::from_secs(7)
    );
}

/// #12640: a failure that is not a refusal still costs one call per repository
/// per max age, never one per branch.
#[test]
fn a_failed_listing_is_asked_once_per_max_age_not_per_branch_12640() {
    let budget = PrLookupBudget::new(auth_failure, repo_of);
    let t0 = Instant::now();
    for branch in ["b1", "b2", "b3"] {
        assert!(matches!(
            ask(&budget, "/r/a/wt", branch, t0),
            BranchPrState::LookupFailed { .. }
        ));
    }
    assert_eq!(listings(), 1);
}

thread_local! {
    static GATE_BUDGET: PrLookupBudget = PrLookupBudget::new(refused_listing, repo_of_fixture);
    static TRUNCATED_BUDGET: PrLookupBudget =
        PrLookupBudget::new(truncated_listing, repo_of_fixture);
}

/// Every fixture worktree is one repository.
fn repo_of_fixture(_: &Path) -> Result<String, String> {
    Ok("fixture/repo".to_string())
}

fn gate_probe(path: &Path, branch: &str) -> BranchPrState {
    GATE_BUDGET.with(|b| b.state_for(path, branch))
}

fn truncated_probe(path: &Path, branch: &str) -> BranchPrState {
    TRUNCATED_BUDGET.with(|b| b.state_for(path, branch))
}

/// 🔴 #12640 fail-open check, through the gate: a refused listing, the pause
/// it arms (a skipped lookup), and a truncated listing each keep the tree.
/// This fails if any of them is read as "no open PR".
#[test]
fn the_gate_keeps_a_tree_when_the_listing_is_refused_or_skipped_12640() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("feat-12640-gate");
    let refused = open_pr_skip(&wt, gate_probe).expect("a refused listing keeps the tree");
    assert!(refused.reason.contains("rate limit"), "{}", refused.reason);
    let skipped = open_pr_skip(&wt, gate_probe).expect("a skipped lookup keeps the tree");
    assert!(skipped.reason.contains("not asked"), "{}", skipped.reason);
    assert_eq!(listings(), 1, "the second ask was skipped, not sent");
    assert!(
        open_pr_skip(&wt, truncated_probe).is_some(),
        "a branch absent from a truncated listing keeps the tree"
    );
}

thread_local! {
    /// When set, the fake listing shows PR 21 open on `feat-late`.
    static LATE_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// A listing that shows `feat-late`'s PR only once the test opens it.
fn late_listing(_: &Path) -> PrIndex {
    LISTINGS.with(|n| n.set(n.get() + 1));
    if LATE_OPEN.with(Cell::get) {
        PrIndex::from_json(
            r#"[{"number":21,"headRefName":"feat-late","state":"OPEN","isCrossRepository":false}]"#,
            1000,
        )
    } else {
        PrIndex::from_json("[]", 1000)
    }
}

/// 🔴 #12640 r2 fail-open check: an agent opens a PR after the sweep's listing
/// was taken, then its session ends. The sweep may still read the reused
/// listing, but the reap never clears a tree from a listing older than its own
/// start: it fetches a fresh one, and under a refusal it keeps the tree.
#[test]
fn a_reap_never_clears_from_a_listing_older_than_its_start_12640() {
    let budget = PrLookupBudget::new(late_listing, repo_of);
    let t0 = Instant::now();
    assert_eq!(
        ask(&budget, "/r/a/wt", "feat-late", t0),
        BranchPrState::NoPr
    );
    LATE_OPEN.with(|o| o.set(true));
    let reap_start = t0 + Duration::from_secs(10);
    // The sweep's 60 s reuse is allowed to miss it...
    assert_eq!(
        ask(&budget, "/r/a/wt", "feat-late", reap_start),
        BranchPrState::NoPr
    );
    assert_eq!(listings(), 1);
    // ...the reap is not.
    assert_eq!(
        budget.fresh_state_for_at(Path::new("/r/a/wt"), "feat-late", reap_start, reap_start),
        BranchPrState::Open { pr: 21 },
        "the reap read the listing taken before it began"
    );
    assert_eq!(listings(), 2, "the reap fetched its own listing");

    // Under a refusal pause the reap keeps the tree without asking.
    let refused = PrLookupBudget::new(refused_listing, repo_of);
    let r0 = Instant::now();
    let first = refused.fresh_state_for_at(Path::new("/r/a/wt"), "b", r0, r0);
    assert!(
        matches!(first, BranchPrState::LookupFailed { .. }),
        "{first:?}"
    );
    let r1 = r0 + Duration::from_secs(1);
    let second = refused.fresh_state_for_at(Path::new("/r/a/wt"), "b", r1, r1);
    assert!(
        matches!(second, BranchPrState::LookupFailed { .. }),
        "{second:?}"
    );
    assert_eq!(listings(), 3, "no call during the refusal pause");
}

thread_local! {
    static LOCK_BUDGET: PrLookupBudget = PrLookupBudget::new(lock_probing_listing, repo_of);
    /// Whether the budget's state lock was free while the listing ran.
    static STATE_FREE_DURING_LISTING: Cell<Option<bool>> = const { Cell::new(None) };
}

/// A listing that records whether the state lock (which the count line takes
/// from async code) is free while `gh` would run.
fn lock_probing_listing(_: &Path) -> PrIndex {
    let free = LOCK_BUDGET.with(|b| b.state.try_lock().is_ok());
    STATE_FREE_DURING_LISTING.with(|c| c.set(Some(free)));
    PrIndex::from_json("[]", 1000)
}

/// #12640 r2: no lock the count line takes is held across the listing call.
#[test]
fn the_state_lock_is_free_while_a_listing_runs_12640() {
    let answer = LOCK_BUDGET.with(|b| b.state_for(Path::new("/r/a/wt"), "feat"));
    assert_eq!(answer, BranchPrState::NoPr);
    assert_eq!(
        STATE_FREE_DURING_LISTING.with(Cell::get),
        Some(true),
        "the state lock was held across the listing call"
    );
}
