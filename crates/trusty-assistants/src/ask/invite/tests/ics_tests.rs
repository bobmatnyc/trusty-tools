//! iCalendar parsing and the tie rule (#12974). Fixture-only.
//! Test: this module IS the test.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::json;

use super::super::backend::events_by_uid_url;
use super::super::copy_event_id;
use super::super::ics::{
    CalendarPart, IcsTime, Version, calendar_parts, decode_base64url, latest, parse_ics, unfold,
};
use super::{JOIN, UID, first_invite, ics, reschedule};

fn version(text: &str, message_id: &str, received_ms: i64) -> Version {
    let event = parse_ics(text).into_iter().next().expect("one VEVENT");
    Version {
        event,
        message_id: message_id.to_string(),
        received_ms,
    }
}

#[test]
fn base64url_decodes_with_and_without_padding() {
    let text = "BEGIN:VCALENDAR\r\nSUMMARY:a?b>c~\r\n";
    for encoded in [URL_SAFE_NO_PAD.encode(text), STANDARD.encode(text)] {
        let bytes = decode_base64url(&encoded).expect("decodes");
        assert_eq!(String::from_utf8(bytes).expect("utf8"), text);
    }
    assert_eq!(decode_base64url("not*base64"), None);
}

#[test]
fn calendar_parts_are_found_inline_and_behind_an_attachment_id() {
    let message = json!({"payload": {"mimeType": "multipart/mixed", "parts": [
        {"mimeType": "multipart/alternative", "parts": [
            {"mimeType": "text/plain", "body": {"data": "eA"}},
            {"mimeType": "text/calendar; method=REQUEST", "body": {"data": "QkVHSU4"}},
        ]},
        {"mimeType": "application/octet-stream", "filename": "Invite.ICS",
         "body": {"attachmentId": "att-1"}},
        {"mimeType": "application/pdf", "filename": "agenda.pdf",
         "body": {"attachmentId": "att-2"}},
    ]}});
    assert_eq!(
        calendar_parts(&message),
        [
            CalendarPart::Inline("QkVHSU4".into()),
            CalendarPart::Attachment("att-1".into())
        ]
    );
    assert!(calendar_parts(&json!({"payload": {"mimeType": "text/plain"}})).is_empty());
}

/// A folded SUMMARY and a folded join link read as one line each.
#[test]
fn a_folded_line_is_unfolded_before_it_is_read() {
    assert_eq!(
        unfold("A:one\r\n two\r\n\tthree\r\nB:x\n"),
        ["A:onetwothree", "B:x"]
    );
    let text = first_invite()
        .replace(
            "SUMMARY:Synthetic design review\r\n",
            "SUMMARY:Synthetic des\r\n ign review\\, part 2\r\n",
        )
        .replace(
            &format!("X-GOOGLE-CONFERENCE:{JOIN}\r\n"),
            "X-GOOGLE-CONFERENCE:https://meet.goo\r\n gle.com/abc-defg-hij\r\n",
        );
    let event = &parse_ics(&text)[0];
    assert_eq!(
        event.summary.as_deref(),
        Some("Synthetic design review, part 2")
    );
    assert_eq!(event.join_link.as_deref(), Some(JOIN));
    assert_eq!(event.uid, UID);
}

#[test]
fn a_tzid_time_is_reported_with_its_zone_and_utc() {
    let event = &parse_ics(&reschedule())[0];
    let start = event.start.as_ref().expect("start");
    assert_eq!(
        start.report(),
        json!({"local": "2026-12-11T14:00:00-05:00", "time_zone": "America/New_York",
               "utc": "2026-12-11T19:00:00Z"})
    );
    assert_eq!(
        start.google(),
        Some(json!({"dateTime": "2026-12-11T14:00:00-05:00", "timeZone": "America/New_York"}))
    );
    // A Windows zone name maps to its IANA zone; an unknown one stays unknown.
    let windows = reschedule().replace("TZID=America/New_York", "TZID=\"Eastern Standard Time\"");
    let event = &parse_ics(&windows)[0];
    assert_eq!(
        event.start.as_ref().and_then(IcsTime::zone_name).as_deref(),
        Some("America/New_York")
    );
    let unknown = reschedule().replace("TZID=America/New_York", "TZID=Custom Zone 7");
    let event = &parse_ics(&unknown)[0];
    let start = event.start.as_ref().expect("start");
    assert_eq!(start.zone_name(), None);
    assert_eq!(start.google(), None);
    assert_eq!(start.report()["time_zone_known"], false);
}

#[test]
fn a_cancel_method_marks_the_version_cancelled() {
    let cancel = ics(
        "CANCEL",
        2,
        "20261211T140000",
        "20261211T150000",
        "STATUS:CANCELLED\r\n",
    );
    let event = &parse_ics(&cancel)[0];
    assert!(event.cancelled());
    assert!(event.from_organizer());
    let cancelled = "STATUS:CANCELLED\r\n";
    let status_only = ics(
        "REQUEST",
        2,
        "20261211T140000",
        "20261211T150000",
        cancelled,
    );
    assert!(parse_ics(&status_only)[0].cancelled());
    assert!(!parse_ics(&reschedule())[0].cancelled());
    // An attendee's reply is never the organizer's version.
    let reply = ics("REPLY", 9, "20261212T090000", "20261212T100000", "");
    assert!(!parse_ics(&reply)[0].from_organizer());
}

#[test]
fn two_versions_of_one_uid_yield_the_higher_sequence() {
    let versions = [
        version(&reschedule(), "m-second", 1),
        version(&first_invite(), "m-first", 2),
        version(
            &ics("REPLY", 9, "20261212T090000", "20261212T100000", ""),
            "m-reply",
            3,
        ),
    ];
    let best = latest(&versions).expect("a latest version");
    assert_eq!(best.message_id, "m-second");
    assert_eq!(best.event.sequence, 1);
}

/// Tie rule: equal SEQUENCE → later DTSTAMP → later receipt → greater id.
#[test]
fn equal_sequences_fall_back_to_dtstamp_then_receipt() {
    let early = ics("REQUEST", 1, "20261211T140000", "20261211T150000", "");
    let late = early.replace("DTSTAMP:20261202T120000Z", "DTSTAMP:20261203T090000Z");
    assert_ne!(early, late);
    let versions = [version(&late, "m-a", 1), version(&early, "m-b", 9)];
    assert_eq!(latest(&versions).expect("latest").message_id, "m-a");
    let versions = [version(&early, "m-a", 1), version(&early, "m-b", 9)];
    assert_eq!(latest(&versions).expect("latest").message_id, "m-b");
    let versions = [version(&early, "m-b", 5), version(&early, "m-a", 5)];
    assert_eq!(latest(&versions).expect("latest").message_id, "m-b");
}

#[test]
fn the_copy_id_is_stable_and_in_googles_alphabet() {
    let id = copy_event_id(UID, None);
    assert_eq!(id, copy_event_id(UID, None));
    assert_eq!(id.len(), 32);
    assert!(
        id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'v')),
        "{id}"
    );
    assert_ne!(id, copy_event_id(UID, Some("20261211T140000")));
    assert_ne!(id, copy_event_id("other@example.com", None));
}

#[test]
fn the_uid_lookup_url_is_encoded_and_asks_for_cancelled_events_too() {
    let url = events_by_uid_url("owner-cal@example.com", "a b/c?d@example.com");
    assert!(
        url.ends_with(
            "/calendars/owner-cal%40example.com/events?iCalUID=a%20b%2Fc%3Fd%40example.com\
             &showDeleted=true&maxResults=50"
        ),
        "{url}"
    );
}
