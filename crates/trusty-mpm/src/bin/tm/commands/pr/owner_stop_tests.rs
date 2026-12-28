//! `tm pr open` and issue ownership (#8250). A child of `tests.rs`, so it
//! reuses that file's `gh` and preflight fakes.

use super::*;
use crate::commands::issue::owner::{Answer, Finding};
use crate::commands::pr::metadata::{LinkedIssue, implemented_issues};
use crate::commands::pr::owner_stop::IssueOwner;
use crate::commands::pr::{EXIT_CHECK_FAILED, EXIT_OK};

/// The metadata payload `tm pr open` inherits from the linked issue.
const ISSUE_JSON: &str = r#"{"number":4321,"title":"a thing",
    "milestone":{"title":"mpm 1.6"},"projectItems":[{"title":"Harness"}],
    "labels":[],"comments":[],"state":"OPEN"}"#;

/// A finding with `answer` for `issue`.
fn finding(issue: u64, answer: Answer) -> Finding {
    Finding {
        issue,
        answer,
        reason: "a fixture".to_string(),
        owner: None,
        i_hold: answer == Answer::Mine,
        pull_request: false,
        closed: false,
        work: Vec::new(),
        mentions: Vec::new(),
    }
}

/// Unscripted issues are the caller's own, so every other `tm pr open` test
/// reads as before.
impl IssueOwner for FakePreflight {
    fn issue_owner(&self, issue: u64, repo: Option<&str>) -> anyhow::Result<Finding> {
        self.owner_asked
            .borrow_mut()
            .push((issue, repo.map(str::to_string)));
        match self.owners.iter().find(|(n, _)| *n == issue) {
            Some((_, Ok(finding))) => Ok(finding.clone()),
            Some((_, Err(why))) => anyhow::bail!("{why}"),
            None => Ok(finding(issue, Answer::Mine)),
        }
    }
}

/// Run `tm pr open` on a body that links with `line`; the exit code and calls.
fn open_with(pre: &FakePreflight, line: &str) -> (i32, Vec<Vec<String>>) {
    let (_d, path) = scratch_body(&body_linking(line));
    let args = open_args(&path.to_string_lossy());
    let gh = FakeGh::new()
        .on("label create", "")
        .on("pr create", "https://github.com/o/r/pull/4242\n")
        .on("issue view 4321", ISSUE_JSON)
        .on("pr edit", "");
    let code = open::run(&gh, &args, pre).expect("open runs");
    (code, gh.calls())
}

/// REGRESSION (#8250): red without the stop, which opened the PR.
#[test]
fn pr_open_refuses_an_owned_issue_before_any_gh_call_8250() {
    for answer in [Answer::Owned, Answer::Unclear] {
        let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
        pre.owners = vec![(4321, Ok(finding(4321, answer)))];
        let (code, calls) = open_with(&pre, "Refs #4321");
        assert_eq!(code, EXIT_CHECK_FAILED, "{answer:?}");
        assert!(calls.is_empty(), "{answer:?}: {calls:?}");
    }
}

#[test]
fn pr_open_goes_on_for_a_free_or_own_issue_8250() {
    for answer in [Answer::Free, Answer::Mine] {
        let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
        pre.owners = vec![(4321, Ok(finding(4321, answer)))];
        let (code, calls) = open_with(&pre, "Refs #4321");
        assert_eq!(code, EXIT_OK, "{answer:?}");
        assert!(calls.iter().any(|c| c.join(" ").starts_with("pr create")));
    }
}

#[test]
fn pr_open_refuses_when_the_check_errors_8250() {
    let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
    pre.owners = vec![(4321, Err("no identity".to_string()))];
    let (code, calls) = open_with(&pre, "Refs #4321");
    assert_eq!(code, EXIT_CHECK_FAILED);
    assert!(calls.is_empty(), "{calls:?}");
}

/// Every linked issue is asked about, a mentioned one is not, and a linked
/// pull request does not stop.
#[test]
fn pr_open_checks_implemented_issues_only_8250() {
    let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
    let mut stacked = finding(4322, Answer::Unclear);
    stacked.pull_request = true;
    pre.owners = vec![
        (4322, Ok(stacked)),
        (9999, Ok(finding(9999, Answer::Owned))),
    ];
    let (code, _) = open_with(&pre, "Refs #4321, #4322\n\nSee #9999 for background.");
    assert_eq!(code, EXIT_OK);
    assert_eq!(*pre.owner_asked.borrow(), vec![(4321, None), (4322, None)]);

    let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
    pre.owners = vec![(4322, Ok(finding(4322, Answer::Owned)))];
    let (code, calls) = open_with(&pre, "Refs #4321\nRefs other/repo#4322");
    assert_eq!(code, EXIT_CHECK_FAILED, "a second linked issue also stops");
    assert!(calls.is_empty(), "{calls:?}");
    let asked = pre.owner_asked.borrow();
    assert_eq!(asked[1], (4322, Some("other/repo".to_string())));
}

#[test]
fn implemented_issues_reads_link_lines_only_8250() {
    let numbers =
        |body: &str| -> Vec<u64> { implemented_issues(body).iter().map(|l| l.number).collect() };
    for (body, want) in [
        ("Refs #1", vec![1]),
        ("Refs #1, #2 and #3 (see #4)", vec![1, 2, 3]),
        ("Refs: [#5](https://github.com/o/r/issues/5)", vec![5]),
        ("This closes #6 and fixes #7.", vec![6, 7]),
        ("it Refs #8", vec![]),
        ("see #9", vec![]),
        ("```\nRefs #10\n```", vec![]),
        ("Refs #11\nRefs #11", vec![11]),
        ("Refs #12a", vec![]),
    ] {
        assert_eq!(numbers(body), want, "{body}");
    }
    let qualified = |repo: &str| {
        vec![LinkedIssue {
            repo: Some(repo.to_string()),
            number: 13,
        }]
    };
    assert_eq!(implemented_issues("Refs o/r#13"), qualified("o/r"));
    assert_eq!(
        implemented_issues("Refs https://github.com/o/r/issues/13#issuecomment-1"),
        qualified("o/r")
    );
}
