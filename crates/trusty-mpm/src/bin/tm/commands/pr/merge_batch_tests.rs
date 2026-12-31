//! `tm pr merge` against the batch rule (#14782).
//!
//! Every test drives [`merge::run`] (or a pure helper) through a scripted
//! `gh`; nothing here touches the network or a real PR.

use std::cell::RefCell;

use serde_json::{Value, json};

use super::super::batch_record::{self, MARKER};
use super::super::batch_stale;
use super::super::body::ATTRIBUTION_FOOTER;
use super::super::critic_verdict;
use super::super::{EXIT_BLOCKED, EXIT_OK, GhRun, GhRunner, argv, merge};
use super::{is_release_branch, same_group};
use crate::cli::PrMergeArgs;

/// The head of the PR being merged (a rollup, or a single).
const HEAD: &str = "0a400b509db40cb102929fa28341367b1ddc8840";
/// The head of member / peer #7.
const PEER_HEAD: &str = "608d739081ed23fbc8703847ff08d17adeaeaa74";
/// A head #7 was pushed to after grouping.
const MOVED_HEAD: &str = "9b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c";
/// An earlier combined head a check result is reused from (DOC-98).
const PRIOR_HEAD: &str = "3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c";
/// The base tip the batch was tested on.
const BASE: &str = "1111111111111111111111111111111111111111";
/// A later base tip.
const MOVED_BASE: &str = "2222222222222222222222222222222222222222";
/// When the head's check started.
const STARTED: &str = "2026-12-30T12:00:00Z";
/// When the batch was grouped.
const GROUPED: &str = "2026-12-30T11:00:00Z";
/// The verdict read's exact argv.
const VERDICT_READ: &str =
    "pr view 42 --repo bobmatnyc/trusty-tools --json headRefOid,comments,reviews";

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

/// A fake `gh`: the newest route whose needle the joined argv contains answers.
struct BatchGh {
    routes: Vec<(String, GhRun)>,
    seen: RefCell<Vec<String>>,
    merge_body: RefCell<Option<String>>,
}

impl BatchGh {
    /// PR 42 on `base` from `head_ref`, with one passing check, an APPROVE on
    /// its head, the record comments `comments`, and `rows` as the open PRs.
    fn new(head_ref: &str, base: &str, comments: Vec<Value>, rows: &[Value]) -> Self {
        let view = json!({"number": 42, "title": "fix: x", "headRefOid": HEAD,
            "body": ATTRIBUTION_FOOTER, "state": "OPEN", "headRefName": head_ref,
            "baseRefName": base, "mergeable": "MERGEABLE",
            "url": "https://github.com/bobmatnyc/trusty-tools/pull/42",
            "labels": [{"name": "trusty-mpm"}],
            "statusCheckRollup": [{"__typename": "CheckRun", "name": "CI gate",
                "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": STARTED}]});
        let review = json!({"id": "PRR_1", "author": {"login": "critic"},
            "authorAssociation": "OWNER", "state": "COMMENTED",
            "submittedAt": "2026-12-30T12:30:00Z", "commit": {"oid": HEAD},
            "body": "## Verdict: APPROVE\n\n## Findings\n\nnone"});
        let verdicts = json!({"headRefOid": HEAD, "comments": comments, "reviews": [review]});
        let gh = Self {
            routes: Vec::new(),
            seen: RefCell::new(Vec::new()),
            merge_body: RefCell::new(None),
        };
        gh.route("pr merge", ok(""))
            .route("pr view 42 ", ok(&view.to_string()))
            .route(VERDICT_READ, ok(&verdicts.to_string()))
            .route("pr list", ok(&Value::Array(rows.to_vec()).to_string()))
            .route("api graphql", ok(&tip(BASE, "2026-12-30T10:00:00Z")))
            .route("api repos/bobmatnyc/trusty-tools/compare/", ok("ahead\n"))
            .route("/timeline", ok(""))
            .route(
                "pr view 7 --repo bobmatnyc/trusty-tools --json state,headRefOid",
                ok(&json!({"state": "OPEN", "headRefOid": PEER_HEAD}).to_string()),
            )
    }

    /// The PR view with `url` as the PR's own URL.
    fn with_url(mut self, url: &str) -> Self {
        let (_, run) = self
            .routes
            .iter_mut()
            .find(|(n, _)| n == "pr view 42 ")
            .expect("the view route");
        let mut view: Value = serde_json::from_str(&run.stdout).expect("view JSON");
        view["url"] = json!(url);
        run.stdout = view.to_string();
        self
    }

    /// A route that wins over every earlier one with a matching needle.
    fn route(mut self, needle: &str, run: GhRun) -> Self {
        self.routes.insert(0, (needle.to_string(), run));
        self
    }

    fn called(&self, needle: &str) -> bool {
        self.seen.borrow().iter().any(|a| a.contains(needle))
    }

    fn merged(&self) -> bool {
        self.called("pr merge")
    }
}

impl GhRunner for BatchGh {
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

/// The `--jq .data.repository.ref.target` answer of the base read.
fn tip(oid: &str, committed: &str) -> String {
    json!({"oid": oid, "committedDate": committed}).to_string()
}

/// `tm pr merge 42 --repo bobmatnyc/trusty-tools`.
fn args(auto: bool) -> PrMergeArgs {
    args_in("bobmatnyc/trusty-tools", auto)
}

/// `tm pr merge 42 --repo <repo>`.
fn args_in(repo: &str, auto: bool) -> PrMergeArgs {
    PrMergeArgs {
        pr: 42,
        auto,
        no_delete_branch: false,
        no_cleanup: false,
        allow_failing: Vec::new(),
        allow_no_checks: false,
        repo: Some(repo.to_string()),
    }
}

/// One open-PR row.
fn listed(n: u64, draft: bool, labels: &[&str], created: &str) -> Value {
    let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
    json!({"number": n, "isDraft": draft, "labels": labels, "createdAt": created})
}

/// A complete record of a batch with member #7, tested at [`BASE`] and [`HEAD`].
fn record() -> Value {
    json!({
        "version": 1,
        "mode": "live",
        "repo": "bobmatnyc/trusty-tools",
        "base": "main",
        "base_sha": BASE,
        "grouped_at": GROUPED,
        "members": [{"position": 1, "number": 7, "head": PEER_HEAD, "tree": PEER_HEAD,
            "on_warn": false}],
        "excluded": [],
        "combined_head": HEAD,
        "tier": 2,
        "evidence": {"rerun": [{"check": "CI gate", "head": HEAD}],
            "reused": [{"check": "trusty-mpm gate row", "from": PRIOR_HEAD,
                "why": "DOC-98 section 3: no change to the crate since"}]},
        "load_tests": {"required": false, "why": "tier 2 requires none"},
        "review": {"verdict": "APPROVE", "head": HEAD, "comment": "https://x/review/1"}
    })
}

/// A PR comment holding `record` by an author with `role`.
fn comment(record: &Value, role: &str, at: &str) -> Value {
    let body = format!("{MARKER}\n```json\n{record}\n```\n");
    json!({"authorAssociation": role, "body": body, "createdAt": at, "url": "https://x/c/1"})
}

/// `record` with `key` set to `value` (`None` removes it); `key` may be `a.b`.
fn with(mut record: Value, key: &str, value: Option<Value>) -> Value {
    let (parent, leaf) = match key.split_once('.') {
        Some((p, l)) => (record.get_mut(p).expect("parent"), l),
        None => (&mut record, key),
    };
    let obj = parent.as_object_mut().expect("object");
    match value {
        Some(v) => obj.insert(leaf.to_string(), v),
        None => obj.remove(leaf),
    };
    record
}

/// A rollup PR whose record is `rec`, with #7 open.
fn rollup_with(rec: &Value) -> BatchGh {
    let peer = listed(7, true, &["trusty-mpm"], "2026-12-30T09:00:00Z");
    BatchGh::new(
        "rollup/2026-12-30",
        "main",
        vec![comment(rec, "OWNER", "2026-12-30T12:40:00Z")],
        &[peer],
    )
}

/// The refusal text a run printed is not captured, so the gate is asked too.
fn refusal_of(gh: &BatchGh) -> String {
    assert_eq!(merge::run(gh, &args(false)).expect("runs"), EXIT_BLOCKED);
    assert!(!gh.merged(), "{:?}", gh.seen.borrow());
    let read = gh.run(&argv(&["pr", "view", "42 "])).expect("view");
    let view: merge::MergeView = serde_json::from_str(&read.stdout).expect("view parses");
    let verdicts = critic_verdict::read(
        gh,
        argv(&["pr", "view", "42", "--repo", "bobmatnyc/trusty-tools"]),
    )
    .expect("verdicts");
    match super::gate(gh, &args(false), "bobmatnyc/trusty-tools", &view, &verdicts).expect("gate") {
        super::BatchGate::Refuse(reason) => reason,
        super::BatchGate::Pass { record, .. } => {
            batch_stale::refusal(gh, "bobmatnyc/trusty-tools", &view, record.as_deref())
                .expect("stale read")
                .expect("a refusal")
        }
    }
}

// ── AC1: a single merge with a compatible peer ──────────────────────────

/// FAILS BEFORE #14782: #12404 skipped a peer with no critic verdict, so PR 42
/// merged alone beside it.
#[test]
fn pr_14782_a_single_with_a_compatible_peer_refuses_and_names_it() {
    let gh = BatchGh::new(
        "fix/x",
        "main",
        Vec::new(),
        &[
            listed(7, false, &["trusty-mpm"], GROUPED),
            listed(42, false, &[], GROUPED),
        ],
    );
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("single-with-peer:"), "{reason}");
    assert!(reason.contains("#7"), "{reason}");
    assert!(
        !reason.contains("#42"),
        "the PR itself is not a peer: {reason}"
    );
}

/// FAILS BEFORE #14782: #12404 skipped drafts (rule 2: a draft is a peer).
#[test]
fn pr_14782_a_draft_peer_counts() {
    let gh = BatchGh::new(
        "fix/x",
        "main",
        Vec::new(),
        &[listed(9, true, &["trusty-mpm"], GROUPED)],
    );
    let reason = refusal_of(&gh);
    assert!(reason.contains("#9"), "{reason}");
}

/// A record that neither admits nor excludes an older peer refuses.
#[test]
fn pr_14782_a_peer_left_out_of_the_record_refuses() {
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let other = listed(8, false, &["trusty-mpm"], "2026-12-30T08:00:00Z");
    let gh = BatchGh::new(
        "rollup/2026-12-30",
        "main",
        vec![comment(&record(), "OWNER", "2026-12-30T12:40:00Z")],
        &[peer, other],
    );
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("single-with-peer:"), "{reason}");
    assert!(reason.contains("#8"), "{reason}");
    assert!(!reason.contains("#7"), "a member is covered: {reason}");
}

/// Rule 4: a PR opened after grouping does not hold the batch.
#[test]
fn pr_14782_a_peer_opened_after_grouping_does_not_hold_the_batch() {
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let newer = listed(8, false, &["trusty-mpm"], "2026-12-30T11:30:00Z");
    let gh = BatchGh::new(
        "rollup/2026-12-30",
        "main",
        vec![comment(&record(), "OWNER", "2026-12-30T12:40:00Z")],
        &[peer, newer],
    );
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    assert!(gh.merged());
}

// ── AC2: stale evidence ─────────────────────────────────────────────────

/// FAILS BEFORE #14782: nothing compared the base with the tested one.
#[test]
fn pr_14782_a_moved_base_refuses() {
    let gh = rollup_with(&record()).route("api graphql", ok(&tip(MOVED_BASE, STARTED)));
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("stale-evidence:"), "{reason}");
    assert!(
        reason.contains(BASE) && reason.contains(MOVED_BASE),
        "{reason}"
    );
}

/// FAILS BEFORE #14782: a member pushed after the test still merged.
#[test]
fn pr_14782_a_moved_member_head_refuses() {
    let gh = rollup_with(&record())
        .route(
            "pr view 7 --repo bobmatnyc/trusty-tools --json state,headRefOid",
            ok(&json!({"state": "OPEN", "headRefOid": MOVED_HEAD}).to_string()),
        )
        .route(
            &format!("compare/{MOVED_HEAD}...{PEER_HEAD}"),
            ok("diverged\n"),
        );
    let reason = refusal_of(&gh);
    assert!(
        reason.starts_with("stale-evidence: member #7 moved"),
        "{reason}"
    );
}

/// The combined head moved after the record was written.
#[test]
fn pr_14782_a_moved_combined_head_refuses() {
    let rec = with(record(), "combined_head", Some(json!(MOVED_HEAD)));
    let rec = with(
        rec,
        "evidence",
        Some(json!({"rerun": [{"check": "CI gate", "head": MOVED_HEAD}]})),
    );
    let rec = with(
        rec,
        "review",
        Some(json!({"verdict": "APPROVE", "head": MOVED_HEAD, "comment": "c"})),
    );
    let gh = rollup_with(&rec);
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_BLOCKED);
    assert!(!gh.merged());
}

/// Architect 14:04Z: a member grouped before its push is ahead of its PR head.
#[test]
fn pr_14782_an_unpushed_member_behind_the_record_merges() {
    let gh = rollup_with(&record())
        .route(
            "pr view 7 --repo bobmatnyc/trusty-tools --json state,headRefOid",
            ok(&json!({"state": "OPEN", "headRefOid": MOVED_HEAD}).to_string()),
        )
        .route("api repos/bobmatnyc/trusty-tools/compare/", ok("ahead\n"));
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    let compare = format!("api repos/bobmatnyc/trusty-tools/compare/{MOVED_HEAD}...{PEER_HEAD}");
    assert!(gh.called(&compare), "{:?}", gh.seen.borrow());
}

/// Ruling 5: a single with no peer refuses once the base moved past its head.
#[test]
fn pr_14782_a_single_whose_base_moved_after_its_checks_refuses() {
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[])
        .route("api graphql", ok(&tip(MOVED_BASE, "2026-12-30T12:10:00Z")))
        .route(&format!("compare/{MOVED_BASE}...{HEAD}"), ok("diverged\n"));
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("stale-evidence: the head"), "{reason}");
    assert!(reason.contains("update-branch 42"), "{reason}");
}

/// FAILS ON 713ee76e83 (critic H4): a re-run starts after the base commit but
/// tests the old merge ref; the head does not contain the tip, so it refuses.
#[test]
fn pr_14782_a_rerun_on_an_old_base_refuses() {
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[])
        .route("api graphql", ok(&tip(MOVED_BASE, "2026-12-30T10:00:00Z")))
        .route(&format!("compare/{MOVED_BASE}...{HEAD}"), ok("behind\n"));
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("stale-evidence: the head"), "{reason}");
    assert!(reason.contains(MOVED_BASE), "{reason}");
}

/// FAILS ON 713ee76e83 (critic H1): a `grouped_at` before the base commit, or
/// in the future, waived every peer.
#[test]
fn pr_14782_a_grouped_at_outside_its_bounds_refuses() {
    for (at, needle) in [
        ("2000-01-01T00:00:00Z", "is before the base commit"),
        ("2999-01-01T00:00:00Z", "is in the future"),
    ] {
        let gh = rollup_with(&with(record(), "grouped_at", Some(json!(at))));
        let reason = refusal_of(&gh);
        assert!(
            reason.starts_with("batch-record-incomplete:"),
            "{at}: {reason}"
        );
        assert!(reason.contains(needle), "{at}: {reason}");
    }
}

/// FAILS ON 713ee76e83 (critic H2): a combined head that does not contain a
/// member head, or is not built on `base_sha`, merged.
#[test]
fn pr_14782_a_combined_head_missing_a_member_or_the_base_refuses() {
    let gh =
        rollup_with(&record()).route(&format!("compare/{PEER_HEAD}...{HEAD}"), ok("diverged\n"));
    let reason = refusal_of(&gh);
    assert!(
        reason.starts_with("stale-evidence: member #7 at")
            && reason.contains("not in the combined head"),
        "{reason}"
    );
    let gh = rollup_with(&record()).route(&format!("compare/{BASE}...{HEAD}"), ok("behind\n"));
    let reason = refusal_of(&gh);
    assert!(reason.contains("is not built on base_sha"), "{reason}");
}

/// FAILS ON 713ee76e83 (critic M1): a member force-pushed back after grouping
/// also reads `ahead`, as an unpushed one does.
#[test]
fn pr_14782_a_rewound_member_refuses() {
    let gh = rollup_with(&record())
        .route(
            "pr view 7 --repo bobmatnyc/trusty-tools --json state,headRefOid",
            ok(&json!({"state": "OPEN", "headRefOid": MOVED_HEAD}).to_string()),
        )
        .route("issues/7/timeline", ok("2026-12-30T11:30:00Z\n"));
    let reason = refusal_of(&gh);
    assert!(
        reason.starts_with("stale-evidence: member #7 was force-pushed"),
        "{reason}"
    );
}

/// Ruling 7: `--auto` arms no merge; the hold `--disable-auto` is the hook's.
#[test]
fn pr_14782_auto_refuses() {
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[]);
    assert_eq!(merge::run(&gh, &args(true)).expect("runs"), EXIT_BLOCKED);
    assert!(!gh.merged(), "{:?}", gh.seen.borrow());
}

// ── AC3: the batch record ───────────────────────────────────────────────

/// FAILS BEFORE #14782: a `rollup/*` head merged with no record at all.
#[test]
fn pr_14782_a_rollup_without_a_record_refuses() {
    let gh = BatchGh::new("rollup/2026-12-30", "main", Vec::new(), &[]);
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("batch-record-missing:"), "{reason}");
}

/// Each required field, missing or wrong, refuses and names itself.
#[test]
fn pr_14782_record_refuses_each_missing_field() {
    // The default ruling: no tier owes load tests yet.
    assert!((1..=3).all(|t| !batch_record::load_tests_required(t)));
    let cases: Vec<(&str, Value, &str)> = vec![
        ("base_sha", with(record(), "base_sha", None), "base_sha"),
        ("members", with(record(), "members", None), "members"),
        (
            "member head",
            with(
                record(),
                "members",
                Some(json!([{"number": 7, "head": "abc"}])),
            ),
            "member #7",
        ),
        (
            "combined_head",
            with(record(), "combined_head", None),
            "combined_head",
        ),
        ("tier", with(record(), "tier", Some(json!(9))), "tier 9"),
        ("evidence", with(record(), "evidence", None), "evidence"),
        (
            "rerun",
            with(record(), "evidence.rerun", Some(json!([]))),
            "evidence.rerun is empty",
        ),
        (
            "rerun not green",
            with(
                record(),
                "evidence.rerun",
                Some(json!([{"check": "nope", "head": HEAD}])),
            ),
            "not green",
        ),
        (
            "reused why",
            with(
                record(),
                "evidence.reused",
                Some(json!([{"check": "x", "from": PRIOR_HEAD, "why": " "}])),
            ),
            "gives no `why`",
        ),
        (
            "load why",
            with(record(), "load_tests.why", None),
            "gives no `why`",
        ),
        (
            "host load reading",
            with(
                record(),
                "load_tests",
                Some(
                    json!({"required": true, "results": [{"name": "load avg", "run": "", "head": "", "result": "1.2"}]}),
                ),
            ),
            "names no run",
        ),
        ("review", with(record(), "review", None), "review"),
        (
            "review verdict",
            with(record(), "review.verdict", Some(json!("WARN"))),
            "review.verdict",
        ),
        (
            "excluded reason",
            with(
                record(),
                "excluded",
                Some(json!([{"number": 8, "reason": ""}])),
            ),
            "excluded #8",
        ),
        (
            "replay",
            with(record(), "mode", Some(json!("replay"))),
            "replay",
        ),
        (
            "unknown key",
            with(record(), "pin", Some(json!("x"))),
            "unknown field",
        ),
    ];
    for (what, rec, needle) in cases {
        let gh = rollup_with(&rec);
        let reason = refusal_of(&gh);
        assert!(
            reason.starts_with("batch-record-incomplete:"),
            "{what}: {reason}"
        );
        assert!(reason.contains(needle), "{what}: {reason}");
    }
}

/// FAILS ON 713ee76e83 (critic H3, AC9): a member-head result is never
/// reused for a combined head.
#[test]
fn pr_14782_a_member_head_result_is_not_reused() {
    let reused = json!([{"check": "trusty-mpm gate row", "from": PEER_HEAD, "why": "DOC-98"}]);
    let gh = rollup_with(&with(record(), "evidence.reused", Some(reused)));
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("batch-record-incomplete:"), "{reason}");
    assert!(reason.contains("from member head"), "{reason}");
}

/// A record by a role that is not trusted is no record.
#[test]
fn pr_14782_a_record_by_an_untrusted_author_does_not_count() {
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let gh = BatchGh::new(
        "fix/x",
        "main",
        vec![comment(&record(), "NONE", "2026-12-30T12:40:00Z")],
        &[peer],
    );
    let reason = refusal_of(&gh);
    assert!(reason.starts_with("single-with-peer:"), "{reason}");
}

/// A complete, current record merges, and the landing body carries it.
#[test]
fn pr_14782_a_complete_current_record_merges_and_lands_in_the_body() {
    let gh = rollup_with(&record());
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(
        body.starts_with("Batch rule (#14782): batch of 1"),
        "{body}"
    );
    assert!(
        body.contains(MARKER) && body.contains(BASE) && body.contains(PEER_HEAD),
        "{body}"
    );
    assert!(
        body.trim_end().ends_with(ATTRIBUTION_FOOTER.trim_end()),
        "{body}"
    );
}

// ── AC5: the allowed singles ────────────────────────────────────────────

/// A single with no compatible peer merges, and says so in the body.
#[test]
fn pr_14782_a_single_with_no_compatible_peer_merges() {
    let other_group = listed(7, false, &["trusty-search"], GROUPED);
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[other_group]);
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(
        body.starts_with("Batch rule (#14782): no compatible peer"),
        "{body}"
    );
}

/// A hold on every peer is the recorded exception: the holds are listed.
#[test]
fn pr_14782_held_peers_only_merges_and_lists_the_holds() {
    let gh = BatchGh::new(
        "fix/x",
        "main",
        Vec::new(),
        &[
            listed(7, false, &["trusty-mpm", "do-not-merge"], GROUPED),
            listed(8, true, &["hold"], GROUPED),
        ],
    );
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(
        body.contains("a hold on every peer: #7 (do-not-merge), #8 (hold)"),
        "{body}"
    );
}

/// A release PR is a recorded exception, and reads no peer list.
#[test]
fn pr_14782_a_release_pr_merges_as_an_exception() {
    for (head, release) in [
        ("release/trusty-browser-0.14.0", true),
        ("release/trusty-mpm-2.1.1-rc.1", true),
        ("release/d66", false),
        ("release/2026-07-07-workspace", false),
        ("fix/release-1.0.0", false),
    ] {
        assert_eq!(is_release_branch(head), release, "{head}");
    }
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let gh = BatchGh::new("release/trusty-browser-0.14.0", "main", Vec::new(), &[peer]);
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    assert!(!gh.called("pr list"), "{:?}", gh.seen.borrow());
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(body.contains("exception, release PR"), "{body}");
}

/// A target other than `main` is a recorded exception.
#[test]
fn pr_14782_a_non_main_target_merges_as_an_exception() {
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let gh = BatchGh::new("fix/x", "release/trusty-mpm-2.0.2", Vec::new(), &[peer]);
    assert_eq!(merge::run(&gh, &args(false)).expect("runs"), EXIT_OK);
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(
        body.contains("exception, target `release/trusty-mpm-2.0.2`"),
        "{body}"
    );
}

/// A failed peer read is an error, and nothing merges.
#[test]
fn pr_14782_a_failed_peer_list_read_refuses() {
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[]).route("pr list", failed("HTTP 502"));
    let err = merge::run(&gh, &args(false)).expect_err("an unread peer list must not pass");
    assert!(format!("{err:#}").contains("batch rule"), "{err:#}");
    assert!(!gh.merged());
}

/// Open question 1, default ruling: crate labels intersect, and no label is
/// in every group.
#[test]
fn pr_14782_same_group_is_crate_label_intersection() {
    assert!(same_group(&["trusty-mpm", "bug"], &["trusty-mpm"]));
    assert!(!same_group(&["trusty-search"], &["trusty-mpm", "rung:3"]));
    assert!(same_group(&["bug"], &["trusty-search"]));
    assert!(same_group(&["tc-services"], &["tc-services", "ws/x"]));
}

/// Ruling 3: the #12404 override is gone from the CLI.
#[test]
fn pr_14782_allow_single_merge_is_no_longer_a_flag() {
    use clap::Parser as _;
    let argv = ["trusty-mpm", "pr", "merge", "42", "--allow-single-merge"];
    assert!(crate::cli::Cli::try_parse_from(argv).is_err());
}

/// The record parser finds the newest record and reads its block.
#[test]
fn pr_14782_record_parse_reads_the_block_after_the_marker() {
    let body = format!("intro\n{MARKER}\n```json\n{}\n```\n", record());
    let parsed = batch_record::parse(&body).expect("parses");
    assert_eq!(parsed.base_sha, BASE);
    assert!(batch_record::parse("no marker").is_err());
}

/// Ruling 8 (Architect 14:26Z): only trusty-tools is gated. The same PR in
/// another repository merges with a peer, no record and `--auto`, reads no
/// peer list and no base, and its body carries no batch note.
#[test]
fn pr_14782_another_repo_is_not_gated() {
    assert!(super::is_gated("bobmatnyc/trusty-tools"));
    assert!(super::is_gated("BobMatNYC/Trusty-Tools"));
    assert!(!super::is_gated("bobmatnyc/other"));
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    let refused = BatchGh::new("fix/x", "main", Vec::new(), std::slice::from_ref(&peer));
    assert_eq!(
        merge::run(&refused, &args(false)).expect("runs"),
        EXIT_BLOCKED
    );
    let gh = BatchGh::new("fix/x", "main", Vec::new(), &[peer])
        .with_url("https://github.com/bobmatnyc/other/pull/42")
        .route(
            "pr view 42 --repo bobmatnyc/other --json headRefOid,comments,reviews",
            refused
                .routes
                .iter()
                .find(|(n, _)| n == VERDICT_READ)
                .map(|(_, r)| r.clone())
                .expect("verdict route"),
        );
    for auto in [false, true] {
        let code = merge::run(&gh, &args_in("bobmatnyc/other", auto)).expect("runs");
        assert_eq!(code, EXIT_OK, "auto={auto}: {:?}", gh.seen.borrow());
    }
    assert!(
        !gh.called("pr list") && !gh.called("api graphql"),
        "{:?}",
        gh.seen.borrow()
    );
    let body = gh.merge_body.borrow().clone().expect("a body");
    assert!(!body.contains("#14782"), "{body}");
}

/// FAILS ON 713ee76e83 (critic C3): `--repo github.com/…`, a URL or
/// `GH_REPO` (the PR view names trusty-tools while `gh repo view` names the
/// checkout) skipped every batch and staleness check.
#[test]
fn pr_14782_every_spelling_of_the_repo_is_gated() {
    for gated in [
        "github.com/bobmatnyc/trusty-tools",
        "https://github.com/bobmatnyc/trusty-tools.git",
        "git@example.com:bobmatnyc/trusty-tools.git",
        "https://github.com/bobmatnyc/trusty-tools/pull/5",
        "{owner}/{repo}",
        "$REPO",
        "",
    ] {
        assert!(super::is_gated(gated), "{gated}");
    }
    for free in ["bobmatnyc/other", "github.com/someone/else"] {
        assert!(!super::is_gated(free), "{free}");
    }
    assert_eq!(
        super::literal_repo("github.com/bobmatnyc/trusty-tools").as_deref(),
        Some("bobmatnyc/trusty-tools")
    );
    let verdicts = |gh: &BatchGh| {
        gh.routes
            .iter()
            .find(|(n, _)| n == VERDICT_READ)
            .map(|(_, r)| r.clone())
            .expect("verdict route")
    };
    let peer = listed(7, false, &["trusty-mpm"], GROUPED);
    for spelling in [
        "github.com/bobmatnyc/trusty-tools",
        "https://github.com/bobmatnyc/trusty-tools",
    ] {
        let base = BatchGh::new("fix/x", "main", Vec::new(), std::slice::from_ref(&peer));
        let read = verdicts(&base);
        let needle = format!("pr view 42 --repo {spelling} --json headRefOid,comments,reviews");
        let gh = base.route(&needle, read);
        let code = merge::run(&gh, &args_in(spelling, false)).expect("runs");
        assert_eq!(code, EXIT_BLOCKED, "{spelling}: {:?}", gh.seen.borrow());
        assert!(!gh.merged(), "{spelling}");
    }
    // `GH_REPO=bobmatnyc/trusty-tools` from a checkout of `someone/else`.
    let base = BatchGh::new("fix/x", "main", Vec::new(), &[peer]);
    let read = verdicts(&base);
    let gh = base
        .route("pr view 42 --json headRefOid,comments,reviews", read)
        .route("repo view", ok("someone/else\n"));
    let mut no_repo = args(false);
    no_repo.repo = None;
    assert_eq!(merge::run(&gh, &no_repo).expect("runs"), EXIT_BLOCKED);
    assert!(!gh.merged(), "{:?}", gh.seen.borrow());
}
