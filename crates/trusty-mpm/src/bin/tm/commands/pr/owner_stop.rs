//! `tm pr open` stops on an issue another session owns (#8250).
//!
//! Why: the rule checks ownership again directly before a PR is opened.
//! What: [`refused`] checks every issue the PR implements or closes, just
//! before the first `gh` write. Anything but free or mine refuses, and so does
//! a PR that names no issue.
//! Test: `owner_stop_tests.rs`.

use trusty_mpm::core::session_pause_pr::SESSIONS_PREFIX;

use super::metadata::{LinkedIssue, branch_issues, hash_numbers, implemented_issues};
use super::open::{Preflight, RealPreflight, diff_head, head_branch};
use crate::cli::PrOpenArgs;
use crate::commands::issue::owner::{Ctx, Finding, Me, check, session_name};
use crate::commands::ticket::runner::RealCommandRunner;

/// Answers who owns an issue; part of `Preflight`, so tests replace it.
pub(crate) trait IssueOwner {
    /// The ownership of `issue` in `repo`, or in the checkout's repository.
    fn issue_owner(&self, issue: u64, repo: Option<&str>) -> anyhow::Result<Finding>;
    /// The checkout's branch, `None` when it is detached or unreadable.
    fn current_branch(&self) -> Option<String>;
}

/// Test: `pr_open_asks_the_real_owner_check_8250`.
impl IssueOwner for RealPreflight {
    fn issue_owner(&self, issue: u64, repo: Option<&str>) -> anyhow::Result<Finding> {
        let runner = RealCommandRunner::with_gh_env(&crate::gh_identity::load_gh_env()?);
        let me = Me::from_env(session_name());
        Ok(check(&Ctx::live(&runner, &me), issue, repo))
    }

    fn current_branch(&self) -> Option<String> {
        let out = trusty_common::git::command()
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .output()
            .ok()
            .filter(|out| out.status.success())?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
}

/// Whether `tm pr open` must stop, after printing why.
///
/// What: checks the issues the body links. When the body links none, it checks
/// the numbers in the title and the head branch. When those give none either,
/// it refuses, unless the PR holds only session snapshots
/// ([`only_sessions`]). A number that is a pull request is skipped, because a
/// stacked PR may name one and nobody claims a PR. A check that errors refuses.
/// Test: `pr_open_refuses_an_owned_issue_before_any_gh_call_8250`,
/// `pr_open_refuses_when_the_check_errors_8250`,
/// `pr_open_checks_implemented_issues_only_8250`,
/// `pr_open_without_a_link_checks_title_and_branch_8250`,
/// `pr_open_without_any_issue_is_refused_8250`,
/// `pr_open_of_a_session_snapshot_needs_no_issue_8250`.
pub(crate) fn refused<P: Preflight>(pre: &P, body: &str, args: &PrOpenArgs) -> bool {
    let mut checked = check_all(pre, &implemented_issues(body), args);
    if checked == Checked::NoIssue {
        let head = head_branch(args).map(str::to_string);
        let head = head.or_else(|| pre.current_branch()).unwrap_or_default();
        let mut numbers = hash_numbers(&args.title);
        numbers.extend(branch_issues(&head));
        let issues: Vec<LinkedIssue> = numbers
            .into_iter()
            .map(|number| LinkedIssue { repo: None, number })
            .collect();
        checked = check_all(pre, &issues, args);
    }
    match checked {
        Checked::MayGoOn => false,
        Checked::Refused => true,
        Checked::NoIssue if only_sessions(pre, args) => false,
        Checked::NoIssue => {
            eprintln!(
                "tm pr open: the body, title and head branch name no issue, so no owner could be \
                 checked; nothing was opened\n  add the line `Refs #<issue>` to the body file, \
                 or pass `--issue <issue>`"
            );
            true
        }
    }
}

/// The result of one set of issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Checked {
    /// The set holds no issue; pull requests do not count.
    NoIssue,
    /// Every issue is free or mine.
    MayGoOn,
    /// At least one is not.
    Refused,
}

/// Check each of `issues`, and print every refusal.
fn check_all<P: Preflight>(pre: &P, issues: &[LinkedIssue], args: &PrOpenArgs) -> Checked {
    let default = args.repo.as_deref().filter(|r| !r.trim().is_empty());
    let mut result = Checked::NoIssue;
    for issue in issues {
        let why = match pre.issue_owner(issue.number, issue.repo.as_deref().or(default)) {
            Ok(finding) if finding.pull_request => continue,
            Ok(finding) if finding.may_go_on() => {
                if result == Checked::NoIssue {
                    result = Checked::MayGoOn;
                }
                continue;
            }
            Ok(finding) => finding.to_text(),
            Err(e) => format!("#{}: unclear — {e:#}", issue.number),
        };
        eprintln!("tm pr open: the issue is not yours to push; nothing was opened\n{why}");
        result = Checked::Refused;
    }
    result
}

/// Whether the PR changes session snapshots and nothing else.
///
/// Why: `tm`'s own pause PR has no issue (`core::session_pause_pr`). The
/// changed paths prove that case, and a flag or branch name would not.
/// What: a diff that is empty or unreadable is not such a PR.
fn only_sessions<P: Preflight>(pre: &P, args: &PrOpenArgs) -> bool {
    pre.changed_paths(&args.base, diff_head(args))
        .is_ok_and(|paths| {
            !paths.is_empty() && paths.iter().all(|p| p.starts_with(SESSIONS_PREFIX))
        })
}
