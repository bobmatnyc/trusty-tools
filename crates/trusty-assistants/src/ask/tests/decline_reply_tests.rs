//! The owner's chat reply that declines a handoff proposal (#13350).
//!
//! Why: a chat "no" or "cancel" recorded nothing, so a proposal the owner
//! refused in chat stayed pending.
//! What: an owner-channel `decline <key>` or `cancel <key>` reply declines
//! the proposal and runs no model; the same reply off the owner channel, or
//! naming no proposal, is an ordinary question; a failed decline write is an
//! ask error; a declined key no longer counts as awaiting approval.
//! Test: this module IS the test surface.

use std::sync::Arc;

use super::{Scripted, empty_servers, instance, text};
use crate::ask::{AskEngine, AskError, AskOrigin};
use crate::assistants::AssistantHome;
use crate::handoff::Target;
use crate::handoff::approvals::{Approvals, Proposal, propose};

/// Propose an Architect handoff under `key`; it needs no project dir.
pub(super) async fn proposed(home: &AssistantHome, key: &str) {
    propose(
        home,
        None,
        Target::Architect,
        Some(key),
        "Export my drafts to HTML.",
    )
    .await
    .expect("propose");
}

/// The proposal `key` as a freshly opened store reads it.
pub(super) async fn stored(home: &AssistantHome, key: &str) -> Proposal {
    Approvals::open(&Approvals::path_for(home))
        .await
        .expect("approvals")
        .proposals()
        .remove(key)
        .expect("proposal")
}

/// Ask `question` from `origin` with `llm`.
pub(super) async fn ask_from(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    llm: Arc<Scripted>,
    origin: Option<AskOrigin>,
    question: &str,
) -> Result<String, AskError> {
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_origin(origin)
        .ask(question)
        .await
}

/// Why: #13350 criteria 1 and 7 — the owner's `decline <key>` reply records
/// the decline with no model call, and a later `cancel <key>` answers the
/// same and records nothing new.
/// Test: itself.
#[tokio::test]
async fn an_owner_decline_reply_declines_and_runs_no_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    proposed(&home, "k-1").await;
    let llm = Arc::new(Scripted::new(vec![]));

    let first = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        "decline k-1",
    )
    .await
    .expect("decline reply");
    assert!(
        first.contains("k-1") && first.contains("declined"),
        "{first}"
    );
    assert!(stored(&home, "k-1").await.declined_at.is_some());
    let body = std::fs::read_to_string(Approvals::path_for(&home)).unwrap();

    let again = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        "Cancel k-1.",
    )
    .await
    .expect("cancel reply");
    assert_eq!(again, first);
    assert_eq!(
        std::fs::read_to_string(Approvals::path_for(&home)).unwrap(),
        body
    );
    assert!(
        llm.requests().is_empty(),
        "a decline reply reached the model"
    );
}

/// Why: #13350 — only the owner's channel declines; the same words from
/// another origin are an ordinary question and decline nothing.
/// Test: itself.
#[tokio::test]
async fn a_decline_reply_off_the_owner_channel_declines_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    proposed(&home, "k-1").await;
    for origin in [None, Some(AskOrigin::Mcp)] {
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        let answer = ask_from(&home, &tmp, llm.clone(), origin, "decline k-1")
            .await
            .expect("answer");
        assert_eq!(answer, "ok");
        assert_eq!(llm.requests().len(), 1);
    }
    assert_eq!(stored(&home, "k-1").await.declined_at, None);
}

/// Why: #13350 — a "no" naming no proposal is not a decline; the model
/// answers it and nothing is recorded.
/// Test: itself.
#[tokio::test]
async fn a_no_naming_no_proposal_reaches_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    proposed(&home, "k-1").await;
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    let answer = ask_from(&home, &tmp, llm.clone(), Some(AskOrigin::Cli), "no thanks")
        .await
        .expect("answer");
    assert_eq!(answer, "ok");
    assert_eq!(llm.requests().len(), 1);
    assert_eq!(stored(&home, "k-1").await.declined_at, None);
}

/// Why: #13350 fail closed — when the store cannot be opened (mode 0400,
/// so this fails at open, not at the append) the owner
/// gets an error, never a "declined" reply, the model does not run, and the
/// proposal stays undeclined.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_decline_reply_is_an_error_and_records_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    proposed(&home, "k-1").await;
    let path = Approvals::path_for(&home);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    // A superuser writes through the mode; the failure cannot be staged.
    if std::fs::OpenOptions::new().append(true).open(&path).is_ok() {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        eprintln!("skipped: the store stays writable at mode 0400 for this user");
        return;
    }
    let llm = Arc::new(Scripted::new(vec![text("declined it")]));

    let result = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        "decline k-1",
    )
    .await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let err = result.expect_err("a failed decline must not answer");
    assert!(matches!(err, AskError::Decline(_)), "{err}");
    assert!(err.to_string().contains("not declined"), "{err}");
    assert!(llm.requests().is_empty());
    assert_eq!(stored(&home, "k-1").await.declined_at, None);
}

/// Why: #13350 criterion 2 — a declined key no longer counts as awaiting
/// approval: the reply that called it pending is kept before the decline
/// and corrected after it.
/// Test: itself.
#[tokio::test]
async fn a_declined_key_no_longer_reads_as_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    proposed(&home, "k-pending").await;
    let reply = format!(
        "It is still awaiting your approval: `ta approve {} k-pending`.",
        home.id()
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    let before = ask_from(&home, &tmp, llm, None, "Is it waiting?")
        .await
        .unwrap();
    assert_eq!(before, reply);

    crate::handoff::decline::decline(&home, "k-pending", crate::handoff::decline::DeclineVia::Cli)
        .await
        .expect("decline");
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    let after = ask_from(&home, &tmp, llm, None, "Is it waiting?")
        .await
        .unwrap();
    assert_ne!(after, reply);
    assert!(after.contains("Nothing has been handed off"), "{after}");
}
