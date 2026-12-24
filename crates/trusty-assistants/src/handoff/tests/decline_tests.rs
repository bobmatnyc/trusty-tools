//! Declining a pending handoff proposal (#13350).
//!
//! Why: a proposal could only be approved; the owner had no way to say no,
//! so a proposal he did not want stayed pending for good.
//! What: decline by key, the refused approve after it, the decline read back
//! from a reopened store, a repeated decline, a decline whose write fails, a
//! decline after a dispatch, and a decline racing an approve on one key.
//! Test: this module IS the test surface.

use super::super::approvals::{
    ApprovalError, ApprovalRecord, Approvals, ApproveStep, Decision, Proposal, approve,
    approve_step, propose,
};
use super::super::decline::{DeclineVia, decline};
use super::super::{CallError, Clients, HandoffReport, Target};
use super::{FakeArchitect, FakeTc, FakeTm, TestGate, home};
use crate::assistants::AssistantHome;

/// Point `home`'s `project_dir` at `dir`.
fn set_project(home: &AssistantHome, dir: &std::path::Path) {
    let body = format!("id = \"assistant\"\nproject_dir = \"{}\"\n", dir.display());
    std::fs::write(home.config_path(), body).expect("config");
}

/// A home with one pending `tc` proposal under key `k`; keep the project dir.
async fn proposed() -> (tempfile::TempDir, tempfile::TempDir, AssistantHome) {
    let (root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, project.path());
    // See #12453: the instance home stands in for the user home.
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    (root, project, home)
}

/// Approve `k` behind a granted gate.
async fn approve_k(
    home: &AssistantHome,
    tm: &FakeTm,
    tc: &FakeTc,
) -> Result<HandoffReport, ApprovalError> {
    let architect = FakeArchitect::default();
    let gate = TestGate::granted();
    let clients = Clients {
        tm,
        tc,
        architect: &architect,
    };
    approve(home, Some(home.path()), "k", clients, &gate.gate()).await
}

/// `k` as a freshly opened store reads it, as a restarted daemon would.
async fn reopened(home: &AssistantHome) -> Proposal {
    Approvals::open(&Approvals::path_for(home))
        .await
        .expect("approvals")
        .proposals()
        .remove("k")
        .expect("proposal k")
}

/// The store's raw lines.
fn lines(home: &AssistantHome) -> Vec<String> {
    std::fs::read_to_string(Approvals::path_for(home))
        .expect("store")
        .lines()
        .map(str::to_string)
        .collect()
}

/// Why: #13350 criterion 1 — the owner declines a pending proposal by key;
/// the decline is recorded and nothing is dispatched.
/// Test: itself.
#[tokio::test]
async fn a_declined_proposal_is_recorded_and_never_dispatches() {
    let (_root, _project, home) = proposed().await;

    let report = decline(&home, "k", DeclineVia::Cli).await.expect("decline");
    assert_eq!(report.key, "k");

    let proposal = reopened(&home).await;
    assert_eq!(
        proposal.declined_at.as_deref(),
        Some(report.declined_at.as_str())
    );
    assert!(
        proposal.decision.as_ref().is_some_and(Decision::is_final),
        "a declined proposal must read as final: {:?}",
        proposal.decision
    );
    assert_eq!(lines(&home).len(), 2, "one proposed and one declined line");
}

/// Why: #13350 criterion 3 — approving a declined key is refused, and the
/// refusal sends nothing and writes nothing.
/// Test: itself.
#[tokio::test]
async fn approving_a_declined_key_is_refused_and_sends_nothing() {
    let (_root, _project, home) = proposed().await;
    decline(&home, "k", DeclineVia::Chat)
        .await
        .expect("decline");
    let before = lines(&home);
    let (tm, tc) = (FakeTm::default(), FakeTc::default());

    let err = approve_k(&home, &tm, &tc)
        .await
        .expect_err("approve refused");
    assert!(
        matches!(err, ApprovalError::Declined { ref key } if key == "k"),
        "{err}"
    );
    assert!(tc.seen().is_empty() && tm.seen().is_empty());
    assert_eq!(lines(&home), before);
}

/// Why: #13350 criterion 6 — the decline lives in the store, so a reopened
/// store (a restarted daemon) still reads it declined, the review says so,
/// and approve still refuses.
/// Test: itself.
#[tokio::test]
async fn a_decline_survives_a_reopen_of_the_store() {
    let (_root, _project, home) = proposed().await;
    decline(&home, "k", DeclineVia::Cli).await.expect("decline");

    assert!(reopened(&home).await.declined_at.is_some());
    let (tm, tc, architect) = (
        FakeTm::default(),
        FakeTc::default(),
        FakeArchitect::default(),
    );
    let gate = TestGate::granted();
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    let step = approve_step(&home, Some(home.path()), "k", false, clients, &gate.gate())
        .await
        .expect("review");
    let ApproveStep::Review(text) = step else {
        panic!("a review was expected");
    };
    assert!(text.contains("status: declined"), "{text}");
    let err = approve_k(&home, &tm, &tc).await.expect_err("refused");
    assert!(matches!(err, ApprovalError::Declined { .. }), "{err}");
    assert!(tc.seen().is_empty());
}

/// Why: #13350 criterion 7 — declining (or cancelling) a declined proposal
/// again writes nothing and answers exactly as the first decline did.
/// Test: itself.
#[tokio::test]
async fn declining_twice_is_a_no_op_with_the_same_answer() {
    let (_root, _project, home) = proposed().await;
    let first = decline(&home, "k", DeclineVia::Cli).await.expect("decline");
    let after_first = lines(&home);

    let again = decline(&home, "k", DeclineVia::Chat)
        .await
        .expect("decline again");
    assert_eq!(again, first);
    assert_eq!(lines(&home), after_first, "a repeated decline wrote a line");
}

/// Why: #13350 fail closed — a decline whose store cannot be opened (mode
/// 0400, so it fails at open, before the append) reports the error, records
/// nothing, and leaves the proposal pending; it never answers as if it had
/// declined. The append arm is
/// `a_failed_decline_append_records_nothing_and_approve_still_works`.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_decline_open_reports_the_error_and_records_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, _project, home) = proposed().await;
    let path = Approvals::path_for(&home);
    let before = lines(&home);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).expect("chmod");
    // A superuser writes through the mode; the failure cannot be staged.
    if std::fs::OpenOptions::new().append(true).open(&path).is_ok() {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        eprintln!("skipped: the store stays writable at mode 0400 for this user");
        return;
    }

    let result = decline(&home, "k", DeclineVia::Cli).await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let err = result.expect_err("a failed write must not answer declined");
    assert!(
        matches!(err, ApprovalError::DeclineNotRecorded { ref key, .. } if key == "k"),
        "{err}"
    );
    assert_eq!(lines(&home), before);
    let proposal = reopened(&home).await;
    assert_eq!((proposal.declined_at, proposal.decision), (None, None));
}

/// Why: #13350 criterion 5 — approve is unchanged and a dispatched
/// proposal cannot be declined afterwards.
/// Test: itself.
#[tokio::test]
async fn a_dispatched_proposal_cannot_be_declined() {
    let (_root, _project, home) = proposed().await;
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let report = approve_k(&home, &tm, &tc).await.expect("approve");
    assert_eq!(report.handle, "tc-1");
    let before = lines(&home);

    let err = decline(&home, "k", DeclineVia::Cli)
        .await
        .expect_err("decline refused");
    assert!(matches!(err, ApprovalError::AlreadyDecided { .. }), "{err}");
    assert_eq!(lines(&home), before);
    assert_eq!(reopened(&home).await.declined_at, None);
}

/// Why: #13350 review — approve dispatched (or may have) but lost its
/// `decided` line, so the approvals store still reads the key as pending.
/// The handoff ledger records the send, so the decline is refused and
/// writes nothing, rather than saying nothing was handed off.
/// Test: itself.
#[tokio::test]
async fn a_dispatch_with_a_lost_decided_line_cannot_be_declined() {
    for fail in [None, Some(CallError::Unknown("read timed out".into()))] {
        let (_root, _project, home) = proposed().await;
        let (tm, tc) = (FakeTm::default(), FakeTc::default());
        if let Some(e) = fail {
            tc.fail_next(e);
        }
        let _ = approve_k(&home, &tm, &tc).await;
        // Drop the `decided` line, as if approve's write had failed.
        let first = lines(&home).remove(0);
        std::fs::write(Approvals::path_for(&home), format!("{first}\n")).expect("rewrite");
        assert_eq!(reopened(&home).await.decision, None, "staged as pending");

        let err = decline(&home, "k", DeclineVia::Cli)
            .await
            .expect_err("a sent key must not be declined");
        assert!(
            matches!(err, ApprovalError::AlreadyDecided { ref outcome, .. } if outcome.contains("handoff ledger")),
            "{err}"
        );
        assert_eq!(lines(&home), vec![first]);
    }
}

/// Why: #13350 review — the append error arm of the decline, reached after
/// the store opened (the 0400 tests fail at open): it returns
/// `DeclineNotRecorded`, writes nothing, and the proposal can still be
/// approved.
/// Test: itself.
#[tokio::test]
async fn a_failed_decline_append_records_nothing_and_approve_still_works() {
    let (_root, _project, home) = proposed().await;
    let before = lines(&home);
    super::super::decline::test_seam::FAIL_APPEND.with(|fail| fail.set(true));

    let err = decline(&home, "k", DeclineVia::Cli)
        .await
        .expect_err("a failed append must not answer declined");
    assert!(
        matches!(err, ApprovalError::DeclineNotRecorded { ref key, .. } if key == "k"),
        "{err}"
    );
    assert!(
        !super::super::decline::test_seam::FAIL_APPEND.with(|fail| fail.get()),
        "seam not reached"
    );
    assert_eq!(lines(&home), before);
    let proposal = reopened(&home).await;
    assert_eq!((proposal.declined_at, proposal.decision), (None, None));

    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    approve_k(&home, &tm, &tc)
        .await
        .expect("approve after a failed decline");
    assert_eq!(tc.seen().len(), 1);
}

/// Why: #13350 review — a failed dispatch sent nothing, so it can be
/// declined; approving it again is then refused, and the decline holds in a
/// reopened store.
/// Test: itself.
#[tokio::test]
async fn a_failed_dispatch_can_be_declined_and_then_never_approved() {
    let (_root, _project, home) = proposed().await;
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    tc.fail_next(CallError::NotSent("no tcode daemon".into()));
    approve_k(&home, &tm, &tc)
        .await
        .expect_err("the dispatch fails");
    assert!(matches!(
        reopened(&home).await.decision,
        Some(Decision::Failed { .. })
    ));

    decline(&home, "k", DeclineVia::Cli)
        .await
        .expect("a failed dispatch can be declined");
    let retry = FakeTc::default();
    let err = approve_k(&home, &tm, &retry)
        .await
        .expect_err("approve refused");
    assert!(matches!(err, ApprovalError::Declined { .. }), "{err}");
    assert!(retry.seen().is_empty());
    assert!(reopened(&home).await.declined_at.is_some());
}

/// Why: #13350 — an unknown key declines nothing.
/// Test: itself.
#[tokio::test]
async fn an_unknown_key_is_refused_by_decline() {
    let (_root, _project, home) = proposed().await;
    let err = decline(&home, "other", DeclineVia::Cli)
        .await
        .expect_err("unknown key");
    assert!(
        matches!(err, ApprovalError::UnknownProposal { .. }),
        "{err}"
    );
    assert_eq!(lines(&home).len(), 1);
}

/// Why: #13350 — a decline and an approve racing on one key resolve to one
/// outcome under the store lock: either the dispatch happens and the
/// decline is refused, or the decline lands and nothing is sent.
/// Test: itself.
#[tokio::test]
async fn a_decline_racing_an_approve_resolves_to_one_outcome() {
    for _ in 0..8 {
        let (_root, _project, home) = proposed().await;
        let (tm, tc) = (FakeTm::default(), FakeTc::default());
        let (approved, declined) = tokio::join!(
            approve_k(&home, &tm, &tc),
            decline(&home, "k", DeclineVia::Cli)
        );
        let decided = lines(&home)
            .iter()
            .filter(|l| l.contains("\"kind\":\"decided\""))
            .count();
        assert_eq!(decided, 1, "exactly one decided line");
        match (approved, declined) {
            (Ok(_), Err(ApprovalError::AlreadyDecided { .. })) => {
                assert_eq!(tc.seen().len(), 1);
            }
            (Err(ApprovalError::Declined { .. }), Ok(_)) => {
                assert!(tc.seen().is_empty());
            }
            (a, d) => panic!("not exactly one outcome: approve {a:?}, decline {d:?}"),
        }
    }
}

/// Why: #13350 store compatibility — the decline line is a `decided` line
/// with a final `outcome_unknown` result, so a binary that predates the
/// decline (it ignores the `declined` field) refuses to approve it.
/// Test: itself.
#[tokio::test]
async fn a_decline_line_reads_as_final_to_an_older_reader() {
    let (_root, _project, home) = proposed().await;
    decline(&home, "k", DeclineVia::Cli).await.expect("decline");
    let last = lines(&home).pop().expect("a line");
    let mut value: serde_json::Value = serde_json::from_str(&last).expect("json");
    assert_eq!(value["kind"], "decided");
    assert_eq!(value["result"]["outcome"], "outcome_unknown");
    assert_eq!(value["declined"]["via"], "cli");

    // What an older reader sees: the same line without the new field.
    value.as_object_mut().expect("object").remove("declined");
    let old: ApprovalRecord = serde_json::from_value(value).expect("older schema");
    let ApprovalRecord::Decided { result, .. } = old else {
        panic!("a decided line was expected");
    };
    assert!(result.is_final(), "{result:?}");
}
