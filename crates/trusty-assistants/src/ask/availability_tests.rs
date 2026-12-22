//! `free_slots` / `check_candidate` tests (#13773): fixtures A and B from the
//! issue, buffers on each side, window edges, recurrence and missing sources.
//!
//! Why: each owner case is one test so a regression names the rule it broke.
//! What: synthetic `list_events` bodies on one day, all times UTC.
//! Test: this module IS the test.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::ask::conflicts::Source;
use crate::ask::gw_backend::BackendError;

fn at(hhmm: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&format!("2026-12-07T{hhmm}:00Z"))
        .expect("time")
        .with_timezone(&Utc)
}

fn row(id: &str, start: &str, end: &str) -> Value {
    json!({
        "id": id,
        "start": {"dateTime": format!("2026-12-07T{start}:00Z")},
        "end": {"dateTime": format!("2026-12-07T{end}:00Z")},
    })
}

fn listing(rows: Vec<Value>) -> Result<Value, BackendError> {
    Ok(json!({"timeZone": "UTC", "items": rows}))
}

fn request(window: (&str, &str), minutes: i64, before: i64, after: i64) -> AvailabilityRequest {
    AvailabilityRequest {
        window_start: at(window.0),
        window_end: at(window.1),
        duration: Duration::minutes(minutes),
        buffer_before: Duration::minutes(before),
        buffer_after: Duration::minutes(after),
    }
}

fn slots_of(req: &AvailabilityRequest, body: &Result<Value, BackendError>) -> Availability {
    let reads = [CalendarRead {
        source: Source::Own,
        listing: body,
    }];
    free_slots(req, &reads).expect("valid request")
}

fn spans(a: &Availability) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    a.slots.iter().map(|s| (s.start, s.end)).collect()
}

fn fixture(middle_end: &str) -> Result<Value, BackendError> {
    listing(vec![
        row("a", "08:30", "09:05"),
        row("b", "09:45", middle_end),
        row("c", "11:00", "12:00"),
    ])
}

#[test]
fn fixture_a_buffers_on_both_sides_leave_one_slot() {
    let req = request(("09:00", "12:00"), 30, 10, 10);
    let a = slots_of(&req, &fixture("10:10"));
    assert!(a.complete());
    assert_eq!(spans(&a), vec![(at("10:20"), at("10:50"))]);
    assert_eq!(a.slots[0].latest_start, at("10:20"));
}

#[test]
fn fixture_b_one_minute_more_leaves_no_slot() {
    let req = request(("09:00", "12:00"), 30, 10, 10);
    let a = slots_of(&req, &fixture("10:11"));
    assert!(a.complete());
    assert_eq!(spans(&a), vec![], "10:21-10:50 is 29 minutes");
}

#[test]
fn buffer_before_is_kept_after_the_previous_event() {
    // Only a before-buffer: the slot starts 15 min after the event ends.
    let req = request(("09:00", "10:00"), 30, 15, 0);
    let a = slots_of(&req, &listing(vec![row("x", "09:00", "09:10")]));
    assert_eq!(spans(&a), vec![(at("09:25"), at("10:00"))]);
}

#[test]
fn buffer_after_is_kept_before_the_next_event() {
    // Only an after-buffer: the slot ends 15 min before the event starts.
    let req = request(("09:00", "10:00"), 30, 0, 15);
    let a = slots_of(&req, &listing(vec![row("x", "09:50", "10:30")]));
    assert_eq!(spans(&a), vec![(at("09:00"), at("09:35"))]);
}

#[test]
fn a_slot_may_start_at_the_window_start_and_end_at_its_end() {
    let req = request(("09:00", "10:00"), 60, 10, 10);
    let empty = slots_of(&req, &listing(vec![]));
    assert_eq!(spans(&empty), vec![(at("09:00"), at("10:00"))]);
    assert_eq!(empty.slots[0].latest_start, at("09:00"));
    // An event just outside the window still costs its buffer at the edge.
    let edge = slots_of(&req, &listing(vec![row("x", "08:00", "08:55")]));
    assert_eq!(spans(&edge), vec![], "08:55 + 10 min leaves 55 minutes");
}

#[test]
fn a_recurring_instance_blocks_its_own_occurrence() {
    // An expanded instance of a series begun long ago, plus a cancelled one.
    let mut instance = row("standup_20261207", "09:30", "10:00");
    instance["recurringEventId"] = json!("standup");
    let mut cancelled = row("standup_x", "10:00", "10:30");
    cancelled["recurringEventId"] = json!("standup");
    cancelled["status"] = json!("cancelled");
    let req = request(("09:00", "11:00"), 30, 0, 0);
    let a = slots_of(&req, &listing(vec![instance, cancelled]));
    assert_eq!(
        spans(&a),
        vec![(at("09:00"), at("09:30")), (at("10:00"), at("11:00"))]
    );
}

#[test]
fn an_unexpanded_series_marks_the_source_missing() {
    // The master row carries the series' first start, outside the window;
    // read as one event it would leave the window looking free.
    let mut master = json!({
        "id": "standup",
        "start": {"dateTime": "2026-01-05T09:30:00Z"},
        "end": {"dateTime": "2026-01-05T10:00:00Z"},
    });
    master["recurrence"] = json!(["RRULE:FREQ=DAILY"]);
    let req = request(("09:00", "11:00"), 30, 0, 0);
    let a = slots_of(&req, &listing(vec![master]));
    assert!(!a.complete());
    assert_eq!(a.slots, vec![]);
    assert!(a.missing[0].reason.contains("recurring"), "{:?}", a.missing);
}

#[test]
fn a_failed_source_is_missing_never_free() {
    let req = request(("09:00", "12:00"), 30, 10, 10);
    let own = fixture("10:10");
    let failed: Result<Value, BackendError> = Err(BackendError::Request);
    let partial = Ok(json!({"items": [], "nextPageToken": "p2"}));
    for broken in [&failed, &partial] {
        let reads = [
            CalendarRead {
                source: Source::Own,
                listing: &own,
            },
            CalendarRead {
                source: Source::Owner,
                listing: broken,
            },
        ];
        let a = free_slots(&req, &reads).expect("valid request");
        assert_eq!(a.slots, vec![], "an unread calendar is not free time");
        assert_eq!(a.missing.len(), 1);
        assert_eq!(a.missing[0].source, Source::Owner);
    }
}

#[test]
fn bad_requests_are_refused() {
    let body = listing(vec![]);
    let reads = [CalendarRead {
        source: Source::Own,
        listing: &body,
    }];
    let cases = [
        (
            request(("10:00", "10:00"), 30, 0, 0),
            AvailabilityError::EmptyWindow,
        ),
        (
            request(("09:00", "10:00"), 0, 0, 0),
            AvailabilityError::NonPositiveDuration,
        ),
        (
            request(("09:00", "10:00"), 30, -1, 0),
            AvailabilityError::NegativeBuffer,
        ),
    ];
    for (req, want) in cases {
        assert_eq!(free_slots(&req, &reads), Err(want));
    }
    let req = request(("09:00", "10:00"), 30, 0, 0);
    assert_eq!(free_slots(&req, &[]), Err(AvailabilityError::NoSources));
}

#[test]
fn a_draft_at_eleven_ten_is_rejected_and_eleven_thirty_fits() {
    // Support-operator case: busy until 11:05, next at 11:55, 10 min each side.
    let req = request(("10:00", "13:00"), 15, 10, 10);
    let body = listing(vec![row("p", "10:00", "11:05"), row("q", "11:55", "13:00")]);
    let a = slots_of(&req, &body);
    assert_eq!(spans(&a), vec![(at("11:15"), at("11:45"))]);
    assert_eq!(
        check_candidate(&req, &a, at("11:10"), at("11:25")),
        CandidateVerdict::Rejected
    );
    assert_eq!(
        check_candidate(&req, &a, at("11:30"), at("11:45")),
        CandidateVerdict::Fits
    );
    // Right start, wrong length.
    assert_eq!(
        check_candidate(&req, &a, at("11:30"), at("11:40")),
        CandidateVerdict::Rejected
    );
}

#[test]
fn a_candidate_with_a_missing_source_is_unknown() {
    let req = request(("09:00", "12:00"), 30, 10, 10);
    let failed: Result<Value, BackendError> = Err(BackendError::Request);
    let a = slots_of(&req, &failed);
    assert_eq!(
        check_candidate(&req, &a, at("10:20"), at("10:50")),
        CandidateVerdict::Unknown
    );
}
