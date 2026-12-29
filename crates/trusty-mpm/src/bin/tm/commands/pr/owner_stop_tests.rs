//! `tm pr open` and issue ownership (#8250). A child of `tests.rs`, so it
//! reuses that file's `gh` and preflight fakes.

use super::*;
use crate::commands::issue::owner::{Answer, Finding};
use crate::commands::pr::metadata::{LinkedIssue, branch_issues, implemented_issues};
use crate::commands::pr::owner_stop::IssueOwner;
use crate::commands::pr::{EXIT_CHECK_FAILED, EXIT_OK};
use trusty_mpm::core::session_pause_pr::SESSIONS_PREFIX;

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
        next: None,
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

    fn current_branch(&self) -> Option<String> {
        self.branch.clone()
    }
}

/// Run `tm pr open` on a body that links with `line`; the exit code and calls.
fn open_with(pre: &FakePreflight, line: &str) -> (i32, Vec<Vec<String>>) {
    open_titled(pre, line, "feat(x): a thing", None)
}

/// [`open_with`] under `title`, from `head` when it is given.
fn open_titled(
    pre: &FakePreflight,
    line: &str,
    title: &str,
    head: Option<&str>,
) -> (i32, Vec<Vec<String>>) {
    let (_d, path) = scratch_body(&body_linking(line));
    let mut args = open_args(&path.to_string_lossy());
    args.title = title.to_string();
    args.head = head.map(str::to_string);
    args.docs_only = head.is_some();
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
fn implemented_issues_reads_links_anywhere_8250() {
    let numbers =
        |body: &str| -> Vec<u64> { implemented_issues(body).iter().map(|l| l.number).collect() };
    for (body, want) in [
        ("Refs #1", vec![1]),
        ("Refs #1, #2 and #3 (see #4)", vec![1, 2, 3]),
        ("Refs: [#5](https://github.com/o/r/issues/5)", vec![5]),
        ("This closes #6 and fixes #7.", vec![6, 7]),
        ("Rung 6. Refs #8", vec![8]),
        ("- Refs #8", vec![8]),
        ("| #90 | Refs #8, #81 | text |", vec![8, 81]),
        ("Refs #8/#81", vec![8, 81]),
        ("**Refs:** #8; #81", vec![8, 81]),
        (
            "Refs:\n\n- #8 a thing\n- #81 more\n\nText.\n- #90",
            vec![8, 81],
        ),
        ("## Refs\n1. #8\n2. #81", vec![8, 81]),
        ("Refs #8. Covers part 1. Builds on #90 (part 2).", vec![8]),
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

#[test]
fn branch_issues_reads_the_convention_only_8250() {
    for (branch, want) in [
        ("fix/4321-a-thing", vec![4321]),
        ("4321", vec![4321]),
        ("rollup/2026-12-25-c", vec![]),
        ("release/x-0.2.6", vec![]),
        ("fix/b10-x", vec![]),
    ] {
        assert_eq!(branch_issues(branch), want, "{branch}");
    }
}

/// REGRESSION (#8250 B2): such a PR opened with no owner check.
#[test]
fn pr_open_checks_a_link_that_does_not_start_its_line_8250() {
    for line in ["Rung 6. Refs #4321", "- Refs #4321", "Refs #1/#4321"] {
        let mut pre = FakePreflight::ok().with_diff(&["crates/trusty-mpm/src/lib.rs"]);
        pre.owners = vec![(4321, Ok(finding(4321, Answer::Owned)))];
        let (code, calls) = open_with(&pre, line);
        assert_eq!(code, EXIT_CHECK_FAILED, "{line}");
        assert!(calls.is_empty(), "{line}: {calls:?}");
    }
}

#[test]
fn pr_open_without_a_link_checks_title_and_branch_8250() {
    let plain = "feat(x): a thing";
    for (title, head, branch) in [
        ("feat(x): a thing (#4321)", None, None),
        (plain, Some("fix/4321-a"), Some("fix/1-b")),
        (plain, None, Some("fix/4321-a")),
    ] {
        let mut pre = FakePreflight::ok().with_diff(&["docs/a.md"]);
        pre.branch = branch.map(str::to_string);
        pre.owners = vec![(4321, Ok(finding(4321, Answer::Owned)))];
        let (code, calls) = open_titled(&pre, "No link.", title, head);
        assert_eq!(code, EXIT_CHECK_FAILED, "{title} {head:?} {branch:?}");
        assert!(calls.is_empty(), "{calls:?}");
        assert_eq!(*pre.owner_asked.borrow(), vec![(4321, None)]);
    }
}

/// A number that is a pull request is no issue.
#[test]
fn pr_open_without_any_issue_is_refused_8250() {
    let mut pull = finding(90, Answer::Unclear);
    pull.pull_request = true;
    for line in ["No link.", "Refs #90"] {
        let mut pre = FakePreflight::ok().with_diff(&["docs/a.md"]);
        pre.branch = None;
        pre.owners = vec![(90, Ok(pull.clone()))];
        let (code, calls) = open_with(&pre, line);
        assert_eq!(code, EXIT_CHECK_FAILED, "{line}");
        assert!(calls.is_empty(), "{line}: {calls:?}");
    }
}

/// `core::session_pause_pr` opens its PR this way, and no issue exists for it.
#[test]
fn pr_open_of_a_session_snapshot_needs_no_issue_8250() {
    let snapshot = format!("{SESSIONS_PREFIX}s1/pause.md");
    let snapshot = snapshot.as_str();
    let head = Some("chore/sessions-s1-20261228-101500");
    let title = "chore(sessions): pause snapshot for s1 2026-12-28 10:15Z";
    let opens = |paths: &[&str]| {
        let mut pre = FakePreflight::ok().with_diff(paths);
        pre.branch = None;
        let (_, calls) = open_titled(&pre, "No link.", title, head);
        calls.iter().any(|c| c.join(" ").starts_with("pr create"))
    };
    assert!(opens(&[snapshot]));
    assert!(!opens(&[snapshot, "crates/trusty-mpm/src/lib.rs"]));
    assert!(!opens(&[]));
}

/// The production preflight reaches the real check. The repository name is not
/// valid, so the check stops before its first `gh` call.
#[test]
fn pr_open_asks_the_real_owner_check_8250() {
    let found = open::RealPreflight
        .issue_owner(4321, Some("not-a-slug"))
        .expect("an answer");
    assert_eq!((found.issue, found.answer), (4321, Answer::Unclear));
    assert!(found.reason.contains("not-a-slug"), "{}", found.reason);
}
