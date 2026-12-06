//! `calendar_conflicts` tests (#12453): the pure overlap and day rules as
//! tables, and the tool reading only, as the bound account.
//!
//! Why: the conflict rules are the owner's acceptance list, one table row per
//! rule. The tool tests check the recording fake: list calls only, on the
//! bound account's own and owner calendars. Synthetic names throughout.
//! Test: this module IS the test.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry};

use super::*;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, RecordingCalendar, alpha_row, alpha_source};
use crate::assistants::{AssistantHome, AssistantInstanceId};

const OWNER_CAL: &str = "owner-cal@example.com";

/// The `[gworkspace]` line naming [`OWNER_CAL`] as the owner calendar.
fn owner_line() -> String {
    format!("owner_calendar = \"{OWNER_CAL}\"\n")
}

fn at(hhmm: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&format!("2026-12-07T{hhmm}:00Z"))
        .expect("time")
        .with_timezone(&Utc)
}

/// A timed event; one read from the own calendar is organized by the account.
fn ev(id: &str, source: Source, start: &str, end: &str) -> TimedEvent {
    TimedEvent {
        id: id.into(),
        ical_uid: None,
        summary: json!(id),
        source,
        own: source == Source::Own,
        start: at(start),
        end: at(end),
    }
}

/// `organizer` with `self` set, as Google marks the reading calendar's own.
fn organizer(email: &str, organizer_self: bool) -> Value {
    json!({"organizer": {"email": email, "self": organizer_self}})
}

fn google(id: &str, start: &str, end: &str, extra: Value) -> Value {
    let mut event = json!({"id": id, "summary": format!("Synthetic {id}"), "status": "confirmed",
        "start": {"dateTime": format!("2026-12-07T{start}:00Z")},
        "end": {"dateTime": format!("2026-12-07T{end}:00Z")}});
    if let (Some(map), Some(more)) = (event.as_object_mut(), extra.as_object()) {
        map.extend(more.clone());
    }
    event
}

/// E: overlap is strict; touching events do not overlap.
#[test]
fn overlap_table() {
    let cases = [
        (("09:00", "10:00"), ("09:30", "10:30"), true),
        (("09:00", "12:00"), ("10:00", "11:00"), true),
        (("09:00", "10:00"), ("09:00", "10:00"), true),
        (("09:00", "10:00"), ("10:00", "11:00"), false),
        (("10:00", "11:00"), ("09:00", "10:00"), false),
        (("09:00", "10:00"), ("11:00", "12:00"), false),
    ];
    for ((a0, a1), (b0, b1), want) in cases {
        let (a, b) = (ev("a", Source::Own, a0, a1), ev("b", Source::Own, b0, b1));
        assert_eq!(overlaps(&a, &b), want, "{a0}-{a1} vs {b0}-{b1}");
        assert_eq!(overlaps(&b, &a), want, "symmetric");
        assert_eq!(conflicting_pairs(&[a, b]).len(), usize::from(want));
    }
}

/// E: cancelled, declined and free events are excluded; all-day is apart.
#[test]
fn classification_table() {
    let declined = json!({"attendees": [{"email": "a@example.com", "self": true, "responseStatus": "declined"}]});
    let accepted = json!({"attendees": [{"email": "a@example.com", "self": true, "responseStatus": "accepted"}]});
    let all_day =
        json!({"id": "d", "start": {"date": "2026-12-07"}, "end": {"date": "2026-12-08"}});
    let cases = [
        (
            google("c", "09:00", "10:00", json!({"status": "cancelled"})),
            "excluded",
        ),
        (
            google(
                "t",
                "09:00",
                "10:00",
                json!({"transparency": "transparent"}),
            ),
            "excluded",
        ),
        (google("x", "09:00", "10:00", declined), "excluded"),
        (google("y", "09:00", "10:00", accepted), "timed"),
        (all_day, "all_day"),
        (json!({"id": "u", "start": {}}), "unreadable"),
        (google("r", "10:00", "09:00", json!({})), "unreadable"),
    ];
    for (event, want) in cases {
        let got = match classify(&event, Source::Own) {
            Classified::Timed(_) => "timed",
            Classified::AllDay { .. } => "all_day",
            Classified::Excluded => "excluded",
            Classified::Unreadable => "unreadable",
        };
        assert_eq!(got, want, "{event}");
    }
}

/// E: a DST day has its real length, and an event is in it by local time.
#[test]
fn a_dst_day_has_its_real_length() {
    let zone: Tz = "America/New_York".parse().expect("zone");
    let spring = NaiveDate::from_ymd_opt(2026, 3, 8).expect("date");
    let (start, end) = day_bounds(spring, zone).expect("bounds");
    assert_eq!(start.to_rfc3339(), "2026-03-08T05:00:00+00:00");
    assert_eq!(end.to_rfc3339(), "2026-03-09T04:00:00+00:00");
    assert_eq!((end - start).num_hours(), 23);
    let autumn = NaiveDate::from_ymd_opt(2026, 11, 1).expect("date");
    let (start, end) = day_bounds(autumn, zone).expect("bounds");
    assert_eq!((end - start).num_hours(), 25);
}

/// E: one meeting on both calendars (same iCalUID) is not a conflict.
#[test]
fn one_meeting_on_both_calendars_is_not_a_conflict() {
    let mut own = ev("m1", Source::Own, "09:00", "10:00");
    let mut owner = ev("m2", Source::Owner, "09:00", "10:00");
    own.ical_uid = Some("uid-1@example.com".into());
    owner.ical_uid = Some("uid-1@example.com".into());
    assert!(conflicting_pairs(&[own, owner]).is_empty());
}

/// F: own vs owner always changes the own event, whichever starts first.
#[test]
fn an_own_event_is_moved_never_the_owners() {
    let zone: Tz = "UTC".parse().expect("zone");
    let day_end = at("23:59");
    let own_late = ev("own1", Source::Own, "09:30", "10:30");
    let owner = ev("own2", Source::Owner, "09:00", "10:00");
    let all = [own_late.clone(), owner.clone()];
    let moved = propose(&owner, &own_late, &all, day_end, zone);
    assert_eq!(moved["event_id"], "own1");
    assert_eq!(moved["calendar"], "own");
    assert_eq!(moved["action"], "move");
    assert_eq!(moved["new_start"], "2026-12-07T10:00:00+00:00");
    assert_eq!(moved["needs_owner_approval"], false);
    let own_early = ev("own3", Source::Own, "08:30", "09:30");
    let shortened = propose(
        &own_early,
        &owner,
        &[own_early.clone(), owner.clone()],
        day_end,
        zone,
    );
    assert_eq!(shortened["event_id"], "own3");
    assert_eq!(shortened["action"], "shorten");
    assert_eq!(shortened["new_end"], "2026-12-07T09:00:00+00:00");
}

/// F: between two owner events the proposal needs the owner's approval.
#[test]
fn owner_events_need_the_owners_approval() {
    let zone: Tz = "UTC".parse().expect("zone");
    let a = ev("o1", Source::Owner, "09:00", "10:00");
    let b = ev("o2", Source::Owner, "09:30", "10:30");
    let proposal = propose(&a, &b, &[a.clone(), b.clone()], at("23:59"), zone);
    assert_eq!(proposal["calendar"], "owner");
    assert_eq!(proposal["needs_owner_approval"], true);
}

fn conflicts_tool(row: &str, fake: Arc<RecordingCalendar>) -> (tempfile::TempDir, ConflictsTool) {
    let (dir, source) = alpha_source(row, Ok(true));
    (dir, ConflictsTool::new(source, fake))
}

/// B, E, F: reads own and owner calendars as the bound account, labels each
/// event's calendar, proposes moving the own event, and writes nothing.
#[tokio::test]
async fn the_tool_reads_both_calendars_and_writes_nothing() {
    let mine = organizer("alpha-cal@example.com", true);
    let own = json!({"timeZone": "UTC", "items": [google("own1", "09:30", "10:30", mine)]});
    let owner = json!({"timeZone": "UTC", "items": [google("own2", "09:00", "10:00", json!({}))]});
    let fake = Arc::new(RecordingCalendar {
        lists: HashMap::from([
            ("primary".to_string(), Ok(own)),
            (OWNER_CAL.to_string(), Ok(owner)),
        ]),
        ..RecordingCalendar::default()
    });
    let row = alpha_row(&owner_line());
    let (_dir, tool) = conflicts_tool(&row, fake.clone());
    let result = tool.execute(json!({"date": "2026-12-07"})).await;
    assert!(!result.is_error(), "{result:?}");
    let body: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(body["calendars"], json!(["own", "owner"]));
    assert_eq!(body["conflicts"][0]["proposal"]["event_id"], "own1");
    assert_eq!(body["conflicts"][0]["proposal"]["calendar"], "own");
    assert_eq!(
        body["conflicts"][0]["proposal"]["needs_owner_approval"],
        false
    );
    let calls = fake.calls();
    let seen: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.op, c.account.as_str(), c.calendar_id.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("list", ALPHA_ACCOUNT, "primary"),
            ("list", ALPHA_ACCOUNT, OWNER_CAL)
        ]
    );
    assert!(calls.iter().all(|c| c.event_id.is_none()));
}

/// E: with no owner calendar set, only the own calendar is read.
#[tokio::test]
async fn without_an_owner_calendar_only_the_own_calendar_is_read() {
    let fake = Arc::new(RecordingCalendar::default());
    let (_dir, tool) = conflicts_tool(&alpha_row(""), fake.clone());
    let result = tool
        .execute(json!({"date": "2026-12-07", "time_zone": "Europe/Berlin"}))
        .await;
    assert!(!result.is_error(), "{result:?}");
    let calendars: Vec<String> = fake.calls().into_iter().map(|c| c.calendar_id).collect();
    assert_eq!(calendars, ["primary"]);
}

/// D, fail-closed: bad arguments refuse before any call; a failed owner
/// listing fails the report rather than reporting the own calendar alone.
#[tokio::test]
async fn bad_arguments_refuse_before_any_call() {
    let fake = Arc::new(RecordingCalendar {
        lists: HashMap::from([(OWNER_CAL.to_string(), Err(BackendError::Request))]),
        ..RecordingCalendar::default()
    });
    let row = alpha_row(&owner_line());
    let (_dir, tool) = conflicts_tool(&row, fake.clone());
    for args in [
        json!({}),
        json!({"date": "07/12/2026"}),
        json!({"date": "2026-12-07", "time_zone": "Mars/Olympus"}),
        json!({"date": "2026-12-07", "calendar_id": OWNER_CAL}),
    ] {
        assert!(tool.execute(args.clone()).await.is_error(), "{args}");
    }
    assert!(fake.calls().is_empty());
    let failed = tool.execute(json!({"date": "2026-12-07"})).await;
    assert!(
        failed.is_error() && failed.content().contains("request failed"),
        "{failed:?}"
    );
}

/// Run the tool on 2026-12-07 over fixed own and owner listings.
async fn report_for(own: Value, owner: Option<Value>) -> Value {
    let mut lists = HashMap::from([("primary".to_string(), Ok(own))]);
    let mut row = alpha_row("");
    if let Some(owner) = owner {
        lists.insert(OWNER_CAL.to_string(), Ok(owner));
        row = alpha_row(&owner_line());
    }
    let fake = Arc::new(RecordingCalendar {
        lists,
        ..RecordingCalendar::default()
    });
    let (_dir, tool) = conflicts_tool(&row, fake);
    let result = tool.execute(json!({"date": "2026-12-07"})).await;
    assert!(!result.is_error(), "{result:?}");
    serde_json::from_str(result.content()).expect("json")
}

/// #12453 item 1: the owner organizes M and invites the assistant, so M is on
/// both calendars; owner event N overlaps it. M is not own on either
/// calendar, so no proposal changes M (or anything) without the owner's yes.
#[tokio::test]
async fn an_invite_on_both_calendars_is_never_moved_without_approval() {
    let uid = json!({"iCalUID": "uid-m@example.com"});
    let mut m_own = google("m", "09:30", "10:30", organizer("owner@example.com", false));
    let mut m_owner = google("m", "09:30", "10:30", organizer("owner@example.com", true));
    for event in [&mut m_own, &mut m_owner] {
        if let (Some(map), Some(more)) = (event.as_object_mut(), uid.as_object()) {
            map.extend(more.clone());
        }
    }
    let n = google("n", "09:00", "10:00", organizer("owner@example.com", true));
    let body = report_for(
        json!({"timeZone": "UTC", "items": [m_own]}),
        Some(json!({"timeZone": "UTC", "items": [m_owner, n]})),
    )
    .await;
    let conflicts = body["conflicts"].as_array().expect("conflicts");
    assert!(!conflicts.is_empty(), "{body}");
    for conflict in conflicts {
        let proposal = &conflict["proposal"];
        assert_eq!(proposal["needs_owner_approval"], true, "{conflict}");
        assert_eq!(proposal["own"], false, "{conflict}");
    }
    let events = body["events"].as_array().expect("events");
    assert!(events.iter().all(|e| e["own"] == false), "{body}");
    assert!(
        body["writes"]
            .as_str()
            .expect("writes")
            .contains("`own`: true"),
        "{body}"
    );
}

/// #12453 item 1: a stranger's invite on the own calendar overlapping an own
/// event is never the event to change; the own event is.
#[tokio::test]
async fn a_strangers_invite_on_the_own_calendar_is_never_the_mover() {
    let mine = google(
        "mine",
        "09:00",
        "10:00",
        organizer("alpha-cal@example.com", true),
    );
    let invite = google(
        "inv",
        "09:30",
        "10:30",
        organizer("stranger@example.com", false),
    );
    let body = report_for(json!({"timeZone": "UTC", "items": [mine, invite]}), None).await;
    let proposal = &body["conflicts"][0]["proposal"];
    assert_eq!(proposal["event_id"], "mine", "{body}");
    assert_eq!(proposal["own"], true, "{body}");
    assert_eq!(proposal["needs_owner_approval"], false, "{body}");
    assert_eq!(proposal["action"], "shorten", "{body}");
    let own: Vec<(&Value, &Value)> = body["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|e| (&e["id"], &e["own"]))
        .collect();
    assert_eq!(
        own,
        [
            (&json!("mine"), &json!(true)),
            (&json!("inv"), &json!(false))
        ]
    );
}

/// #12453 item 2, fail-closed: a failed own listing, an own listing without
/// `items`, and no time zone given or reported are each an error, never a
/// report of "no conflicts".
#[tokio::test]
async fn a_broken_own_listing_is_an_error_never_an_empty_report() {
    let cases = [
        (
            Err(BackendError::Request),
            json!({"date": "2026-12-07"}),
            "request failed",
        ),
        (
            Ok(json!({"timeZone": "UTC"})),
            json!({"date": "2026-12-07"}),
            "unexpected response",
        ),
        (
            Ok(json!({"items": []})),
            json!({"date": "2026-12-07"}),
            "no time zone",
        ),
    ];
    for (answer, args, cause) in cases {
        let fake = Arc::new(RecordingCalendar {
            lists: HashMap::from([("primary".to_string(), answer)]),
            ..RecordingCalendar::default()
        });
        let (_dir, tool) = conflicts_tool(&alpha_row(""), fake.clone());
        let result = tool.execute(args.clone()).await;
        assert!(result.is_error(), "{args} -> {result:?}");
        assert!(result.content().contains(cause), "{args} -> {result:?}");
        assert_eq!(fake.calls().len(), 1, "one own listing, no owner read");
    }
}

/// The tool registers under its const name and nothing else.
#[test]
fn register_conflicts_adds_exactly_the_named_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root.path().join("trusty-agents"), id);
    let mut registry = ToolRegistry::new();
    register_conflicts(&mut registry, &home);
    for name in CONFLICTS_TOOLS {
        assert!(registry.contains(name), "{name}");
    }
    assert_eq!(registry.schemas().len(), CONFLICTS_TOOLS.len());
}
