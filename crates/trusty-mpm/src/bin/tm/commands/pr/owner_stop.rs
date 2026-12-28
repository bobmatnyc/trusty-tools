//! `tm pr open` stops on an issue another session owns (#8250).
//!
//! Why: the rule checks ownership again directly before a PR is opened.
//! What: [`refused`] checks every issue the body implements or closes, just
//! before the first `gh` write. Anything but free or mine refuses.
//! Test: `owner_stop_tests.rs`.

use super::metadata::implemented_issues;
use crate::cli::PrOpenArgs;
use crate::commands::issue::owner::{Ctx, Finding, Me, check, session_name};
use crate::commands::ticket::runner::RealCommandRunner;

/// Answers who owns an issue; part of `Preflight`, so tests replace it.
pub(crate) trait IssueOwner {
    /// The ownership of `issue` in `repo`, or in the checkout's repository.
    fn issue_owner(&self, issue: u64, repo: Option<&str>) -> anyhow::Result<Finding>;
}

impl IssueOwner for super::open::RealPreflight {
    fn issue_owner(&self, issue: u64, repo: Option<&str>) -> anyhow::Result<Finding> {
        let runner = RealCommandRunner::with_gh_env(&crate::gh_identity::load_gh_env()?);
        let me = Me::from_env(session_name());
        Ok(check(&Ctx::live(&runner, &me), issue, repo))
    }
}

/// Whether `tm pr open` must stop, after printing why.
///
/// What: a number that is a pull request is skipped, because a stacked PR may
/// name one and nobody claims a PR. A check that errors refuses.
/// Test: `pr_open_refuses_an_owned_issue_before_any_gh_call_8250`,
/// `pr_open_refuses_when_the_check_errors_8250`,
/// `pr_open_checks_implemented_issues_only_8250`.
pub(crate) fn refused<O: IssueOwner>(owner: &O, body: &str, args: &PrOpenArgs) -> bool {
    let default = args.repo.as_deref().filter(|r| !r.trim().is_empty());
    let issues = implemented_issues(body);
    if issues.is_empty() {
        eprintln!("tm pr open: the body links no issue, so no owner was checked");
    }
    let mut stop = false;
    for issue in issues {
        let why = match owner.issue_owner(issue.number, issue.repo.as_deref().or(default)) {
            Ok(finding) if finding.may_go_on() || finding.pull_request => continue,
            Ok(finding) => finding.to_text(),
            Err(e) => format!("#{}: unclear — {e:#}", issue.number),
        };
        eprintln!("tm pr open: the issue is not yours to push; nothing was opened\n{why}");
        stop = true;
    }
    stop
}
