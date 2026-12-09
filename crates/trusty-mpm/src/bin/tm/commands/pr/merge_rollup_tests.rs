//! `tm pr merge` against other reviewed PRs waiting for the base (#12404).
//!
//! Every test drives [`merge::run`] or [`gate`] through a scripted `gh`;
//! nothing here touches the network or a real PR.

use std::cell::RefCell;

use super::super::body::ATTRIBUTION_FOOTER;
use super::super::{EXIT_BLOCKED, EXIT_OK, GhRun, GhRunner, merge};
use super::{RollupGate, gate, override_note};
use crate::cli::PrMergeArgs;

/// The head of the PR being merged.
const HEAD: &str = "0a400b509db40cb102929fa28341367b1ddc8840";
/// The head of a peer PR.
const PEER_HEAD: &str = "608d739081ed23fbc8703847ff08d17adeaeaa74";

/// A fake `gh`: the first route whose needle the joined argv contains answers.
struct RollupGh {
    routes: Vec<(String, GhRun)>,
    seen: RefCell<Vec<String>>,
    /// The squash body `pr merge` was handed through `--body-file`.
    merge_body: RefCell<Option<String>>,
}

fn ok(stdout: &str) -> GhRun {
    GhRun {
        success: true,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

fn failed(stderr: &str) -> GhRun {
    GhRun {
        success: false,
        stdout: String::new(),
        stderr: stderr.to_string(),
    }
}

impl RollupGh {
    /// PR 42 on `main`, clean, with a passing check and no critic verdict;
    /// `list` answers the open-PR read.
    fn new(head_ref: &str, list: GhRun) -> Self {
        let view = serde_json::json!({"number": 42, "title": "fix: x", "headRefOid": HEAD,
            "body": ATTRIBUTION_FOOTER, "state": "OPEN", "headRefName": head_ref,
            "baseRefName": "main", "mergeable": "MERGEABLE",
            "statusCheckRollup": [{"__typename": "CheckRun", "name": "CI gate",
                "status": "COMPLETED", "conclusion": "SUCCESS"}]});
        let own_verdicts = serde_json::json!({"headRefOid": HEAD, "comments": [], "reviews": []});
        Self {
            routes: vec![
                (
                    "pr view 42 --repo o/r --json headRefOid".to_string(),
                    ok(&own_verdicts.to_string()),
                ),
                ("pr view 42 ".to_string(), ok(&view.to_string())),
                ("pr list".to_string(), list),
                ("pr merge".to_string(), ok("")),
            ],
            seen: RefCell::new(Vec::new()),
            merge_body: RefCell::new(None),
        }
    }

    /// Answer the verdict read of peer `n` with `run`; wins over earlier routes.
    fn peer(mut self, n: u64, run: GhRun) -> Self {
        self.routes
            .insert(0, (format!("pr view {n} --repo o/r"), run));
        self
    }

    fn called(&self, needle: &str) -> bool {
        self.seen.borrow().iter().any(|a| a.contains(needle))
    }
}

impl GhRunner for RollupGh {
    fn run(&self, args: &[String]) -> anyhow::Result<GhRun> {
        let joined = args.join(" ");
        self.seen.borrow_mut().push(joined.clone());
        if joined.starts_with("pr merge") {
            let path = args
                .iter()
                .position(|a| a == "--body-file")
                .and_then(|i| args.get(i + 1))
                .ok_or_else(|| anyhow::anyhow!("pr merge without --body-file: {joined}"))?;
            *self.merge_body.borrow_mut() = Some(std::fs::read_to_string(path)?);
        }
        let (_, run) = self
            .routes
            .iter()
            .find(|(needle, _)| joined.contains(needle.as_str()))
            .ok_or_else(|| anyhow::anyhow!("unexpected gh call: {joined}"))?;
        Ok(run.clone())
    }
}

/// `tm pr merge 42 --repo o/r`, with or without `--allow-single-merge`.
fn args(allow_single_merge: bool) -> PrMergeArgs {
    PrMergeArgs {
        pr: 42,
        auto: false,
        no_delete_branch: false,
        no_cleanup: false,
        allow_failing: Vec::new(),
        allow_no_checks: false,
        allow_single_merge,
        repo: Some("o/r".to_string()),
    }
}

/// One `gh pr list` row.
fn listed(n: u64, draft: bool, labels: &[&str]) -> serde_json::Value {
    let labels: Vec<_> = labels
        .iter()
        .map(|l| serde_json::json!({"name": l}))
        .collect();
    serde_json::json!({"number": n, "isDraft": draft, "labels": labels})
}

fn list(rows: &[serde_json::Value]) -> GhRun {
    ok(&serde_json::Value::Array(rows.to_vec()).to_string())
}

/// A peer's verdict read holding one trusted review `verdict_line` on its head.
fn peer_verdict(verdict_line: &str) -> GhRun {
    let review = serde_json::json!({"id": "PRR_1", "author": {"login": "critic"},
        "authorAssociation": "OWNER", "state": "COMMENTED",
        "submittedAt": "2026-12-01T05:00:00Z", "commit": {"oid": PEER_HEAD},
        "body": format!("{verdict_line}\n\n## Findings\n\nnone")});
    ok(
        &serde_json::json!({"headRefOid": PEER_HEAD, "comments": [], "reviews": [review]})
            .to_string(),
    )
}

/// A peer's verdict read with no verdict at all.
fn peer_unreviewed() -> GhRun {
    ok(&serde_json::json!({"headRefOid": PEER_HEAD, "comments": [], "reviews": []}).to_string())
}

/// FAILS BEFORE #12404: PR 42 merged alone while #7, reviewed, waited.
#[test]
fn pr_12404_a_reviewed_peer_refuses_and_names_it() {
    let gh = RollupGh::new(
        "fix/x",
        list(&[listed(7, false, &[]), listed(42, false, &[])]),
    )
    .peer(7, peer_verdict("## Verdict: APPROVE"));
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_BLOCKED);
    assert!(!gh.called("pr merge"), "{:?}", gh.seen.borrow());

    let RollupGate::Refuse(reason) = gate(&gh, &args(false), &view_of(&gh)).expect("gate") else {
        panic!("a reviewed peer must refuse");
    };
    assert!(reason.contains("#7"), "{reason}");
    assert!(
        !reason.contains("#42"),
        "the PR itself is not a peer: {reason}"
    );
    assert!(reason.contains("Rollup Merge"), "{reason}");
    assert!(reason.contains("--allow-single-merge"), "{reason}");
}

/// A draft, a held PR, an unreviewed PR and a BLOCKed PR do not wait.
#[test]
fn pr_12404_drafts_held_and_unreviewed_peers_do_not_wait() {
    let gh = RollupGh::new(
        "fix/x",
        list(&[
            listed(9, true, &[]),
            listed(11, false, &["hold"]),
            listed(12, false, &["do-not-merge"]),
            listed(13, false, &[]),
            listed(15, false, &[]),
        ]),
    )
    .peer(13, peer_unreviewed())
    .peer(15, peer_verdict("## Verdict: BLOCK"));
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    assert!(gh.called("pr merge"), "{:?}", gh.seen.borrow());
    for skipped in ["pr view 9 ", "pr view 11 ", "pr view 12 "] {
        assert!(
            !gh.called(skipped),
            "{skipped} read: {:?}",
            gh.seen.borrow()
        );
    }
}

/// A rollup PR merges while reviewed members wait, and reads no list.
#[test]
fn pr_12404_a_rollup_branch_merges() {
    let gh = RollupGh::new("rollup/q7", list(&[listed(7, false, &[])]))
        .peer(7, peer_verdict("## Verdict: WARN"));
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    assert!(gh.called("pr merge"));
    assert!(!gh.called("pr list"), "{:?}", gh.seen.borrow());
}

/// The override merges past a waiting peer, warns, and heads the squash body.
#[test]
fn pr_12404_the_override_merges_and_is_logged() {
    let gh = RollupGh::new("fix/x", list(&[listed(7, false, &[])]))
        .peer(7, peer_verdict("## Verdict: APPROVE"));
    assert_eq!(merge::run(&gh, &args(true)).expect("runs"), EXIT_OK);
    assert!(!gh.called("pr list"), "the override skips the read");
    let body = gh.merge_body.borrow().clone().expect("merged with a body");
    assert!(body.starts_with(override_note()), "{body}");
    assert!(body.contains(ATTRIBUTION_FOOTER.trim()), "{body}");
}

/// Error arm: a failed list read is an error and nothing merges.
#[test]
fn pr_12404_a_failed_list_read_refuses() {
    let gh = RollupGh::new("fix/x", failed("HTTP 502"));
    let err = merge::run(&gh, &args(false)).expect_err("an unread queue must not merge");
    assert!(format!("{err:#}").contains("HTTP 502"), "{err:#}");
    assert!(!gh.called("pr merge"), "{:?}", gh.seen.borrow());
}

/// Error arm: an unparseable list, and a full one, are errors too.
#[test]
fn pr_12404_an_unparseable_or_full_list_refuses() {
    let garbled = RollupGh::new("fix/x", ok("not json"));
    assert!(merge::run(&garbled, &args(false)).is_err());
    assert!(!garbled.called("pr merge"));

    let rows: Vec<_> = (100..200).map(|n| listed(n, true, &[])).collect();
    let full = RollupGh::new("fix/x", list(&rows));
    let err = merge::run(&full, &args(false)).expect_err("PRs past the limit went unread");
    assert!(format!("{err:#}").contains("unread"), "{err:#}");
    assert!(!full.called("pr merge"));
}

/// Error arm: a peer whose verdicts cannot be read is an error, never "not
/// reviewed".
#[test]
fn pr_12404_a_failed_peer_verdict_read_refuses() {
    let gh =
        RollupGh::new("fix/x", list(&[listed(7, false, &[])])).peer(7, failed("could not resolve"));
    let err = merge::run(&gh, &args(false)).expect_err("an unread peer must not merge");
    assert!(format!("{err:#}").contains("#7"), "{err:#}");
    assert!(!gh.called("pr merge"), "{:?}", gh.seen.borrow());
}

/// The merge view the fake serves, parsed the way `merge::run` parses it.
fn view_of(gh: &RollupGh) -> merge::MergeView {
    let stdout = gh
        .run(&["pr".to_string(), "view".to_string(), "42 ".to_string()])
        .expect("view route")
        .stdout;
    serde_json::from_str(&stdout).expect("view parses")
}
