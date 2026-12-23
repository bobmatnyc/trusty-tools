//! The open-PR gate's GitHub budget: one listing per repository, a cache, and
//! a stop on a refusal (#12640).
//!
//! Why: the orphan sweep asks the open-PR gate (#12339) about ~1100 worktrees
//! every 60 s, and the gate ran one `gh pr list --head <branch>` (GraphQL) per
//! branch. On 2026-12-04 that stream tripped GitHub's rate limit for the shared
//! account, and the daemon kept calling while refused.
//! What: [`PrLookupBudget::state_for`] answers the gate from one
//! `gh pr list --state open` listing per repository, reused for
//! [`INDEX_MAX_AGE`]. An open answer is cached per branch for [`OPEN_TTL`]. A
//! rate-limit refusal stops every lookup for its Retry-After, else
//! [`REFUSAL_BASE`], doubling per repeated refusal to [`REFUSAL_MAX`].
//! [`log_pr_lookup_counts`] writes one count line per pass.
//!
//! FAIL CLOSED: a refused, skipped, failed or truncated listing answers
//! `LookupFailed` or `Unknown`, and the gate keeps those trees. Only a listing
//! younger than [`INDEX_MAX_AGE`] can clear a tree; the cross-pass branch cache
//! holds open answers only, so a cached answer can only keep a tree.
//! Test: `worktree_open_pr_budget_tests`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::worktree_reclaim::{BranchPrState, PrIndex};
use super::worktree_repo_slug::repo_slug_for;

/// How long one repository's open-PR listing answers the gate.
///
/// Why: the sweep runs every 60 s, so one listing serves about one pass, and
/// an answer that clears a tree is never older than this.
pub(crate) const INDEX_MAX_AGE: Duration = Duration::from_secs(60);

/// How long a branch's open answer is reused across passes. It only keeps a
/// tree, so a stale one costs a later removal, never a wrong one.
pub(crate) const OPEN_TTL: Duration = Duration::from_secs(5 * 60);

/// The pause after a refusal that names no Retry-After (the issue's 60 s).
pub(crate) const REFUSAL_BASE: Duration = Duration::from_secs(60);

/// The longest pause a run of refusals doubles up to.
pub(crate) const REFUSAL_MAX: Duration = Duration::from_secs(15 * 60);

/// Rows one open listing asks for. A full page reads as truncated, and a
/// branch a truncated listing does not hold answers `Unknown` (kept).
const OPEN_INDEX_LIMIT: usize = 1000;

/// The ceiling on one open listing.
const OPEN_INDEX_TIMEOUT: Duration = Duration::from_secs(30);

/// The bulk lookup: one listing of a repository's open pull requests, asked
/// from a worktree of it. Production is [`open_pr_index`].
pub(crate) type OpenPrLister = fn(&Path) -> PrIndex;

/// The key that groups worktrees by repository. Production is `repo_slug_for`.
pub(crate) type RepoKey = fn(&Path) -> Result<String, String>;

/// What one pass's lookups cost (#12640).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LookupCounts {
    /// Listings sent to GitHub.
    pub(crate) made: u64,
    /// Answers served from a listing or open answer already held.
    pub(crate) cached: u64,
    /// Answers refused without asking: a refusal pause or no repository.
    pub(crate) skipped: u64,
}

/// A rate-limit refusal still in force.
struct Refusal {
    until: Instant,
    until_wall: SystemTime,
    reason: String,
}

#[derive(Default)]
struct BudgetState {
    /// Per repository: when its listing was fetched, and the listing.
    indexes: HashMap<String, (Instant, PrIndex)>,
    /// Per (repository, branch): until when the open answer holds, and the PR.
    open: HashMap<(String, String), (Instant, u64)>,
    refusal: Option<Refusal>,
    /// Consecutive refusals with no answered listing between them.
    strikes: u32,
    counts: LookupCounts,
}

/// The open-PR gate's lookup, under a call budget (#12640).
///
/// Why: see the module doc. A struct over injected function pointers, so the
/// tests drive it with fake listings and their own clock, and never reach `gh`.
/// What: a mutex over the listings, the open answers, the refusal pause and
/// the pass counts. #12640 r2: that mutex is never held across a listing
/// call; a per-repository fetch lock is, so concurrent asks for one repository
/// wait for that one call rather than send their own, and the count line never
/// waits on `gh`.
/// Test: `worktree_open_pr_budget_tests`.
pub(crate) struct PrLookupBudget {
    lister: OpenPrLister,
    repo_key: RepoKey,
    state: Mutex<BudgetState>,
    /// One lock per repository, held across that repository's listing call.
    fetching: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl PrLookupBudget {
    pub(crate) fn new(lister: OpenPrLister, repo_key: RepoKey) -> Self {
        Self {
            lister,
            repo_key,
            state: Mutex::new(BudgetState::default()),
            fetching: Mutex::new(HashMap::new()),
        }
    }

    /// Bookkeeping only, so a poisoned lock is taken rather than disabling the
    /// gate's lookups for the daemon's life.
    fn lock(&self) -> MutexGuard<'_, BudgetState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`state_for_at`](Self::state_for_at) at the current instant.
    pub(crate) fn state_for(&self, worktree: &Path, branch: &str) -> BranchPrState {
        self.state_for_at(worktree, branch, Instant::now())
    }

    /// The reap's lookup (#12640 r2): as [`state_for_at`](Self::state_for_at),
    /// but a listing only answers if it was taken at or after `since`.
    ///
    /// Why: an agent can open a PR and then end its session within the
    /// sweep's 60 s reuse window; a reap reading that older listing removed a
    /// tree with an open PR, the #12339 incident.
    /// What: an older listing is never read; a new one is fetched, and a
    /// refusal pause or a failed fetch answers `LookupFailed`, which keeps the
    /// tree. A cached open answer still answers, since it only keeps.
    /// Test: `a_reap_never_clears_from_a_listing_older_than_its_start_12640`.
    pub(crate) fn fresh_state_for_at(
        &self,
        worktree: &Path,
        branch: &str,
        since: Instant,
        now: Instant,
    ) -> BranchPrState {
        self.answer(worktree, branch, now, Some(since))
    }

    /// The pull-request state of `branch`, as the open-PR gate needs it
    /// (#12640).
    ///
    /// Why: the gate asks only "is a PR open on this branch?", and one listing
    /// of a repository's open PRs answers that for every branch of it.
    /// What: in order: no repository key answers `LookupFailed` (skipped); a
    /// cached open answer answers `Open` (cached); a refusal pause in force
    /// answers `LookupFailed` naming its end (skipped); a listing younger than
    /// [`INDEX_MAX_AGE`] answers from memory (cached); otherwise one new
    /// listing is fetched (made) and kept, failed or not, so a failing
    /// repository is asked once per [`INDEX_MAX_AGE`], not once per branch. A
    /// rate-limit refusal arms the pause. A branch absent from a complete open
    /// listing is `NoPr`; from a truncated one `Unknown`; from a failed one
    /// `LookupFailed`.
    /// Test: `one_listing_per_repo_answers_every_branch_of_a_pass_12640`,
    /// `an_open_answer_is_cached_across_passes_and_only_keeps_12640`,
    /// `a_rate_limit_refusal_stops_every_lookup_for_60s_12640`,
    /// `a_refusal_waits_out_its_retry_after_12640`,
    /// `a_failed_listing_is_asked_once_per_max_age_not_per_branch_12640`.
    pub(crate) fn state_for_at(
        &self,
        worktree: &Path,
        branch: &str,
        now: Instant,
    ) -> BranchPrState {
        self.answer(worktree, branch, now, None)
    }

    /// The shared body: `since` is `None` for the sweep's [`INDEX_MAX_AGE`]
    /// reuse, `Some` for the reap's fresh-listing rule.
    ///
    /// #12640 r2: the state lock is taken three times, briefly, and never
    /// across `gh`. The repository's fetch lock is held across the call, and
    /// the listing is re-checked under it, so asks that queued behind one call
    /// read its listing rather than send their own.
    fn answer(
        &self,
        worktree: &Path,
        branch: &str,
        now: Instant,
        since: Option<Instant>,
    ) -> BranchPrState {
        let repo = match (self.repo_key)(worktree) {
            Ok(repo) => repo,
            Err(reason) => {
                self.lock().counts.skipped += 1;
                return BranchPrState::LookupFailed { reason };
            }
        };
        let key = (repo.clone(), branch.to_string());
        if let Some(early) = self.lock().early_answer(&key, now) {
            return early;
        }
        let fetch_lock = Arc::clone(
            self.fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(repo.clone())
                .or_default(),
        );
        let _fetching = fetch_lock.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut st = self.lock();
            // A call this ask queued behind may have armed a refusal pause.
            if let Some(skipped) = st.refusal_answer(now) {
                return skipped;
            }
            let usable = st.indexes.get(&repo).filter(|(at, _)| match since {
                Some(since) => *at >= since,
                None => now.saturating_duration_since(*at) < INDEX_MAX_AGE,
            });
            if let Some((_, index)) = usable {
                let answer = index.state_for(Some(branch));
                st.counts.cached += 1;
                st.remember_open(key, &answer, now);
                return answer;
            }
            st.counts.made += 1;
        }
        // #12640 r2: no state lock held across the `gh` subprocess.
        let index = (self.lister)(worktree);
        let answer = index.state_for(Some(branch));
        let mut st = self.lock();
        st.note_listing(&repo, &index, now);
        st.indexes.insert(repo, (now, index));
        st.remember_open(key, &answer, now);
        answer
    }

    /// The counts since the last call, reset to zero.
    pub(crate) fn take_counts(&self) -> LookupCounts {
        std::mem::take(&mut self.lock().counts)
    }

    /// The one count line a pass writes (#12640). Silent when the pass asked
    /// nothing.
    pub(crate) fn log_counts(&self, pass: &str) {
        let LookupCounts {
            made,
            cached,
            skipped,
        } = self.take_counts();
        if made + cached + skipped == 0 {
            return;
        }
        tracing::info!(
            made,
            cached,
            skipped,
            "{pass}: pull-request lookups — {made} made, {cached} cached, {skipped} skipped (#12640)"
        );
    }
}

impl BudgetState {
    /// A cached open answer (cached), or the refusal pause's refusal (skipped).
    fn early_answer(&mut self, key: &(String, String), now: Instant) -> Option<BranchPrState> {
        if let Some(&(until, pr)) = self.open.get(key)
            && now < until
        {
            self.counts.cached += 1;
            return Some(BranchPrState::Open { pr });
        }
        self.refusal_answer(now)
    }

    /// `LookupFailed` while a refusal pause is in force (skipped); clears an
    /// expired one.
    fn refusal_answer(&mut self, now: Instant) -> Option<BranchPrState> {
        let refusal = self.refusal.as_ref()?;
        if now >= refusal.until {
            self.refusal = None;
            return None;
        }
        let reason = format!(
            "GitHub refused the pull-request lookup ({}); no lookups until {}, so \
             this was not asked (#12640)",
            refusal.reason,
            format_local(refusal.until_wall)
        );
        self.counts.skipped += 1;
        Some(BranchPrState::LookupFailed { reason })
    }

    /// Cache an open answer for [`OPEN_TTL`]; any other answer is not cached.
    fn remember_open(&mut self, key: (String, String), answer: &BranchPrState, now: Instant) {
        if let BranchPrState::Open { pr } = *answer {
            self.open.retain(|_, (until, _)| now < *until);
            self.open.insert(key, (now + OPEN_TTL, pr));
        }
    }

    /// Fold one new listing into the refusal record.
    ///
    /// Why: GitHub counts refused calls too, and continued calls while limited
    /// risk a ban, so a refusal stops every lookup, not only this repository's.
    /// What: a listing that failed with a rate-limit refusal arms the pause
    /// for its Retry-After (or reset epoch), else [`REFUSAL_BASE`] doubled per
    /// consecutive refusal up to [`REFUSAL_MAX`]. Any other outcome clears the
    /// strikes.
    fn note_listing(&mut self, repo: &str, index: &PrIndex, now: Instant) {
        let Some(reason) = index.failure().map(str::to_string) else {
            self.strikes = 0;
            return;
        };
        let Some(hit) = crate::core::gh_rate_limit::classify_any(&anyhow::anyhow!("{reason}"))
        else {
            self.strikes = 0;
            return;
        };
        self.strikes = self.strikes.saturating_add(1);
        let wait = refusal_wait(&reason, hit.reset_epoch, self.strikes);
        tracing::warn!(
            repo = %repo,
            reason = %reason,
            secs = wait.as_secs(),
            "open-PR gate: GitHub refused the pull-request listing — no lookups for {}s (#12640)",
            wait.as_secs()
        );
        self.refusal = Some(Refusal {
            until: now + wait,
            until_wall: SystemTime::now() + wait,
            reason,
        });
    }
}

/// How long to stop after a refusal (#12640).
///
/// What: a `Retry-After: <secs>` in the refusal text wins; else a reset epoch
/// still ahead; else [`REFUSAL_BASE`] doubled per strike past the first,
/// capped at [`REFUSAL_MAX`]. Never zero.
/// Test: `a_refusal_waits_out_its_retry_after_12640`,
/// `a_rate_limit_refusal_stops_every_lookup_for_60s_12640`.
pub(crate) fn refusal_wait(reason: &str, reset_epoch: Option<u64>, strikes: u32) -> Duration {
    if let Some(secs) = retry_after_secs(reason) {
        return Duration::from_secs(secs.max(1));
    }
    let unix_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Some(reset) = reset_epoch.filter(|r| *r > unix_now) {
        return Duration::from_secs(reset - unix_now);
    }
    let steps = strikes.saturating_sub(1).min(16);
    REFUSAL_BASE.saturating_mul(1u32 << steps).min(REFUSAL_MAX)
}

/// The seconds a `Retry-After` in `text` names, if any.
fn retry_after_secs(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("retry-after")?;
    let digits: String = lower[at + "retry-after".len()..]
        .trim_start_matches([':', ' ', '='])
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// A wall-clock time an operator can compare with the log line's own stamp.
fn format_local(at: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(at)
        .format("%H:%M:%S %Z")
        .to_string()
}

/// One listing of the open pull requests of `worktree`'s repository.
fn open_pr_index(worktree: &Path) -> PrIndex {
    PrIndex::from_gh_listing(worktree, "open", OPEN_INDEX_LIMIT, OPEN_INDEX_TIMEOUT)
}

/// The one process-wide budget the production gate asks through.
///
/// Why: the orphan sweep, the reap and the prune route all ask the gate, and
/// GitHub's limit is per account, so one budget serves the whole daemon.
fn shared() -> &'static PrLookupBudget {
    static BUDGET: OnceLock<PrLookupBudget> = OnceLock::new();
    BUDGET.get_or_init(|| PrLookupBudget::new(open_pr_index, repo_slug_for))
}

/// The open-PR gate's production lookup (#12640): the shared budget's answer.
/// Test: `the_gate_keeps_a_tree_when_the_listing_is_refused_or_skipped_12640`.
pub(crate) fn budgeted_pr_state(worktree: &Path, branch: &str) -> BranchPrState {
    shared().state_for(worktree, branch)
}

/// The reap's production lookup (#12640 r2): the shared budget, reading only
/// a listing taken after this call began.
/// Test: `a_reap_never_clears_from_a_listing_older_than_its_start_12640`.
pub(crate) fn fresh_pr_state(worktree: &Path, branch: &str) -> BranchPrState {
    let now = Instant::now();
    shared().fresh_state_for_at(worktree, branch, now, now)
}

/// Write the shared budget's count line for `pass` (#12640).
pub(crate) fn log_pr_lookup_counts(pass: &str) {
    shared().log_counts(pass);
}

#[cfg(test)]
#[path = "worktree_open_pr_budget_tests.rs"]
mod worktree_open_pr_budget_tests;
