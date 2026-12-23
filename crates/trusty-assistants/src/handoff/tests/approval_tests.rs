//! Approval-gated handoffs against fakes at the client boundary (#12453).

use super::super::approvals::{
    ApprovalError, Approvals, ApproveStep, Decision, approve, approve_step, propose,
    replayed_notice, report_json, shown_error, task_hash,
};
use super::super::{Clients, HandoffReport, Ledger, Target, TmSessionUse};
use super::{FakeArchitect, FakeTc, FakeTm, Seen, TestGate, home};
use crate::assistants::AssistantHome;

// See #12453: every propose and approve here passes `Some(home.path())` as the
// user home, an existing directory no test project_dir contains.

/// Point `home`'s `project_dir` at a fresh directory, or clear it (`None`).
fn set_project(home: &AssistantHome, project: Option<&std::path::Path>) {
    let body = match project {
        Some(dir) => format!("id = \"assistant\"\nproject_dir = \"{}\"\n", dir.display()),
        None => "id = \"assistant\"\n".to_string(),
    };
    std::fs::write(home.config_path(), body).expect("config");
}

async fn run(
    home: &AssistantHome,
    tm: &FakeTm,
    tc: &FakeTc,
    key: &str,
) -> Result<HandoffReport, ApprovalError> {
    let architect = FakeArchitect::default();
    // #13004: every approve passes a granted presence gate.
    let gate = TestGate::granted();
    // See #12453: the instance home stands in for the user home, never `$HOME`.
    approve(
        home,
        Some(home.path()),
        key,
        Clients {
            tm,
            tc,
            architect: &architect,
        },
        &gate.gate(),
    )
    .await
}

/// Why: M3.3 — approve hands the recorded task to the recorded target with
/// the proposal's key, once, and records the decision.
/// Test: itself.
#[tokio::test]
async fn approve_dispatches_the_proposal_once() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());

    let report = run(&home, &tm, &tc, "k").await.expect("approve");
    assert_eq!((report.key.as_str(), report.handle.as_str()), ("k", "tc-1"));
    assert!(!report.replayed);
    assert_eq!(
        tc.seen(),
        vec![Seen::Run {
            task: "build it".into(),
            project: Some(project.path().to_path_buf()),
        }]
    );
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals();
    assert_eq!(
        proposals["k"].decision,
        Some(Decision::Dispatched {
            handle: "tc-1".into(),
            replayed: false
        })
    );
    assert!(tm.seen().is_empty());
}

/// Why: the target decision — a `tm` proposal reaches tm on approve.
/// Test: itself.
/// Why: #13006 scope repair — the printable-ASCII key rule is the
/// Architect verifier's; a tm key `validate_key` accepts (here with a space)
/// is approved and dispatched as at 5b701e81e4. The Architect direction is
/// `every_refusal_sends_nothing_and_records_nothing` (`bad key`).
/// Test: itself.
#[tokio::test]
async fn a_key_with_a_space_is_approved_and_dispatched_for_tm() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(
        &home,
        Some(home.path()),
        Target::Tm,
        Some("a b"),
        "triage it",
    )
    .await
    .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let report = run(&home, &tm, &tc, "a b").await.expect("approve");
    assert_eq!(report.key, "a b");
    assert_eq!(
        tm.seen(),
        vec![Seen::New {
            repo: project.path().to_path_buf(),
            task: "triage it".into(),
        }]
    );
}

#[tokio::test]
async fn a_tm_proposal_dispatches_to_tm_on_approve() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tm, Some("k"), "triage it")
        .await
        .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let report = run(&home, &tm, &tc, "k").await.expect("approve");
    assert_eq!(report.tm_session, Some(TmSessionUse::Created));
    assert_eq!(
        tm.seen(),
        vec![Seen::New {
            repo: project.path().to_path_buf(),
            task: "triage it".into(),
        }]
    );
    assert!(tc.seen().is_empty());
}

/// Why: #12453 AC2 — a task changed after the proposal no longer matches
/// its recorded hash, and approve dispatches nothing.
/// Test: itself.
#[tokio::test]
async fn a_changed_task_hash_is_refused_at_approve() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    let path = Approvals::path_for(&home);
    let raw = std::fs::read_to_string(&path).expect("read");
    assert!(raw.contains(&task_hash("build it")));
    std::fs::write(&path, raw.replace("build it", "delete it")).expect("tamper");

    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let err = run(&home, &tm, &tc, "k").await.expect_err("refused");
    assert!(
        matches!(err, ApprovalError::TaskHashMismatch { .. }),
        "{err:?}"
    );
    assert!(tc.seen().is_empty());
    assert!(!Ledger::path_for(&home).exists());
}

/// Why: #12453 AC2 — a decision lost after the dispatch (a crash before the
/// `decided` line) leaves the proposal pending; approving again returns the
/// first handle from the handoff ledger and dispatches nothing new.
/// Test: itself.
#[tokio::test]
async fn a_lost_decision_replays_without_a_second_dispatch() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let first = run(&home, &tm, &tc, "k").await.expect("first");

    let path = Approvals::path_for(&home);
    let raw = std::fs::read_to_string(&path).expect("read");
    let proposed_only = raw.lines().next().expect("proposed line");
    std::fs::write(&path, format!("{proposed_only}\n")).expect("drop decision");

    let again = run(&home, &tm, &tc, "k").await.expect("again");
    assert_eq!((again.handle, again.replayed), (first.handle, true));
    assert_eq!(tc.seen().len(), 1, "dispatched twice");
}

/// Why: #12453 AC2 — a second approve of a dispatched key returns the first
/// result (`replayed: true`) and dispatches nothing; a key whose outcome is
/// unknown is still refused, and an unknown key is refused.
/// Test: itself.
#[tokio::test]
async fn approving_twice_replays_the_first_result_without_a_second_dispatch() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let first = run(&home, &tm, &tc, "k").await.expect("first");
    let again = run(&home, &tm, &tc, "k").await.expect("replayed");
    assert_eq!(
        (again.key.as_str(), again.handle.as_str(), again.replayed),
        ("k", first.handle.as_str(), true)
    );
    assert_eq!(again.target, Target::Tc);
    assert_eq!(tc.seen().len(), 1, "dispatched twice");

    propose(&home, Some(home.path()), Target::Tc, Some("u"), "check it")
        .await
        .expect("propose");
    let path = Approvals::path_for(&home);
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw.push_str(
        "{\"kind\":\"decided\",\"v\":1,\"key\":\"u\",\"at\":\"t\",\
         \"result\":{\"outcome\":\"outcome_unknown\",\"error\":\"lost\"}}\n",
    );
    std::fs::write(&path, raw).expect("decide");
    let err = run(&home, &tm, &tc, "u")
        .await
        .expect_err("unknown outcome");
    assert!(
        matches!(&err, ApprovalError::AlreadyDecided { outcome, .. } if outcome.contains("lost")),
        "{err:?}"
    );
    assert_eq!(tc.seen().len(), 1);

    let err = run(&home, &tm, &tc, "nope").await.expect_err("unknown");
    assert!(
        matches!(err, ApprovalError::UnknownProposal { .. }),
        "{err:?}"
    );
}

/// Why: #12453 — `ta approve` without `--yes` shows the proposal and hands
/// nothing off: no client is called and the handoff ledger is not created.
/// Test: itself.
#[tokio::test]
async fn approve_without_yes_shows_the_proposal_and_dispatches_nothing() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(
        &home,
        Some(home.path()),
        Target::Tm,
        Some("k"),
        "triage the flaky test",
    )
    .await
    .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());

    let architect = FakeArchitect::default();
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    let gate = TestGate::granted();
    let step = approve_step(&home, Some(home.path()), "k", false, clients, &gate.gate())
        .await
        .expect("review");
    let ApproveStep::Review(text) = step else {
        panic!("dispatched without --yes: {step:?}");
    };
    // #13004: a review never asks for presence.
    assert!(gate.asked().is_empty(), "{:?}", gate.asked());
    assert!(text.contains("triage the flaky test"), "{text}");
    assert!(text.contains("target: tm"), "{text}");
    assert!(text.contains("--yes"), "{text}");
    assert!(tm.seen().is_empty() && tc.seen().is_empty());
    assert!(!Ledger::path_for(&home).exists());
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals();
    assert_eq!(proposals["k"].decision, None);
}

/// Why: #12453 AC3 — no `project_dir`, no proposal and no dispatch: propose
/// refuses, and approve refuses a proposal whose instance lost its
/// `project_dir` since.
/// Test: itself.
#[tokio::test]
async fn an_unset_project_dir_is_refused_by_propose_and_approve() {
    let (_root, home) = home();
    let err = propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect_err("no project");
    assert!(
        matches!(err, ApprovalError::ProjectDirUnset { .. }),
        "{err:?}"
    );
    assert!(!Approvals::path_for(&home).exists());

    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    set_project(&home, None);
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let err = run(&home, &tm, &tc, "k").await.expect_err("no project");
    assert!(
        matches!(err, ApprovalError::ProjectDirUnset { .. }),
        "{err:?}"
    );
    assert!(tc.seen().is_empty() && tm.seen().is_empty());
    assert!(!Ledger::path_for(&home).exists());
}

/// Why: a reused proposal key with a different task is refused, and the
/// same proposal again is not recorded twice.
/// Test: itself.
#[tokio::test]
async fn a_reused_proposal_key_must_match() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    let first = propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("propose");
    let again = propose(&home, Some(home.path()), Target::Tc, Some("k"), "build it")
        .await
        .expect("same");
    assert!(first.created && !again.created);
    let err = propose(&home, Some(home.path()), Target::Tc, Some("k"), "other")
        .await
        .expect_err("conflict");
    assert!(matches!(err, ApprovalError::KeyConflict { .. }), "{err:?}");
    let raw = std::fs::read_to_string(Approvals::path_for(&home)).expect("read");
    assert_eq!(raw.lines().count(), 1);
}

/// Why: #13006 finding 1 — `ta approve --yes` echoed a replayed key raw, so
/// a bidirectional override reached the owner's terminal.
/// Test: itself.
#[test]
fn a_replayed_notice_escapes_a_bidi_key() {
    let line = replayed_notice("k\u{202E}fdp.exe");
    assert!(!line.contains('\u{202E}'), "{line:?}");
    assert!(line.contains("k\\u{202e}fdp.exe"), "{line:?}");
}

/// Why: #13006 finding 2 — the review printed the raw task, so a control
/// character in it reached the owner's terminal; the stored task stays raw.
/// Test: itself.
#[tokio::test]
async fn the_review_escapes_control_characters_in_the_task() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    set_project(&home, Some(project.path()));
    let (key, task) = ("k\u{202E}x", "fix it\u{1b}[2Kfake\nsecond line");
    propose(&home, Some(home.path()), Target::Tm, Some(key), task)
        .await
        .expect("propose");
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let architect = FakeArchitect::default();
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    let gate = TestGate::granted();
    let step = approve_step(&home, Some(home.path()), key, false, clients, &gate.gate())
        .await
        .expect("review");
    let ApproveStep::Review(text) = step else {
        panic!("dispatched without --yes: {step:?}");
    };
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(
        text.contains("fix it\\u{1b}[2Kfake\nsecond line"),
        "{text:?}"
    );
    assert!(!text.contains('\u{202E}'), "{text:?}");
    assert!(text.contains("key: k\\u{202e}x\n"), "{text:?}");
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals();
    assert_eq!(proposals[key].task, task);
}

/// Why: #13006 — an approve or handoff error printed on the owner's terminal
/// held a raw bidirectional key; the error's own text stays unchanged.
/// Test: itself.
#[test]
fn an_error_line_escapes_a_bidi_key() {
    let key = "k\u{202E}x".to_string();
    let error = ApprovalError::UnknownProposal { key: key.clone() };
    let raw = error.to_string();
    assert!(raw.contains('\u{202E}'), "{raw:?}");
    let line = format!("{:?}", shown_error(error.into()));
    assert!(!line.contains('\u{202E}'), "{line:?}");
    assert!(
        line.contains("no proposal with key `k\\u{202e}x`"),
        "{line:?}"
    );
    assert_eq!(ApprovalError::UnknownProposal { key }.to_string(), raw);
}

/// A tm report carrying `key`.
fn report_with_key(key: &str) -> HandoffReport {
    HandoffReport {
        key: key.to_string(),
        target: Target::Tm,
        handle: "session-1".to_string(),
        tm_session: None,
        replayed: false,
    }
}

/// Why: #13006 — the printed report held a raw bidirectional key.
/// Test: itself.
#[test]
fn a_report_json_escapes_a_bidi_key() {
    let key = "k\u{202E}x";
    let json = report_json(&report_with_key(key)).expect("json");
    assert!(!json.contains('\u{202E}'), "{json:?}");
    assert!(json.contains("k\\u202ex"), "{json:?}");
    let value: serde_json::Value = serde_json::from_str(&json).expect("decode");
    assert_eq!(value["key"], key);
}

/// Why: #13006 — an ASCII-only report prints exactly as before.
/// Test: itself.
#[test]
fn an_ascii_report_json_is_unchanged() {
    let report = report_with_key("k-1");
    let plain = serde_json::to_string(&report).expect("plain");
    assert_eq!(report_json(&report).expect("json"), plain);
}

/// Why: #13006 — a character above U+FFFF is escaped as a surrogate pair.
/// Test: itself.
#[test]
fn a_report_json_escapes_above_u_ffff_as_a_surrogate_pair() {
    let key = "k\u{E0001}x";
    let json = report_json(&report_with_key(key)).expect("json");
    assert!(!json.contains('\u{E0001}'), "{json:?}");
    assert!(json.contains("k\\udb40\\udc01x"), "{json:?}");
    let value: serde_json::Value = serde_json::from_str(&json).expect("decode");
    assert_eq!(value["key"], key);
}
