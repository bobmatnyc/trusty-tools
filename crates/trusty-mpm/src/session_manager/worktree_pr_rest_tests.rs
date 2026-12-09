//! Tests for the reclaim survey's REST pull-request listing (#12640).
//!
//! Every page call here is a fake `fn` pointer that logs `(repo, page)` in a
//! thread-local, so no test reaches `gh` or the network, and parallel tests
//! never share a log. The repository key is the worktree path's parent
//! directory name, so `/r/a/wt1` and `/r/a/wt2` are two worktrees of repo `a`.
//! Test: this file.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{REST_PAGE_SIZE, RestPrIndexer, rest_page_args};
use crate::session_manager::worktree_open_pr_budget::{INDEX_MAX_AGE, LookupCounts, REFUSAL_BASE};
use crate::session_manager::worktree_reclaim::BranchPrState;

thread_local! {
    /// Every page asked for, in order: `(repo, page)`.
    static PAGES: RefCell<Vec<(String, u32)>> = const { RefCell::new(Vec::new()) };
}

fn pages() -> Vec<(String, u32)> {
    PAGES.with(|p| p.borrow().clone())
}

fn log_page(repo: &str, page: u32) {
    PAGES.with(|p| p.borrow_mut().push((repo.to_string(), page)));
}

fn repo_of(path: &Path) -> Result<String, String> {
    path.parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "no repository (fixture)".to_string())
}

fn wt(repo: &str, name: &str) -> PathBuf {
    PathBuf::from(format!("/r/{repo}/{name}"))
}

/// A page of `n` rows numbered from `first`: row `k` is branch `b<k>`; PR 1 is
/// merged, PR 2 open, every other closed.
fn page_of(first: usize, n: usize) -> String {
    let rows: Vec<String> = (first..first + n)
        .map(|k| {
            let state = match k {
                1 => "MERGED",
                2 => "OPEN",
                _ => "CLOSED",
            };
            format!(
                r#"{{"number":{k},"headRefName":"b{k}","state":"{state}","isCrossRepository":false}}"#
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

/// Two pages: one full, one of 30 rows — 130 pull requests.
fn two_pages(_: &Path, repo: &str, page: u32, _: Duration) -> Result<String, String> {
    log_page(repo, page);
    match page {
        1 => Ok(page_of(1, REST_PAGE_SIZE)),
        2 => Ok(page_of(REST_PAGE_SIZE + 1, 30)),
        _ => Ok("[]".to_string()),
    }
}

const REFUSED: &str = "`gh` exited 1: gh: API rate limit exceeded for user ID 1234. (HTTP 403)";

fn refused(_: &Path, repo: &str, page: u32, _: Duration) -> Result<String, String> {
    log_page(repo, page);
    Err(REFUSED.to_string())
}

/// Page 1 answers in full; page 2 is refused.
fn refused_on_page_two(_: &Path, repo: &str, page: u32, _: Duration) -> Result<String, String> {
    log_page(repo, page);
    match page {
        1 => Ok(page_of(1, REST_PAGE_SIZE)),
        _ => Err(REFUSED.to_string()),
    }
}

fn auth_failure(_: &Path, repo: &str, page: u32, _: Duration) -> Result<String, String> {
    log_page(repo, page);
    Err("`gh` exited 4: To get started with GitHub CLI, please run:  gh auth login".to_string())
}

const BUDGET: Duration = Duration::from_secs(60);

/// 🔴 #12640: N branches of one repository cost one listing — its pages — and
/// no call per branch.
///
/// Fails on `origin/main`: there is no listing; a branch the bulk index could
/// not answer cost its own `gh pr list --head` call.
#[test]
fn n_branches_in_one_repo_cost_one_listing_plus_its_pages_12640() {
    let rest = RestPrIndexer::new(two_pages, repo_of);
    let now = Instant::now();
    let mut answers = Vec::new();
    for k in [1usize, 2, 3, 130, 131] {
        let index = rest.index_at(&wt("a", &format!("wt{k}")), BUDGET, None, now);
        answers.push(index.state_for(Some(&format!("b{k}"))));
    }
    assert_eq!(pages(), vec![("a".to_string(), 1), ("a".to_string(), 2)]);
    assert_eq!(answers[0], BranchPrState::Merged { pr: 1 });
    assert_eq!(answers[1], BranchPrState::Open { pr: 2 });
    assert_eq!(answers[2], BranchPrState::ClosedUnmerged { pr: 3 });
    assert_eq!(answers[3], BranchPrState::ClosedUnmerged { pr: 130 });
    // A short last page makes the listing complete, so an absent branch is NoPr.
    assert_eq!(answers[4], BranchPrState::NoPr);
    assert_eq!(
        rest.take_counts(),
        LookupCounts {
            made: 1,
            cached: 4,
            skipped: 0
        }
    );
}

/// 🔴 #12640: a refusal on the first page stops the survey — no further page,
/// no other repository, and no other GitHub call — until the pause ends.
///
/// Fails on `origin/main`: every branch was asked again after a refusal.
#[test]
fn a_refusal_on_the_first_page_stops_every_later_call_12640() {
    let rest = RestPrIndexer::new(refused, repo_of);
    let now = Instant::now();
    let first = rest.index_at(&wt("a", "wt1"), BUDGET, None, now);
    assert!(matches!(
        first.state_for(Some("b1")),
        BranchPrState::LookupFailed { .. }
    ));
    for repo in ["a", "b", "c"] {
        let later = rest.index_at(&wt(repo, "wt9"), BUDGET, Some(now), now);
        let BranchPrState::LookupFailed { reason } = later.state_for(Some("b9")) else {
            panic!("a paused survey must block");
        };
        assert!(reason.contains("not asked"), "{reason}");
    }
    assert!(
        rest.refusal_at(now).is_some(),
        "other survey calls stop too"
    );
    assert_eq!(pages(), vec![("a".to_string(), 1)], "one call, then none");
    // After the pause (60 s with no Retry-After), the listing is asked again.
    let after = now + REFUSAL_BASE + Duration::from_secs(1);
    rest.index_at(&wt("b", "wt1"), BUDGET, None, after);
    assert_eq!(pages().len(), 2);
}

/// 🔴 #12640 failure path: a refusal on a later page ends the listing at that
/// page, discards the partial rows, and blocks every branch.
#[test]
fn a_refusal_mid_listing_stops_at_that_page_12640() {
    let rest = RestPrIndexer::new(refused_on_page_two, repo_of);
    let now = Instant::now();
    let index = rest.index_at(&wt("a", "wt1"), BUDGET, None, now);
    assert_eq!(pages(), vec![("a".to_string(), 1), ("a".to_string(), 2)]);
    // Row 1 was on the answered page, but a failed listing answers nothing.
    assert!(matches!(
        index.state_for(Some("b1")),
        BranchPrState::LookupFailed { .. }
    ));
    assert!(rest.refusal_at(now).is_some());
}

/// #12640 failure path: a listing that fails for another reason (auth) is
/// kept for its max age, so its branches cost no call each — and it does not
/// pause other repositories.
#[test]
fn a_failed_listing_is_reused_not_retried_per_branch_12640() {
    let rest = RestPrIndexer::new(auth_failure, repo_of);
    let now = Instant::now();
    for k in 0..10 {
        let index = rest.index_at(&wt("a", &format!("wt{k}")), BUDGET, None, now);
        let BranchPrState::LookupFailed { reason } = index.state_for(Some("b1")) else {
            panic!("a failed listing must block");
        };
        assert!(reason.contains("gh auth login"), "{reason}");
    }
    assert_eq!(pages().len(), 1);
    assert!(
        rest.refusal_at(now).is_none(),
        "an auth failure is no refusal"
    );
    rest.index_at(&wt("b", "wt1"), BUDGET, None, now);
    assert_eq!(pages().len(), 2);
    // Past its max age the listing is asked again.
    rest.index_at(&wt("a", "wt1"), BUDGET, None, now + INDEX_MAX_AGE);
    assert_eq!(pages().len(), 3);
}

/// #12640: the survey's bulk index and its pre-delete re-check take a listing
/// of their own; neither reads one taken before it began.
#[test]
fn a_fresh_ask_never_reads_a_listing_older_than_its_start_12640() {
    let rest = RestPrIndexer::new(two_pages, repo_of);
    let then = Instant::now();
    rest.index_at(&wt("a", "wt1"), BUDGET, None, then);
    let later = then + Duration::from_secs(1);
    rest.index_at(&wt("a", "wt1"), BUDGET, Some(later), later);
    assert_eq!(pages().len(), 4, "two listings of two pages each");
}

/// #12640: another survey call's rate-limit refusal pauses the listing too;
/// a non-rate-limit failure does not.
#[test]
fn another_calls_refusal_pauses_the_listing_12640() {
    let rest = RestPrIndexer::new(two_pages, repo_of);
    let now = Instant::now();
    rest.note_failure_at("`gh` exited 1: some other failure", now);
    assert!(rest.refusal_at(now).is_none());
    rest.note_failure_at(REFUSED, now);
    let index = rest.index_at(&wt("a", "wt1"), BUDGET, None, now);
    assert!(matches!(
        index.state_for(Some("b1")),
        BranchPrState::LookupFailed { .. }
    ));
    assert!(pages().is_empty(), "no page asked while paused");
}

/// #12640: a page that ran out of time before its first row is a failed
/// listing; one that ran out after a page is incomplete, so an absent branch
/// is `Unknown`, never `NoPr`.
#[test]
fn a_listing_cut_short_never_reads_absent_as_no_pr_12640() {
    let rest = RestPrIndexer::new(two_pages, repo_of);
    let index = rest.index_at(&wt("a", "wt1"), Duration::ZERO, None, Instant::now());
    assert!(matches!(
        index.state_for(Some("b1")),
        BranchPrState::LookupFailed { .. }
    ));
    assert!(pages().is_empty(), "no page sent with no time left");

    let slow = RestPrIndexer::new(slow_full_page, repo_of);
    let index = slow.index_at(
        &wt("a", "wt1"),
        Duration::from_millis(20),
        None,
        Instant::now(),
    );
    assert_eq!(pages().len(), 1, "the deadline ends the listing");
    assert_eq!(index.state_for(Some("b1")), BranchPrState::Merged { pr: 1 });
    assert_eq!(index.state_for(Some("b-absent")), BranchPrState::Unknown);
}

/// Every page full, and slower than the 20 ms budget above.
fn slow_full_page(_: &Path, repo: &str, page: u32, _: Duration) -> Result<String, String> {
    log_page(repo, page);
    std::thread::sleep(Duration::from_millis(40));
    Ok(page_of(1, REST_PAGE_SIZE))
}

/// The production argv: REST, not GraphQL, naming the repository and page; an
/// enterprise slug names its host.
#[test]
fn rest_page_argv_names_the_repository_and_page_12640() {
    let args = rest_page_args("bobmatnyc/trusty-tools", 3);
    assert_eq!(args[0], "api");
    assert!(
        args[1].starts_with("repos/bobmatnyc/trusty-tools/pulls?state=all"),
        "{args:?}"
    );
    assert!(args[1].ends_with("&page=3"), "{args:?}");
    assert!(
        !args.iter().any(|a| a == "graphql" || a == "pr"),
        "{args:?}"
    );
    let ghe = rest_page_args("ghe.example.com/org/repo", 1);
    assert_eq!(&ghe[..3], ["api", "--hostname", "ghe.example.com"]);
    assert!(ghe[3].starts_with("repos/org/repo/pulls?"), "{ghe:?}");
}
