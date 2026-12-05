//! The Architect handoff target against a fake at the client boundary
//! (#12453 M22). No test reaches a real Architect.

use serde_json::json;

use super::super::approvals::{ApprovalError, Approvals, Decision, approve, approve_step, propose};
use super::super::architect::{ARCHITECT_MAX_TEXT, decode_send};
use super::super::{CallError, Clients, HandoffReport, Ledger, Target};
use super::{FakeArchitect, FakeTc, FakeTm, home};
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// Approve `key` with `architect` and fakes for tm and tc.
async fn send(
    home: &AssistantHome,
    architect: &FakeArchitect,
    key: &str,
) -> Result<HandoffReport, ApprovalError> {
    let (tm, tc) = (FakeTm::default(), FakeTc::default());
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect,
    };
    approve(home, key, clients).await
}

/// The number of `proposed` lines in `home`'s approvals ledger.
fn proposed_lines(home: &AssistantHome) -> usize {
    std::fs::read_to_string(Approvals::path_for(home))
        .expect("approvals")
        .lines()
        .filter(|l| l.contains("\"kind\":\"proposed\""))
        .count()
}

/// Why: M22 items 1–3 — an Architect proposal needs no project dir, sends
/// nothing until approved, then sends once with the assistant id, thread,
/// channel, request and authority; a second approve or a repeated proposal
/// with the same key sends nothing new.
/// Test: itself.
#[tokio::test]
async fn an_architect_proposal_sends_once_on_approve() {
    let (_root, home) = home();
    let first = propose(
        &home,
        Target::Architect,
        Some("k"),
        "add a retry to the fetcher",
    )
    .await
    .expect("propose");
    assert!(first.created);
    assert_eq!(first.project_dir, None);
    let again = propose(
        &home,
        Target::Architect,
        Some("k"),
        "add a retry to the fetcher",
    )
    .await
    .expect("same key");
    assert!(!again.created);
    assert_eq!(proposed_lines(&home), 1);
    assert!(!Ledger::path_for(&home).exists());

    let architect = FakeArchitect::default();
    let review = approve_step(
        &home,
        "k",
        false,
        Clients {
            tm: &FakeTm::default(),
            tc: &FakeTc::default(),
            architect: &architect,
        },
    )
    .await
    .expect("review");
    assert!(format!("{review:?}").contains("thread: ta-ask:izzie"));
    assert!(architect.seen().is_empty(), "a review sent the proposal");

    let report = send(&home, &architect, "k").await.expect("approve");
    assert_eq!(
        (report.handle.as_str(), report.replayed, report.target),
        ("arch-1", false, Target::Architect)
    );
    let seen = architect.seen();
    assert_eq!(seen.len(), 1);
    let (sender, text) = &seen[0];
    assert_eq!(sender, "izzie");
    for want in [
        "assistant: izzie",
        "thread: ta-ask:izzie",
        "channel: ta-ask",
        "key: k",
        "authority: advisory",
        "did not do this work",
        "request:\nadd a retry to the fetcher",
    ] {
        assert!(text.contains(want), "missing `{want}` in {text}");
    }

    let replay = send(&home, &architect, "k").await.expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.handle, "arch-1");
    let late = propose(
        &home,
        Target::Architect,
        Some("k"),
        "add a retry to the fetcher",
    )
    .await
    .expect("late");
    assert!(!late.created);
    assert_eq!(architect.seen().len(), 1, "sent twice");
    assert_eq!(proposed_lines(&home), 1);
}

/// Why: M22 item 5, the Fail-Open Check — a failed send must not mark the
/// proposal sent. The error names the cause, the decision is `failed`, and a
/// retry with the same key sends it. Fails if a failed send is recorded as
/// dispatched: the retry would then replay without sending.
/// Test: itself.
#[tokio::test]
async fn a_failed_architect_send_stays_pending_and_a_retry_sends_it() {
    let (_root, home) = home();
    propose(&home, Target::Architect, Some("k"), "fix the flaky test")
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    architect.fail_next(CallError::NotSent(
        "architect_send: failed: inbox unwritable".into(),
    ));

    let err = send(&home, &architect, "k").await.expect_err("send failed");
    assert!(err.to_string().contains("inbox unwritable"), "{err}");
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals();
    assert!(
        matches!(&proposals["k"].decision, Some(Decision::Failed { error }) if error.contains("inbox unwritable")),
        "{:?}",
        proposals["k"].decision
    );

    let retry = send(&home, &architect, "k").await.expect("retry");
    assert!(!retry.replayed, "a failed send was recorded as sent");
    assert_eq!(retry.handle, "arch-2");
    assert_eq!(architect.seen().len(), 2);
}

/// Why: M22 item 3 — `[architect] authority` defaults to `advisory`, an
/// unknown value is refused when `config.toml` is loaded (and nothing is
/// proposed), and a known value reaches the message.
/// Test: itself.
#[tokio::test]
async fn an_unknown_authority_is_refused_at_config_load() {
    let (_root, home) = home();
    std::fs::write(
        home.config_path(),
        "id = \"izzie\"\n[architect]\nauthority = \"boss\"\n",
    )
    .expect("config");
    let err = read_home_config(&home).expect_err("bad authority");
    let text = err.to_string();
    assert!(
        text.contains("`boss`") && text.contains("advisory, route"),
        "{text}"
    );
    let err = propose(&home, Target::Architect, Some("k"), "x")
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("`boss`"), "{err}");
    assert!(!Approvals::path_for(&home).exists());

    std::fs::write(
        home.config_path(),
        "id = \"izzie\"\n[architect]\nauthority = \"route\"\n",
    )
    .expect("config");
    propose(&home, Target::Architect, Some("k"), "x")
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    send(&home, &architect, "k").await.expect("approve");
    assert!(architect.seen()[0].1.contains("authority: route"));
}

/// Why: a message the Architect would refuse could never be sent, so it is
/// refused at propose and nothing is recorded.
/// Test: itself.
#[tokio::test]
async fn a_message_the_architect_would_refuse_is_never_proposed() {
    let (_root, home) = home();
    let long = "x".repeat(ARCHITECT_MAX_TEXT);
    let bell = format!("ring{}it", char::from(7u8));
    for task in [long.as_str(), bell.as_str()] {
        let err = propose(&home, Target::Architect, Some("k"), task)
            .await
            .expect_err("refused");
        assert!(
            matches!(err, ApprovalError::ArchitectRefusal { .. }),
            "{err:?}"
        );
    }
    assert!(!Approvals::path_for(&home).exists());
}

/// Why: only a `queued id=…` answer is a send; a refusal is `NotSent` with
/// the Architect's text, and anything else is `Unknown`.
/// Test: itself.
#[test]
fn architect_send_answers_decode() {
    let ok =
        json!({ "content": [{ "type": "text", "text": "queued id=abc123 kind=question. x" }] });
    assert_eq!(decode_send(&ok), Ok("abc123".to_string()));
    let refused = json!({
        "content": [{ "type": "text", "text": "refused: sender must match" }],
        "isError": true
    });
    assert!(
        matches!(decode_send(&refused), Err(CallError::NotSent(m)) if m.contains("sender must match"))
    );
    let odd = json!({ "content": [{ "type": "text", "text": "hello" }] });
    assert!(matches!(decode_send(&odd), Err(CallError::Unknown(_))));
}
