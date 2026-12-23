//! `meeting_invite_add_private_copy` (#12974): one private copy, only after
//! the owner's yes, confirmed only by a read-back, never twice. Fixture-only:
//! the gate is the real `propose` / `permission` on a temporary home.
//! Test: this module IS the test.

use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::super::{InviteBackend, InviteCopyTool, KIND_INVITE_PRIVATE_COPY, copy_event_id};
use super::{FakeWorkspace, JOIN, OWNER_CAL, UID, forged, ics, rescheduled_mailbox};
use crate::ask::approval::store_path;
use crate::ask::gw_backend::BackendError;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, alpha_row, alpha_source};
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{in_turn, plain_thread_id};
use crate::ask::workspace_edit::GateScope;
use crate::assistants::AssistantInstanceId;

const ASK: &str = "Add the design review to my work calendar";

struct Rig {
    _accounts: tempfile::TempDir,
    _gate: tempfile::TempDir,
    home: std::path::PathBuf,
    tool: InviteCopyTool,
}

fn thread() -> String {
    plain_thread_id(&AssistantInstanceId::new("alpha").expect("id"), None)
}

fn rig_with(config: &str, fake: Arc<FakeWorkspace>) -> Rig {
    let (accounts, source) = alpha_source(config, Ok(true));
    let gate = tempfile::tempdir().expect("tempdir");
    let home = gate.path().join("alpha");
    let scope = GateScope {
        home: home.clone(),
        instance: "alpha".into(),
        fallback_thread: thread(),
    };
    Rig {
        _accounts: accounts,
        _gate: gate,
        home,
        tool: InviteCopyTool::new(source, fake, scope),
    }
}

fn rig(fake: Arc<FakeWorkspace>) -> Rig {
    rig_with(
        &alpha_row(&format!("owner_calendar = \"{OWNER_CAL}\"\n")),
        fake,
    )
}

fn args() -> Value {
    json!({"query": "subject:(design review)", "uid": UID})
}

fn with_id(id: &str) -> Value {
    let mut out = args();
    out["approval_id"] = json!(id);
    out
}

async fn say(tool: &InviteCopyTool, text: Option<&str>, args: Value) -> ToolResult {
    in_turn(engine_turn(&thread(), text), tool.execute(args)).await
}

fn ok_json(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "expected a result, got {result:?}");
    serde_json::from_str(result.content()).expect("json result")
}

fn error_text(result: &ToolResult) -> String {
    assert!(result.is_error(), "expected an error, got {result:?}");
    result.content().to_string()
}

/// The draft turn: the proposal, then the logged turn; the approval id.
async fn draft(rig: &Rig) -> String {
    let answer = ok_json(&say(&rig.tool, Some(ASK), args()).await);
    assert_eq!(answer["status"], "permission_needed", "{answer}");
    assert_eq!(answer["kind"], KIND_INVITE_PRIVATE_COPY);
    log_owner_turn(&rig.home, None, ASK, "Reply yes to add the private copy.");
    answer["approval_id"].as_str().expect("id").to_string()
}

/// Criteria 3 and 5: the proposal writes nothing; the owner's yes creates one
/// copy on the owner calendar as the bound account, read back with its link;
/// a replay of the same approval id writes nothing more.
#[tokio::test]
async fn the_owners_yes_creates_one_copy_and_a_replay_writes_nothing() {
    let fake = Arc::new(rescheduled_mailbox());
    let rig = rig(fake.clone());
    let first = ok_json(&say(&rig.tool, Some(ASK), args()).await);
    let display = first["owner_display"].as_str().expect("display");
    for part in [
        OWNER_CAL,
        "2026-12-11T14:00:00-05:00",
        JOIN,
        "guests: none",
        "m-second",
    ] {
        assert!(display.contains(part), "{display}");
    }
    assert!(fake.creates().is_empty());
    assert!(store_path(&rig.home).exists());
    log_owner_turn(&rig.home, None, ASK, "Reply yes to add the private copy.");
    let id = first["approval_id"].as_str().expect("id").to_string();

    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(done["status"], "created_verified", "{done}");
    assert_eq!(done["verified"], true);
    let event_id = copy_event_id(UID, None);
    assert_eq!(done["event_id"], event_id.as_str());
    assert_eq!(
        done["link"],
        format!("https://calendar.example.com/event?eid={event_id}")
    );
    assert_eq!(done["read_back"]["visibility"], "private");
    assert_eq!(done["read_back"]["attendees"], 0);
    let creates = fake.creates();
    assert_eq!(creates.len(), 1, "{creates:?}");
    assert_eq!(
        (creates[0].account.as_str(), creates[0].target.as_str()),
        (ALPHA_ACCOUNT, OWNER_CAL)
    );

    let again = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(again["status"], "already_present", "{again}");
    assert_eq!(again["written"], false);
    assert_eq!(fake.creates().len(), 1);
    assert_eq!(fake.stored(OWNER_CAL).len(), 1);
}

/// Criterion 3: the create carries no attendees, private visibility, the
/// fixed id, the SEQUENCE 1 time with its zone, and Google told to notify
/// nobody.
#[tokio::test]
async fn the_private_copy_has_no_guests_is_private_and_notifies_nobody() {
    let fake = Arc::new(rescheduled_mailbox());
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    let fields = fake.creates()[0].detail.clone();
    assert_eq!(fields["send_updates"], "none");
    let event = &fields["event"];
    assert!(event.get("attendees").is_none(), "{event}");
    assert_eq!(event["visibility"], "private");
    assert_eq!(event["id"], copy_event_id(UID, None).as_str());
    assert_eq!(
        event["start"],
        json!({"dateTime": "2026-12-11T14:00:00-05:00", "timeZone": "America/New_York"})
    );
    assert_eq!(event["location"], JOIN);
    assert!(event["description"].as_str().expect("text").contains(JOIN));
}

/// Criterion 5, fail-closed: no write without the owner's yes as the latest
/// owner turn, outside an ask turn, or with an id that was never proposed.
#[tokio::test]
async fn a_copy_without_the_owners_yes_writes_nothing() {
    let fake = Arc::new(rescheduled_mailbox());
    let rig = rig(fake.clone());
    let never = error_text(&say(&rig.tool, Some("yes"), with_id("wa-0000000000")).await);
    assert!(never.contains("no write action with id"), "{never}");
    let id = draft(&rig).await;
    let cases = [
        (
            say(&rig.tool, None, with_id(&id)).await,
            "has not replied `yes`",
        ),
        (
            say(&rig.tool, Some("later"), with_id(&id)).await,
            "not a single yes",
        ),
        (
            rig.tool.execute(with_id(&id)).await,
            "not part of an ask turn",
        ),
    ];
    for (result, cause) in cases {
        let text = error_text(&result);
        assert!(
            text.contains("permission refused") && text.contains(cause),
            "{text}"
        );
    }
    assert!(fake.creates().is_empty(), "{:?}", fake.creates());
    assert!(fake.stored(OWNER_CAL).is_empty());
}

/// Criterion 4: the create stores the copy, then its answer is lost. The
/// read-back confirms it; a retry reads it and writes nothing; the fake also
/// refuses a second insert of the same id.
#[tokio::test]
async fn a_lost_create_answer_is_read_back_and_a_retry_adds_no_second_event() {
    let fake = Arc::new(FakeWorkspace {
        lose_create_answer: true,
        ..rescheduled_mailbox()
    });
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(done["status"], "created_verified", "{done}");
    assert_eq!(done["verified"], true);
    assert!(done["create_error"].is_string(), "{done}");

    let retry = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(retry["status"], "already_present", "{retry}");
    assert_eq!(retry["verified"], true);
    assert_eq!(fake.creates().len(), 1);
    assert_eq!(fake.stored(OWNER_CAL).len(), 1);

    let fields = fake.creates()[0].detail.clone();
    let duplicate = fake.create_event(ALPHA_ACCOUNT, OWNER_CAL, fields).await;
    assert_eq!(duplicate, Err(BackendError::Request));
    assert_eq!(fake.stored(OWNER_CAL).len(), 1);
}

/// Criterion 4, fail-closed: the answer and the read-back both fail. The
/// result is unknown, never "created"; the retry reads the copy back and
/// writes nothing.
#[tokio::test]
async fn a_lost_answer_and_a_failed_read_back_stay_unknown_until_a_retry_reads_it() {
    let fake = Arc::new(FakeWorkspace {
        lose_create_answer: true,
        reads_to_fail: 1,
        ..rescheduled_mailbox()
    });
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(
        (
            done["status"].clone(),
            done["written"].clone(),
            done["verified"].clone()
        ),
        (json!("state_unknown"), json!("unknown"), json!(false)),
        "{done}"
    );
    assert!(!done.to_string().contains("created_verified"));
    let retry = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(retry["status"], "already_present", "{retry}");
    assert_eq!(fake.creates().len(), 1);
    assert_eq!(fake.stored(OWNER_CAL).len(), 1);
}

/// Fail-open check: a failed create whose read-back finds nothing is
/// `outcome_unknown`, never "created" and never silently "not created";
/// Google's own refusal is "not added" with the cause.
#[tokio::test]
async fn a_failed_create_is_never_reported_as_created() {
    let fake = Arc::new(FakeWorkspace {
        drop_create: true,
        ..rescheduled_mailbox()
    });
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(done["status"], "outcome_unknown", "{done}");
    assert_eq!(done["written"], "unknown");
    assert_eq!(done["verified"], false);
    assert!(fake.stored(OWNER_CAL).is_empty());

    let fake = Arc::new(FakeWorkspace {
        drop_create: true,
        create_error: Some(BackendError::Rejected(403)),
        ..rescheduled_mailbox()
    });
    let rig = self::rig(fake.clone());
    let id = draft(&rig).await;
    let text = error_text(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert!(
        text.contains("not added") && text.contains("HTTP 403"),
        "{text}"
    );
    let ops: Vec<&str> = fake.calls().iter().map(|c| c.op).collect();
    assert_eq!(ops.iter().filter(|op| **op == "get").count(), 3, "{ops:?}");
}

/// A stored event that differs from the request (here: not private) is
/// never reported as the copy.
#[tokio::test]
async fn a_read_back_that_differs_is_never_reported_as_created() {
    let fake = Arc::new(FakeWorkspace {
        tamper: Some(("visibility", json!("default"))),
        ..rescheduled_mailbox()
    });
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert_eq!(done["status"], "differs_from_request", "{done}");
    assert_eq!(done["verified"], false);
    assert_eq!(done["differences"], json!(["visibility"]));
}

/// Criterion 5: an unset owner calendar, an unbound account, a model-named
/// calendar, or several occurrences of one UID ask the owner; nothing is
/// proposed and nothing is written.
#[tokio::test]
async fn an_unset_or_ambiguous_target_asks_the_owner_and_records_nothing() {
    let mut named = args();
    named["calendar"] = json!("personal");
    let cases = [
        (alpha_row(""), args()),
        ("id = \"alpha\"\n".to_string(), args()),
        (
            alpha_row(&format!("owner_calendar = \"{OWNER_CAL}\"\n")),
            named,
        ),
    ];
    for (config, call) in cases {
        let fake = Arc::new(rescheduled_mailbox());
        let rig = rig_with(&config, fake.clone());
        let answer = ok_json(&say(&rig.tool, Some(ASK), call.clone()).await);
        assert_eq!(answer["status"], "needs_owner_choice", "{config}: {answer}");
        assert_eq!(answer["proposed"], false);
        assert!(!store_path(&rig.home).exists(), "{config}");
        assert!(fake.creates().is_empty());
    }

    let fake = Arc::new(FakeWorkspace::default());
    let instance = |day: &str| {
        ics(
            "REQUEST",
            0,
            &format!("{day}T100000"),
            &format!("{day}T110000"),
            "",
        )
        .replace(
            "SEQUENCE:0\r\n",
            &format!("SEQUENCE:0\r\nRECURRENCE-ID:{day}T100000\r\n"),
        )
    };
    fake.mail("m-a", 1, &instance("20261214"));
    fake.mail("m-b", 2, &instance("20261221"));
    let rig = rig(fake.clone());
    let answer = ok_json(&say(&rig.tool, Some(ASK), args()).await);
    assert_eq!(answer["status"], "needs_owner_choice", "{answer}");
    assert!(!store_path(&rig.home).exists());
    assert!(fake.creates().is_empty());
}

/// Criterion 2: a cancelled latest version is reported as cancelled and
/// never proposed or copied.
#[tokio::test]
async fn a_cancelled_invite_is_not_copied() {
    let fake = Arc::new(rescheduled_mailbox());
    let cancel = ics("CANCEL", 2, "20261211T140000", "20261211T150000", "");
    fake.mail("m-cancel", 1_765_500_000_000, &cancel);
    let rig = rig(fake.clone());
    let answer = ok_json(&say(&rig.tool, Some(ASK), args()).await);
    assert_eq!(answer["status"], "cancelled", "{answer}");
    assert_eq!(answer["source_message_id"], "m-cancel");
    assert!(!store_path(&rig.home).exists());
    assert!(fake.creates().is_empty());
}

/// F1 (#12974 review): the reschedule (m-second) cannot be read, so the
/// older time is never proposed, let alone written.
#[tokio::test]
async fn an_unread_newer_message_proposes_nothing() {
    let fake = Arc::new(FakeWorkspace {
        failing_message: Some("m-second".to_string()),
        ..rescheduled_mailbox()
    });
    let rig = rig(fake.clone());
    let text = error_text(&say(&rig.tool, Some(ASK), args()).await);
    assert!(
        text.contains("not added") && text.contains("could not be read"),
        "{text}"
    );
    assert!(!store_path(&rig.home).exists());
    assert!(fake.creates().is_empty());
}

/// F4 (#12974 review): a forged SEQUENCE 99 mail with the UID stops the copy;
/// nothing is proposed from it or from the genuine version.
#[tokio::test]
async fn a_forged_version_proposes_nothing() {
    let fake = Arc::new(rescheduled_mailbox());
    fake.mail("m-forged", 1_765_600_000_000, &forged());
    let rig = rig(fake.clone());
    let text = error_text(&say(&rig.tool, Some(ASK), args()).await);
    assert!(
        text.contains("not added") && text.contains("another organizer"),
        "{text}"
    );
    assert!(!store_path(&rig.home).exists());
    assert!(fake.creates().is_empty());
}

/// The invite changes between the proposal and the owner's yes: the gate
/// refuses the write because the payload differs from the one approved.
#[tokio::test]
async fn an_invite_changed_after_the_proposal_is_refused_at_the_yes() {
    let fake = Arc::new(rescheduled_mailbox());
    let rig = rig(fake.clone());
    let id = draft(&rig).await;
    let moved = ics("REQUEST", 2, "20261212T090000", "20261212T100000", "");
    fake.mail("m-third", 1_765_500_000_000, &moved);
    let text = error_text(&say(&rig.tool, Some("yes"), with_id(&id)).await);
    assert!(
        text.contains("permission refused") && text.contains("differs from the one proposed"),
        "{text}"
    );
    assert!(fake.creates().is_empty(), "{:?}", fake.creates());
    assert!(fake.stored(OWNER_CAL).is_empty());
}
