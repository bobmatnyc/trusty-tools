//! `meeting_invite_find` (#12974): the latest organizer time, and a calendar
//! check that never calls an unread calendar "missing". Fixture-only.
//! Test: this module IS the test.

use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::super::{INVITE_TOOLS, InviteFindTool, copy_event_id, register_invite_tools};
use super::{
    FakeWorkspace, JOIN, OWN_CAL, OWNER_CAL, UID, calendar_event, forged, ics, rescheduled_mailbox,
};
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, alpha_row, alpha_source};
use crate::assistants::{AssistantHome, AssistantInstanceId};

fn tool(fake: Arc<FakeWorkspace>) -> (tempfile::TempDir, InviteFindTool) {
    let config = alpha_row(&format!("owner_calendar = \"{OWNER_CAL}\"\n"));
    let (dir, source) = alpha_source(&config, Ok(true));
    (dir, InviteFindTool::new(source, fake))
}

fn ok_json(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "expected a result, got {result:?}");
    serde_json::from_str(result.content()).expect("json result")
}

async fn find(tool: &InviteFindTool) -> Value {
    ok_json(
        &tool
            .execute(json!({"query": "subject:(design review)"}))
            .await,
    )
}

/// The one calendar entry of `answer`'s first invite labelled `label`.
fn calendar<'a>(answer: &'a Value, label: &str) -> &'a Value {
    answer["invites"][0]["calendars"]
        .as_array()
        .expect("calendars")
        .iter()
        .find(|c| c["calendar"] == label)
        .expect("calendar entry")
}

#[test]
fn register_invite_tools_adds_exactly_the_named_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root.path().join("trusty-agents"), id);
    let mut registry = ToolRegistry::new();
    register_invite_tools(&mut registry, &home);
    for name in INVITE_TOOLS {
        assert!(registry.contains(name), "{name}");
    }
    assert_eq!(registry.schemas().len(), INVITE_TOOLS.len());
}

/// Criterion 1: two messages, one UID; SEQUENCE 1 moved the meeting later.
/// The answer is the SEQUENCE 1 time with its zone, the join link and the
/// SEQUENCE 1 message id, and the tool writes nothing.
#[tokio::test]
async fn two_invites_with_one_uid_report_the_higher_sequence_time() {
    let fake = Arc::new(rescheduled_mailbox());
    fake.hold(OWN_CAL, calendar_event("evtorg001", "confirmed"));
    let (_dir, tool) = tool(fake.clone());
    let answer = find(&tool).await;
    let invites = answer["invites"].as_array().expect("invites");
    assert_eq!(invites.len(), 1, "{answer}");
    let invite = &invites[0];
    assert_eq!(invite["uid"], UID);
    assert_eq!(invite["state"], "scheduled");
    assert_eq!(invite["sequence"], 1);
    assert_eq!(invite["source_message_id"], "m-second");
    assert_eq!(invite["start"]["local"], "2026-12-11T14:00:00-05:00");
    assert_eq!(invite["start"]["utc"], "2026-12-11T19:00:00Z");
    assert_eq!(invite["time_zone"], "America/New_York");
    assert_eq!(invite["join_link"], JOIN);
    assert_eq!(invite["versions"].as_array().map(Vec::len), Some(2));
    assert!(
        answer["selection_rule"]
            .as_str()
            .expect("rule")
            .contains("SEQUENCE")
    );
    let ops: Vec<&str> = fake.calls().iter().map(|c| c.op).collect::<Vec<_>>();
    assert!(!ops.contains(&"create"), "{ops:?}");
    assert!(fake.calls().iter().all(|c| c.account == ALPHA_ACCOUNT));
}

/// Criterion 2: a folded METHOD:CANCEL at a higher SEQUENCE is reported as
/// cancelled. #12974 review F2: the cancellation rests on the invite; a
/// cancelled calendar event is `removed`, and the calendars do not hold it.
#[tokio::test]
async fn a_folded_cancel_invite_is_reported_cancelled() {
    let fake = Arc::new(rescheduled_mailbox());
    let cancel = ics(
        "CANCEL",
        2,
        "20261211T140000",
        "20261211T150000",
        "STATUS:CANCELLED\r\n",
    )
    .replace(
        "SUMMARY:Synthetic design review",
        "SUMMARY:Synthetic\r\n  design review",
    );
    fake.mail("m-cancel", 1_765_500_000_000, &cancel);
    fake.hold(OWNER_CAL, calendar_event("evtorg001", "cancelled"));
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    assert_eq!(invite["state"], "cancelled", "{answer}");
    assert_eq!(invite["source_message_id"], "m-cancel");
    assert_eq!(invite["summary"], "Synthetic design review");
    assert_eq!(calendar(&answer, "owner")["state"], "removed");
    assert_eq!(calendar(&answer, "own")["state"], "absent");
    assert_eq!(invite["on_calendar"], "no");
    assert_eq!(invite["missing"], false);
}

/// F2 (i): the owner deleted the invite from the owner calendar and added
/// the private copy. The copy is present; the invite is still scheduled.
#[tokio::test]
async fn a_private_copy_beside_a_deleted_invite_is_present() {
    let fake = Arc::new(rescheduled_mailbox());
    fake.hold(OWNER_CAL, calendar_event("evtorg001", "cancelled"));
    let id = copy_event_id(UID, None);
    let copy = json!({"id": id, "iCalUID": "x@google.example.com", "status": "confirmed",
                      "start": {"dateTime": "2026-12-11T19:00:00Z"}});
    fake.hold(OWNER_CAL, copy);
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    let owner = calendar(&answer, "owner");
    assert_eq!(owner["state"], "present_as_private_copy", "{answer}");
    assert_eq!(owner["event_id"], id.as_str());
    assert_eq!(invite["state"], "scheduled");
    assert_eq!(invite["on_calendar"], "yes");
    assert_eq!(invite["missing"], false);
}

/// F2 (ii): a cancelled event on the own calendar and an unreadable owner
/// calendar answer `unknown`, never `cancelled`.
#[tokio::test]
async fn a_removed_event_beside_an_unread_calendar_is_unknown() {
    let fake = Arc::new(FakeWorkspace {
        failing_calendar: Some(OWNER_CAL.to_string()),
        ..rescheduled_mailbox()
    });
    fake.hold(OWN_CAL, calendar_event("evtorg001", "cancelled"));
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    assert_eq!(calendar(&answer, "own")["state"], "removed", "{answer}");
    assert_eq!(calendar(&answer, "owner")["state"], "unchecked");
    assert_eq!(invite["state"], "scheduled");
    assert_eq!(invite["on_calendar"], "unknown");
    assert_eq!(invite["missing"], false);
}

/// F1: the reschedule (m-second) cannot be read. The older time is never
/// presented as the latest without the caveat that a newer one may exist.
#[tokio::test]
async fn an_unread_newer_message_is_never_hidden_behind_the_older_time() {
    let fake = Arc::new(FakeWorkspace {
        failing_message: Some("m-second".to_string()),
        ..rescheduled_mailbox()
    });
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    assert_eq!(
        answer["unreadable"][0]["message_id"], "m-second",
        "{answer}"
    );
    assert_eq!(invite["source_message_id"], "m-first");
    assert_eq!(invite["latest_is_certain"], false);
    let caveat = invite["caveats"][0].as_str().expect("caveat");
    assert!(caveat.contains("may not be the latest"), "{caveat}");
    let note = answer["note"].as_str().expect("note");
    assert!(note.contains("a newer version may be among them"), "{note}");
}

/// F4: a forged SEQUENCE 99 mail with the UID is reported, never used. A
/// mail from another sender with the same ORGANIZER is handled the same way.
#[tokio::test]
async fn a_version_from_another_organizer_is_reported_and_not_used() {
    let fake = Arc::new(rescheduled_mailbox());
    fake.mail("m-forged", 1_765_600_000_000, &forged());
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    assert_eq!(invite["source_message_id"], "m-second", "{answer}");
    assert_eq!(invite["sequence"], 1);
    assert_eq!(invite["join_link"], JOIN);
    assert_eq!(invite["latest_is_certain"], false);
    let other = &invite["other_source_versions"][0];
    assert_eq!(other["message_id"], "m-forged");
    assert_eq!(other["organizer"], "intruder@example.com");

    let fake = Arc::new(rescheduled_mailbox());
    let resent = ics("REQUEST", 7, "20261212T090000", "20261212T100000", "");
    fake.mail_from("m-resent", 1_765_600_000_000, &resent, "x@example.com");
    let (_dir, tool) = self::tool(fake);
    let answer = find(&tool).await;
    let invite = &answer["invites"][0];
    assert_eq!(invite["source_message_id"], "m-second", "{answer}");
    assert_eq!(
        invite["other_source_versions"][0]["sender"],
        "x@example.com"
    );
}

/// Criterion 2: present on one calendar → not missing; on neither → missing,
/// only after both were read.
#[tokio::test]
async fn an_event_on_one_calendar_is_not_missing() {
    let fake = Arc::new(rescheduled_mailbox());
    fake.hold(OWNER_CAL, calendar_event("evtorg001", "confirmed"));
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    assert_eq!(calendar(&answer, "owner")["state"], "present", "{answer}");
    assert_eq!(calendar(&answer, "own")["state"], "absent");
    assert_eq!(answer["invites"][0]["on_calendar"], "yes");
    assert_eq!(answer["invites"][0]["missing"], false);

    let fake = Arc::new(rescheduled_mailbox());
    let (_dir, tool) = self::tool(fake.clone());
    let answer = find(&tool).await;
    assert_eq!(calendar(&answer, "own")["state"], "absent", "{answer}");
    assert_eq!(calendar(&answer, "owner")["state"], "absent");
    assert_eq!(answer["invites"][0]["on_calendar"], "no");
    assert_eq!(answer["invites"][0]["missing"], true);
    let looked: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|c| c.op == "by_uid")
        .map(|c| c.target)
        .collect();
    assert_eq!(looked, [OWN_CAL, OWNER_CAL]);
}

/// Criterion 2, fail-closed: an unreadable calendar is `unchecked` with its
/// cause; the call still answers, and the invite is never called missing.
#[tokio::test]
async fn a_calendar_that_cannot_be_read_is_unchecked_not_missing() {
    let fake = Arc::new(FakeWorkspace {
        failing_calendar: Some(OWNER_CAL.to_string()),
        ..rescheduled_mailbox()
    });
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    let owner = calendar(&answer, "owner");
    assert_eq!(owner["state"], "unchecked", "{answer}");
    assert!(owner["cause"].as_str().expect("cause").contains("HTTP 403"));
    assert_eq!(calendar(&answer, "own")["state"], "absent");
    assert_eq!(answer["invites"][0]["on_calendar"], "unknown");
    assert_eq!(answer["invites"][0]["missing"], false);
    assert_eq!(answer["invites"][0]["sequence"], 1);
}

/// The copy this tool adds counts as present; an unset owner calendar is
/// `not_configured`, not unchecked.
#[tokio::test]
async fn a_private_copy_counts_as_present_and_an_unset_owner_calendar_is_named() {
    let fake = Arc::new(rescheduled_mailbox());
    let id = copy_event_id(UID, None);
    let copy = json!({"id": id, "iCalUID": "x@google.example.com", "status": "confirmed",
                      "start": {"dateTime": "2026-12-11T19:00:00Z"}});
    fake.hold(OWN_CAL, copy);
    let (dir, source) = alpha_source(&alpha_row(""), Ok(true));
    let tool = InviteFindTool::new(source, fake);
    let answer = find(&tool).await;
    assert_eq!(
        calendar(&answer, "own")["state"],
        "present_as_private_copy",
        "{answer}"
    );
    assert_eq!(calendar(&answer, "owner")["state"], "not_configured");
    assert_eq!(answer["invites"][0]["on_calendar"], "yes");
    drop(dir);
}

/// A message that cannot be read is listed; the other messages still count.
#[tokio::test]
async fn an_unreadable_message_is_listed_and_the_rest_are_read() {
    let fake = Arc::new(FakeWorkspace {
        failing_message: Some("m-first".to_string()),
        ..rescheduled_mailbox()
    });
    let (_dir, tool) = tool(fake);
    let answer = find(&tool).await;
    assert_eq!(answer["messages_searched"], 2, "{answer}");
    assert_eq!(answer["unreadable"][0]["message_id"], "m-first");
    assert_eq!(answer["invites"][0]["source_message_id"], "m-second");
}

/// A model-named account or calendar, and a missing query, are refused
/// before any call.
#[tokio::test]
async fn bad_find_arguments_refuse_before_any_call() {
    let fake = Arc::new(rescheduled_mailbox());
    let (_dir, tool) = tool(fake.clone());
    for args in [
        json!({"query": "x", "calendar_id": OWNER_CAL}),
        json!({"query": "x", "account": "owner@example.com"}),
        json!({"query": "  "}),
        json!({"query": "x", "max_messages": 0}),
        json!({"query": "x", "uid": 7}),
    ] {
        let result = tool.execute(args.clone()).await;
        assert!(result.is_error(), "{args}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}
