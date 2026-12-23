//! The Architect handoff target against a fake at the client boundary
//! (#12453 M22). No test reaches a real Architect.

use serde_json::json;

use super::super::approvals::{ApprovalError, Approvals, Decision, approve, approve_step, propose};
use super::super::architect::{ARCHITECT_MAX_TEXT, classify_send_error, decode_send};
use super::super::clients::connect_stdio;
use super::super::{CallError, Clients, HandoffReport, Ledger, Target};
use super::{FakeArchitect, FakeTc, FakeTm, TestGate, home};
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
    // #13004: every approve passes a granted presence gate.
    let gate = TestGate::granted();
    approve(home, None, key, clients, &gate.gate()).await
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
        None,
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
        None,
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
        None,
        "k",
        false,
        Clients {
            tm: &FakeTm::default(),
            tc: &FakeTc::default(),
            architect: &architect,
        },
        &TestGate::granted().gate(),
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
        None,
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
    propose(
        &home,
        None,
        Target::Architect,
        Some("k"),
        "fix the flaky test",
    )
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

/// Why: M22 item 3 — `[architect] authority` accepts only `advisory` (the
/// default); any other value, `route` included, is refused when
/// `config.toml` is loaded and nothing is proposed.
/// Test: itself.
#[tokio::test]
async fn an_unknown_authority_is_refused_at_config_load() {
    let (_root, home) = home();
    // #12453 M22: `route` was removed, so it is refused like any unknown value.
    for bad in ["boss", "route"] {
        std::fs::write(
            home.config_path(),
            format!("id = \"izzie\"\n[architect]\nauthority = \"{bad}\"\n"),
        )
        .expect("config");
        let err = read_home_config(&home).expect_err("bad authority");
        let text = err.to_string();
        assert!(
            text.contains(&format!("`{bad}`")) && text.contains("accepts only: advisory"),
            "{text}"
        );
        let err = propose(&home, None, Target::Architect, Some("k"), "x")
            .await
            .expect_err("refused");
        assert!(err.to_string().contains(&format!("`{bad}`")), "{err}");
        assert!(!Approvals::path_for(&home).exists());
    }

    std::fs::write(
        home.config_path(),
        "id = \"izzie\"\n[architect]\nauthority = \"advisory\"\n",
    )
    .expect("config");
    propose(&home, None, Target::Architect, Some("k"), "x")
        .await
        .expect("propose");
    let architect = FakeArchitect::default();
    send(&home, &architect, "k").await.expect("approve");
    assert!(architect.seen()[0].1.contains("authority: advisory"));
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
        let err = propose(&home, None, Target::Architect, Some("k"), task)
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

/// A fake `trusty-architect-mcp serve`: answers the handshake (id 1), then
/// answers `tools/call` with the `call_reply` line, or never when it is `None`.
#[cfg(unix)]
fn fake_architect_script(call_reply: Option<&str>) -> String {
    let on_call = match call_reply {
        Some(reply) => format!("printf '%s\\n' '{reply}'"),
        None => ":".to_string(),
    };
    format!(
        r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05","serverInfo":{{"name":"fake","version":"0.1.0"}}}}}}\n'
      ;;
    *'"method":"tools/call"'*)
      {on_call}
      ;;
  esac
done"#
    )
}

/// Why: M22 review item (a) — `NotSent` is retried and `Unknown` never is,
/// and the split matches the wording of trusty-common's stdio MCP client. The
/// errors come from that real client against a fake server, so a wording
/// change in the client fails this test.
/// What: a JSON-RPC error answer is `NotSent`; a timeout after the request
/// was written is `Unknown`.
/// Test: itself.
#[tokio::test]
#[cfg(unix)]
async fn a_json_rpc_error_is_not_sent_and_a_timeout_is_unknown() {
    let refusing = fake_architect_script(Some(
        r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"bad sender"}}"#,
    ));
    let mut client = connect_stdio("sh", &["-c", &refusing], "architect")
        .await
        .expect("connect");
    let err = client
        .call_tool("architect_send", json!({}))
        .await
        .expect_err("JSON-RPC error");
    assert!(
        matches!(classify_send_error(&err), CallError::NotSent(m) if m.contains("bad sender")),
        "{err:#}"
    );

    let silent = fake_architect_script(None);
    let mut client = connect_stdio("sh", &["-c", &silent], "architect")
        .await
        .expect("connect");
    let err = client
        .call_tool_with_timeout(
            "architect_send",
            json!({}),
            std::time::Duration::from_millis(300),
        )
        .await
        .expect_err("timeout");
    assert!(
        matches!(classify_send_error(&err), CallError::Unknown(m) if m.contains("timed out")),
        "{err:#}"
    );
}
