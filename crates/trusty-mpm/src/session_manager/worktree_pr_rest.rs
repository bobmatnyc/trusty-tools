//! The reclaim survey's pull-request listing: one paginated REST listing per
//! repository, stopped at the first GitHub refusal (#12640).
//!
//! Why: the survey resolved a branch its bulk index could not answer with its
//! own `gh pr list --head <branch>` (GraphQL), one call per branch. When the
//! bulk call was refused for a rate limit, every branch then asked again and
//! was refused again: 63 refusals on 2026-12-09 on the installed daemon, three
//! in six seconds on three branches.
//! What: [`RestPrIndexer::index_at`] lists a repository's pull requests with
//! `gh api repos/<repo>/pulls?state=all`, one page per call, newest first, and
//! keeps the listing for [`INDEX_MAX_AGE`]. A rate-limit refusal on any page
//! ends the listing at that page and arms a process-wide pause (Retry-After,
//! else the open-PR budget's back-off); while it holds, no listing and no other
//! survey call is sent. [`pr_state_for_branch`] answers one branch from the
//! listing, so a branch costs no call of its own.
//!
//! FAIL CLOSED: a refused, skipped or failed listing answers `LookupFailed`; a
//! listing the deadline cut short, or whose `Link` next-page signal could not
//! be read, is incomplete, so an absent branch answers `Unknown`. Both keep
//! the tree. Only a page with no `rel="next"` completes a listing.
//! Test: `worktree_pr_rest_tests`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::worktree_open_pr_budget::{INDEX_MAX_AGE, LookupCounts, RepoKey, refusal_wait};
use super::worktree_reclaim::{BranchPrState, PrIndex};
use super::worktree_reclaim_budget::RECLAIM_INDEX_TIMEOUT;
use super::worktree_reclaim_gh::{gh_command, resolve_daemon_gh_env, run_with_timeout};
use super::worktree_reclaim_gh_gate as gh_gate;
use super::worktree_repo_slug::repo_slug_for;

/// Rows one REST page holds; GitHub's maximum.
pub(crate) const REST_PAGE_SIZE: usize = 100;

/// The most pages one listing reads (10 000 pull requests). A listing that
/// reaches it is incomplete, so a branch it does not hold answers `Unknown`.
pub(crate) const REST_MAX_PAGES: u32 = 100;

/// One page of a repository's pull requests as `gh api --include` prints it:
/// the response headers, a blank line, then a JSON array in the
/// `PR_JSON_FIELDS` shape. Arguments: the registry root, the `[host/]owner/repo`
/// slug, the 1-based page, and the page's time bound. Production is
/// [`gh_rest_page`].
pub(crate) type PageFetch = fn(&Path, &str, u32, Duration) -> Result<String, String>;

/// The `--jq` filter that turns one REST page into the `gh pr list --json`
/// row shape `PrIndex::from_json` reads. A merged pull request is `closed` with
/// a `merged_at`; a head repository that differs from the base (or is gone)
/// is a fork, which `from_json` skips.
const REST_ROWS_JQ: &str = r#"[.[] | {number, headRefName: .head.ref, state: (if .merged_at != null then "MERGED" elif .state == "open" then "OPEN" else "CLOSED" end), isCrossRepository: ((.head.repo.full_name // "") != (.base.repo.full_name // ""))}]"#;

/// A rate-limit refusal still in force.
struct Refusal {
    until: Instant,
    until_wall: SystemTime,
    reason: String,
}

#[derive(Default)]
struct RestState {
    /// Per repository: when its listing was taken, and the listing.
    listings: HashMap<String, (Instant, PrIndex)>,
    refusal: Option<Refusal>,
    /// Consecutive refusals with no answered call between them.
    strikes: u32,
    counts: LookupCounts,
}

/// The survey's pull-request listings, under one refusal pause (#12640).
///
/// Why: see the module doc. Function pointers for the page call and the
/// repository key, so tests count calls and never reach `gh`.
/// What: a state mutex (listings, pause, counts) never held across `gh`. Two
/// concurrent listings of one repository share each page's subprocess through
/// the #6867 gate, which joins an identical call in flight.
/// Test: `worktree_pr_rest_tests`.
pub(crate) struct RestPrIndexer {
    fetch: PageFetch,
    repo_key: RepoKey,
    state: Mutex<RestState>,
}

impl RestPrIndexer {
    pub(crate) fn new(fetch: PageFetch, repo_key: RepoKey) -> Self {
        Self {
            fetch,
            repo_key,
            state: Mutex::new(RestState::default()),
        }
    }

    /// Bookkeeping only, so a poisoned lock is taken rather than disabling the
    /// survey's lookups for the daemon's life.
    fn lock(&self) -> MutexGuard<'_, RestState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pull-request index of `root`'s repository (#12640).
    ///
    /// Why: one listing answers every branch of a repository, so the survey
    /// never asks GitHub about a single branch.
    /// What: in order: no repository key answers a failed index (skipped); a
    /// refusal pause in force answers a failed index naming its end (skipped);
    /// a listing taken at or after `since` (or, with no `since`, younger than
    /// [`INDEX_MAX_AGE`]) answers from memory (cached); otherwise one listing
    /// is made, page by page under `timeout`, and kept, failed or not. A
    /// refusal on any page stops the listing there and arms the pause.
    /// Test: `n_branches_in_one_repo_cost_one_listing_plus_its_pages_12640`,
    /// `a_refusal_on_the_first_page_stops_every_later_call_12640`,
    /// `a_refusal_mid_listing_stops_at_that_page_12640`,
    /// `a_failed_listing_is_reused_not_retried_per_branch_12640`,
    /// `a_fresh_ask_never_reads_a_listing_older_than_its_start_12640`.
    pub(crate) fn index_at(
        &self,
        root: &Path,
        timeout: Duration,
        since: Option<Instant>,
        now: Instant,
    ) -> PrIndex {
        let repo = match (self.repo_key)(root) {
            Ok(repo) => repo,
            Err(reason) => {
                self.lock().counts.skipped += 1;
                return PrIndex::unavailable_because(reason);
            }
        };
        {
            let mut st = self.lock();
            if let Some(reason) = st.refusal_reason(now) {
                st.counts.skipped += 1;
                return PrIndex::unavailable_because(reason);
            }
            let usable = st.listings.get(&repo).filter(|(at, _)| match since {
                Some(since) => *at >= since,
                None => now.saturating_duration_since(*at) < INDEX_MAX_AGE,
            });
            if let Some((_, index)) = usable {
                let index = index.clone();
                st.counts.cached += 1;
                return index;
            }
            st.counts.made += 1;
        }
        // #12640: no state lock held across the `gh` subprocesses.
        let index = self.list(root, &repo, timeout);
        let mut st = self.lock();
        st.note_listing(&repo, &index, now);
        st.listings.insert(repo, (now, index.clone()));
        index
    }

    /// One listing: pages until a page with no `Link: rel="next"` (complete), a
    /// page whose next-page signal is missing or garbled, the page cap or the
    /// deadline (incomplete), or the first failed page (failed).
    /// Test: `a_short_page_with_a_next_link_does_not_end_the_listing_12640`,
    /// `a_missing_or_garbled_next_page_signal_reads_absent_as_unknown_12640`,
    /// `a_listing_cut_short_never_reads_absent_as_no_pr_12640`.
    fn list(&self, root: &Path, repo: &str, timeout: Duration) -> PrIndex {
        let deadline = Instant::now() + timeout;
        let mut rows: Vec<serde_json::Value> = Vec::new();
        for page in 1..=REST_MAX_PAGES {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return truncated_index(rows, page, repo);
            }
            let raw = match (self.fetch)(root, repo, page, left) {
                Ok(raw) => raw,
                // #12640: the first failed page ends the listing; no later page
                // is asked, and the caller arms the pause on a refusal.
                Err(reason) => {
                    tracing::warn!(
                        root = %root.display(),
                        repo = %repo,
                        page,
                        reason = %reason,
                        "worktree-reclaim: the pull-request listing failed — every branch \
                         of this repository will block (#12640)"
                    );
                    return PrIndex::unavailable_because(format!(
                        "{reason} (repository searched: {repo})"
                    ));
                }
            };
            let (next, body) = split_include(&raw);
            let Ok(page_rows) = serde_json::from_str::<Vec<serde_json::Value>>(body) else {
                return PrIndex::unavailable_because(format!(
                    "`gh api` page {page} of {repo}'s pull requests is not the expected JSON"
                ));
            };
            rows.extend(page_rows);
            // #12640: GitHub's `Link` header, not the page size, says whether
            // the listing is complete; an unreadable signal fails closed.
            match next {
                NextPage::Last => return PrIndex::from_json(&rows_json(&rows), usize::MAX),
                NextPage::More => {}
                NextPage::Unknown => return truncated_index(rows, page + 1, repo),
            }
        }
        truncated_index(rows, REST_MAX_PAGES + 1, repo)
    }

    /// The refusal reason in force, if any, for a caller about to ask GitHub
    /// something else (#12640). Counts the call as skipped.
    pub(crate) fn refusal_at(&self, now: Instant) -> Option<String> {
        let mut st = self.lock();
        let reason = st.refusal_reason(now)?;
        st.counts.skipped += 1;
        Some(reason)
    }

    /// Fold another survey call's failure into the pause: a rate-limit refusal
    /// arms it, as a refused listing does (#12640).
    pub(crate) fn note_failure_at(&self, reason: &str, now: Instant) {
        self.lock().note_refusal(reason, now);
    }

    /// The counts since the last call, reset to zero.
    pub(crate) fn take_counts(&self) -> LookupCounts {
        std::mem::take(&mut self.lock().counts)
    }
}

impl RestState {
    /// The skip reason while a refusal pause is in force; clears an expired one.
    fn refusal_reason(&mut self, now: Instant) -> Option<String> {
        let refusal = self.refusal.as_ref()?;
        if now >= refusal.until {
            self.refusal = None;
            return None;
        }
        let until = chrono::DateTime::<chrono::Local>::from(refusal.until_wall)
            .format("%H:%M:%S %Z")
            .to_string();
        Some(format!(
            "GitHub refused a pull-request lookup ({}); no lookups until {until}, so this \
             was not asked (#12640)",
            refusal.reason
        ))
    }

    /// A listing's failure, if it was a refusal, arms the pause; an answer
    /// clears the strikes.
    fn note_listing(&mut self, repo: &str, index: &PrIndex, now: Instant) {
        match index.failure() {
            Some(reason) => {
                let reason = reason.to_string();
                if self.note_refusal(&reason, now) {
                    tracing::warn!(
                        repo = %repo,
                        "worktree-reclaim: GitHub refused the pull-request listing — \
                         no survey lookups until the pause ends (#12640)"
                    );
                }
            }
            None => self.strikes = 0,
        }
    }

    /// Arm the pause for a rate-limit refusal; `false` for any other failure.
    fn note_refusal(&mut self, reason: &str, now: Instant) -> bool {
        let Some(hit) = crate::core::gh_rate_limit::classify_any(&anyhow::anyhow!("{reason}"))
        else {
            return false;
        };
        self.strikes = self.strikes.saturating_add(1);
        let wait = refusal_wait(reason, hit.reset_epoch, self.strikes);
        self.refusal = Some(Refusal {
            until: now + wait,
            until_wall: SystemTime::now() + wait,
            reason: reason.to_string(),
        });
        true
    }
}

/// Whether GitHub names a page after this one (#12640).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextPage {
    /// The `Link` header names `rel="next"`.
    More,
    /// The headers were read and name no next page: the listing is complete.
    Last,
    /// No header block, no header end, or a garbled `Link`: completeness is
    /// not known, so an absent branch must answer `Unknown`.
    Unknown,
}

/// Split `gh api --include` output into its next-page signal and its body.
/// Output that does not open with an HTTP status line is all body, `Unknown`.
fn split_include(raw: &str) -> (NextPage, &str) {
    if !raw.starts_with("HTTP/") {
        return (NextPage::Unknown, raw);
    }
    let mut offset = 0;
    let mut links = Vec::new();
    for line in raw.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return (next_from_links(&links), &raw[offset..]);
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("link")
        {
            links.push(value.trim());
        }
    }
    (NextPage::Unknown, "")
}

/// The next-page signal of the `Link` header values: no `Link` is the last
/// page; any entry that is not `<url>; rel="..."` makes it `Unknown`.
fn next_from_links(links: &[&str]) -> NextPage {
    let mut more = false;
    for entry in links.iter().flat_map(|l| l.split(',')) {
        let entry = entry.trim();
        let Some(params) = entry.strip_prefix('<').and_then(|e| e.split_once('>')) else {
            return NextPage::Unknown;
        };
        let rel = params.1.split(';').find_map(|p| {
            let (key, value) = p.trim().split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("rel")
                .then(|| value.trim().trim_matches('"'))
        });
        let Some(rel) = rel else {
            return NextPage::Unknown;
        };
        more |= rel.split_ascii_whitespace().any(|r| r == "next");
    }
    if more { NextPage::More } else { NextPage::Last }
}

/// The rows as the JSON array `PrIndex::from_json` reads.
fn rows_json(rows: &[serde_json::Value]) -> String {
    serde_json::Value::Array(rows.to_vec()).to_string()
}

/// An index of the rows read before the deadline or the page cap: incomplete,
/// so an absent branch answers `Unknown`. No row at all is a failed listing.
fn truncated_index(rows: Vec<serde_json::Value>, next_page: u32, repo: &str) -> PrIndex {
    if rows.is_empty() {
        return PrIndex::unavailable_because(format!(
            "the pull-request listing of {repo} ran out of time before its first page"
        ));
    }
    tracing::info!(
        repo = %repo,
        pages = next_page - 1,
        "worktree-reclaim: the pull-request listing stopped before its last page (#12640)"
    );
    // `from_json` reads a reply holding exactly `limit` rows as truncated.
    PrIndex::from_json(&rows_json(&rows), rows.len())
}

/// One REST page of `repo`'s pull requests through `gh api`, newest first.
///
/// What: `gh api [--hostname <host>] repos/<owner>/<repo>/pulls?state=all&...`
/// with [`REST_ROWS_JQ`] and `--include`, through the #6867 hang gate under a key naming the
/// page, with the daemon's resolved `gh` identity (#6623).
/// Test: `rest_page_argv_names_the_repository_and_page_12640`.
fn gh_rest_page(root: &Path, repo: &str, page: u32, timeout: Duration) -> Result<String, String> {
    gh_gate::shared()
        .poll(root, &format!("rest-pulls:{repo}:{page}"), || {
            let gh_env = resolve_daemon_gh_env(root, repo)?;
            let identity = gh_env.describe();
            let mut cmd = gh_command(root, &gh_env);
            cmd.args(rest_page_args(repo, page));
            run_with_timeout(cmd, timeout).map_err(|f| f.with_identity(identity))
        })
        .map_err(|f| f.to_string())
}

/// The `gh` arguments for one page; a `host/owner/repo` slug names its host.
pub(crate) fn rest_page_args(repo: &str, page: u32) -> Vec<String> {
    let mut args = vec!["api".to_string()];
    let path_repo = match repo.split('/').collect::<Vec<_>>().as_slice() {
        [host, owner, name] => {
            args.extend(["--hostname".to_string(), (*host).to_string()]);
            format!("{owner}/{name}")
        }
        _ => repo.to_string(),
    };
    args.push(format!(
        "repos/{path_repo}/pulls?state=all&sort=created&direction=desc\
         &per_page={REST_PAGE_SIZE}&page={page}"
    ));
    args.extend(["--jq".to_string(), REST_ROWS_JQ.to_string()]);
    // #12640: `--include` prints the headers, whose `Link` names the next page.
    args.push("--include".to_string());
    args
}

/// The one process-wide indexer: GitHub's limit is per account.
fn shared() -> &'static RestPrIndexer {
    static INDEXER: OnceLock<RestPrIndexer> = OnceLock::new();
    INDEXER.get_or_init(|| RestPrIndexer::new(gh_rest_page, repo_slug_for))
}

/// A listing of `root`'s repository taken by this call, bounded by `timeout`
/// (#12640). The survey's bulk index and its pre-delete re-check use it.
pub(crate) fn fresh_rest_index(root: &Path, timeout: Duration) -> PrIndex {
    let now = Instant::now();
    shared().index_at(root, timeout, Some(now), now)
}

/// A listing of `root`'s repository no older than [`INDEX_MAX_AGE`], bounded
/// by `timeout` when a new one is needed (#12640). The disk view uses it.
pub(crate) fn recent_rest_index(root: &Path, timeout: Duration) -> PrIndex {
    shared().index_at(root, timeout, None, Instant::now())
}

/// The pull-request state of one branch, read from its repository's listing
/// (#2919, #6561, #12640).
///
/// Why: a branch the survey's index could not answer used to cost its own
/// GraphQL call; it now reads the same listing, so it costs none once the
/// repository has been listed.
/// What: [`recent_rest_index`]'s answer for `branch`. A root whose repository
/// cannot be established answers `LookupFailed` naming why (#7057).
/// Test: `pr_state_for_branch_reports_a_failed_call_as_lookup_failed`,
/// `an_unresolvable_repository_blocks_instead_of_answering`.
pub(crate) fn pr_state_for_branch(root: &Path, branch: &str) -> BranchPrState {
    recent_rest_index(root, RECLAIM_INDEX_TIMEOUT).state_for(Some(branch))
}

/// The refusal in force for the survey's GitHub calls, if any (#12640).
pub(crate) fn github_refusal() -> Option<String> {
    shared().refusal_at(Instant::now())
}

/// Report another survey call's failure, so a rate-limit refusal pauses every
/// later call (#12640).
pub(crate) fn note_github_failure(reason: &str) {
    shared().note_failure_at(reason, Instant::now());
}

/// Write the survey's one count line for `pass` (#12640). Silent when the
/// pass asked nothing.
pub(crate) fn log_rest_lookup_counts(pass: &str) {
    let LookupCounts {
        made,
        cached,
        skipped,
    } = shared().take_counts();
    if made + cached + skipped == 0 {
        return;
    }
    tracing::info!(
        made,
        cached,
        skipped,
        "{pass}: pull-request listings — {made} made, {cached} cached, {skipped} skipped (#12640)"
    );
}

#[cfg(test)]
#[path = "worktree_pr_rest_tests.rs"]
mod worktree_pr_rest_tests;
