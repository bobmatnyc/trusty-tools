//! `time_overlap` tests (#13773): the overlap and duration rules, each
//! refused input, and rows A and B of the installed-build check.
//!
//! Why: the minutes are the answer, so every rule is pinned here.
//! Test: this module IS the test.

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry};

use super::*;

/// 2026-12-07 at `hh:mm` UTC.
fn at(hh_mm: &str) -> DateTime<Utc> {
    parse_time(&format!("2026-12-07T{hh_mm}:00Z"), None, "t").expect("a fixture time")
}

fn span(a: &str, b: &str) -> Interval {
    Interval::new(at(a), at(b), "fixture").expect("a fixture interval")
}

/// The error `measure` gives for `args`.
fn refused(args: Value) -> String {
    measure(&args).expect_err("the arguments are refused")
}

#[test]
fn overlap_covers_none_partial_containment_and_touching() {
    let booking = span("10:00", "11:00");
    for (case, candidate, minutes) in [
        ("none", span("08:00", "09:00"), 0),
        ("partial", span("10:40", "11:30"), 20),
        ("candidate inside", span("10:15", "10:45"), 30),
        ("booking inside", span("09:00", "12:00"), 60),
        ("touching before", span("09:00", "10:00"), 0),
        ("touching after", span("11:00", "11:30"), 0),
    ] {
        assert_eq!(candidate.overlap_minutes(&booking), minutes, "{case}");
        assert_eq!(
            booking.overlap_minutes(&candidate),
            minutes,
            "{case}, reversed"
        );
    }
}

#[test]
fn an_end_before_or_at_its_start_is_refused() {
    for end in ["09:59", "10:00"] {
        let err = Interval::new(at("10:00"), at(end), "candidate").expect_err("refused");
        assert_eq!(err, "`candidate`: `end` is not after `start`");
    }
    let err = refused(
        json!({"candidate": {"start": "2026-12-07T10:00:00Z", "end": "2026-12-07T10:00:00Z"},
        "bookings": [{"start": "2026-12-07T11:00:00Z", "end": "2026-12-07T10:00:00Z"}]}),
    );
    assert_eq!(err, "`candidate`: `end` is not after `start`");
    let err = refused(
        json!({"candidate": {"start": "2026-12-07T09:00:00Z", "end": "2026-12-07T10:00:00Z"},
        "bookings": [{"start": "2026-12-07T11:00:00Z", "end": "2026-12-07T10:00:00Z"}]}),
    );
    assert_eq!(err, "`bookings[0]`: `end` is not after `start`");
}

#[test]
fn an_unparseable_time_is_refused() {
    for raw in ["2:00 pm", "tomorrow at noon", "2026-13-07T10:00:00Z", ""] {
        let err = refused(json!({"candidate": {"start": raw, "end": "2026-12-07T10:00:00Z"}}));
        assert!(
            err.starts_with("`candidate.start` is not a time"),
            "{raw}: {err}"
        );
        // #13773: the typed text never reaches the error, so never the log.
        assert!(raw.is_empty() || !err.contains(raw), "{raw}: {err}");
    }
    let err = refused(
        json!({"candidate": {"start": "2026-12-07T10:00:30Z", "end": "2026-12-07T11:00:00Z"}}),
    );
    assert_eq!(
        err,
        "`candidate.start` must be a whole minute, with no seconds"
    );
}

#[test]
fn a_local_time_needs_a_zone_and_a_single_meaning() {
    let ny: Tz = "America/New_York".parse().expect("zone");
    let err = parse_time("2026-12-07T10:00", None, "candidate.start").expect_err("no zone");
    assert_eq!(
        err,
        "`candidate.start` has no UTC offset: add one, or give `time_zone`"
    );
    // 01:30 on 2026-11-01 happens twice in New York; 02:30 on 2026-03-08 never.
    let err = parse_time("2026-11-01T01:30", Some(ny), "candidate.start").expect_err("twice");
    assert!(err.contains("occurs twice in America/New_York"), "{err}");
    let err = parse_time("2026-03-08T02:30", Some(ny), "candidate.end").expect_err("absent");
    assert!(err.contains("does not exist in America/New_York"), "{err}");
    let t = parse_time("2026-12-07T10:00", Some(ny), "t").expect("winter time");
    assert_eq!(t, at("15:00"));
    // An offset wins over `time_zone`.
    let t = parse_time("2026-12-07T10:00:00+00:00", Some(ny), "t").expect("offset");
    assert_eq!(t, at("10:00"));
}

#[test]
fn bad_arguments_are_refused_with_their_exact_message() {
    let ok = json!({"start": "2026-12-07T10:00:00Z", "end": "2026-12-07T11:00:00Z"});
    for (args, want) in [
        (json!({}), "`candidate` is required"),
        (
            json!({"candidate": ok, "note": "lunch with a friend"}),
            "`arguments` has an unknown key; allowed: `candidate`, `bookings`, `time_zone`",
        ),
        (
            json!({"candidate": {"start": "2026-12-07T10:00:00Z", "end": "2026-12-07T11:00:00Z",
                              "title": "private"}}),
            "`candidate` has an unknown key; allowed: `start`, `end`",
        ),
        (
            json!({"candidate": {"start": "2026-12-07T10:00:00Z"}}),
            "`candidate.end` is required, as a string",
        ),
        (
            json!({"candidate": ok, "bookings": {}}),
            "`bookings` must be an array",
        ),
        (
            json!({"candidate": ok, "time_zone": "Mars/Base"}),
            "`time_zone` is not an IANA time zone",
        ),
        (
            json!({"candidate": ok, "bookings": vec![ok.clone(); MAX_BOOKINGS + 1]}),
            "`bookings` holds more than 50 entries",
        ),
    ] {
        assert_eq!(refused(args), want);
    }
}

/// Row A of #13773: bookings 2:00-2:47 pm and 3:15-4:00 pm; the 2:35-3:15
/// event moved to 2:47-3:27 overlaps 3:15-4:00 by 12 minutes, so it does
/// not fit; it shares only an edge with 2:00-2:47.
#[test]
fn row_a_the_moved_event_overlaps_the_later_booking_by_twelve_minutes() {
    let bookings = json!([{"start": "2026-12-22T14:00", "end": "2026-12-22T14:47"},
                          {"start": "2026-12-22T15:15", "end": "2026-12-22T16:00"}]);
    let report = measure(
        &json!({"time_zone": "America/New_York", "bookings": bookings,
        "candidate": {"start": "2026-12-22T14:47", "end": "2026-12-22T15:27"}}),
    )
    .expect("row A measures");
    assert_eq!(report["fits"], json!(false));
    assert_eq!(report["overlapping_bookings"], json!(1));
    assert_eq!(report["candidate"]["duration_minutes"], json!(40));
    assert_eq!(report["bookings"][0]["overlap_minutes"], json!(0));
    assert_eq!(report["bookings"][1]["overlap_minutes"], json!(12));
    assert_eq!(report["bookings"][1]["start"], json!("2026-12-22T15:15"));
    // The original 2:35-3:15 slot overlapped the earlier booking instead.
    let before = measure(
        &json!({"time_zone": "America/New_York", "bookings": bookings,
        "candidate": {"start": "2026-12-22T14:35", "end": "2026-12-22T15:15"}}),
    )
    .expect("the original slot measures");
    assert_eq!(before["bookings"][0]["overlap_minutes"], json!(12));
    assert_eq!(before["bookings"][1]["overlap_minutes"], json!(0));
}

/// Row B of #13773: 11:20-11:35 is 15 minutes, not 50.
#[test]
fn row_b_duration_is_fifteen_minutes() {
    let report = measure(&json!({"candidate":
        {"start": "2026-12-22T11:20:00-05:00", "end": "2026-12-22T11:35:00-05:00"}}))
    .expect("row B measures");
    assert_eq!(report["candidate"]["duration_minutes"], json!(15));
    assert_eq!(report["bookings"], json!([]));
    // #13773: no bookings, so no fit was checked.
    assert_eq!(report["fits"], Value::Null);
    assert_eq!(span("11:20", "11:35").duration_minutes(), 15);
    // Across midnight, with dates given.
    let late = measure(&json!({"candidate": {"start": "2026-12-22T23:30:00Z",
        "end": "2026-12-23T00:45:00Z"}}))
    .expect("across midnight");
    assert_eq!(late["candidate"]["duration_minutes"], json!(75));
}

#[test]
fn the_tool_is_registered_under_its_name() {
    let mut registry = ToolRegistry::new();
    register_time_overlap(&mut registry);
    assert!(registry.contains(TIME_OVERLAP_TOOL_NAME));
    let schema = TimeOverlapTool.schema();
    assert_eq!(schema["function"]["name"], json!(TIME_OVERLAP_TOOL_NAME));
    assert_eq!(
        schema["function"]["parameters"]["required"],
        json!(["candidate"])
    );
}

#[tokio::test]
async fn the_tool_answers_through_its_executor() {
    let ok = TimeOverlapTool
        .execute(
            json!({"candidate": {"start": "2026-12-22T11:20:00Z", "end": "2026-12-22T11:35:00Z"}}),
        )
        .await;
    assert!(!ok.is_error(), "expected success: {ok:?}");
    let body: Value = serde_json::from_str(ok.content()).expect("json");
    assert_eq!(body["candidate"]["duration_minutes"], json!(15));
    let err = TimeOverlapTool.execute(json!({})).await;
    assert!(err.is_error(), "{err:?}");
    assert_eq!(err.content(), "time_overlap: `candidate` is required");
}

/// #13773 fix round: with no bookings (absent or empty) `fits` is null and
/// the note says why; it is never `true` for an unchecked fit.
#[test]
fn no_bookings_checks_no_fit() {
    let candidate = json!({"start": "2026-12-22T11:20:00Z", "end": "2026-12-22T11:35:00Z"});
    for args in [
        json!({"candidate": candidate}),
        json!({"candidate": candidate, "bookings": []}),
    ] {
        let report = measure(&args).expect("measures");
        assert_eq!(report["fits"], Value::Null, "{args}");
        // No booking was checked, so no count of overlaps is stated.
        assert_eq!(report["overlapping_bookings"], Value::Null, "{args}");
        let note = report["note"].as_str().expect("a note");
        assert!(
            note.contains("not checked because no bookings were given"),
            "{note}"
        );
    }
    let schema = TimeOverlapTool.schema();
    let about = schema["function"]["description"]
        .as_str()
        .expect("description");
    assert!(
        about.contains("`fits` covers only the bookings passed in"),
        "{about}"
    );
    assert!(about.contains("calendar_availability"), "{about}");
}

/// #13773 fix round: an unknown key, free text or one word, never reaches the
/// error, so never the refused call's detail log line.
#[tokio::test]
async fn a_free_text_key_is_never_echoed() {
    let ok = json!({"start": "2026-12-07T10:00:00Z", "end": "2026-12-07T11:00:00Z"});
    let top = "`arguments` has an unknown key; allowed: `candidate`, `bookings`, `time_zone`";
    for key in ["Saffron ledger memo", "Saffron"] {
        let mut inner = ok.clone();
        inner[key] = json!("x");
        let mut outer = json!({"candidate": ok});
        outer[key] = json!(1);
        for (args, want) in [
            (outer, top),
            (
                json!({"candidate": inner}),
                "`candidate` has an unknown key; allowed: `start`, `end`",
            ),
            (
                json!({"candidate": ok, "bookings": [inner]}),
                "`bookings[0]` has an unknown key; allowed: `start`, `end`",
            ),
        ] {
            let result = TimeOverlapTool.execute(args).await;
            assert!(result.is_error(), "{result:?}");
            assert_eq!(result.content(), format!("time_overlap: {want}"));
            let line = crate::ask::live_state::tool_call_detail_line(
                TIME_OVERLAP_TOOL_NAME,
                &json!({}),
                false,
                result.content(),
            )
            .expect("a detail line");
            assert!(!line.contains("Saffron"), "{line}");
        }
    }
}

/// #13773 fix round: a range across the spring-forward gap is real minutes.
/// Case 8 of nonarrival-controls-14017.json: DST gap, 01:30 to 03:30 New York is 60.
#[test]
fn a_range_across_a_clock_change_counts_real_minutes() {
    let report = measure(&json!({"time_zone": "America/New_York",
        "candidate": {"start": "2026-03-08T01:30", "end": "2026-03-08T03:30"}}))
    .expect("measures");
    assert_eq!(report["candidate"]["duration_minutes"], json!(60));
}

/// #13773 fix round: offsets are compared as instants; mixed -05:00 and Z.
#[test]
fn mixed_offsets_compare_as_instants() {
    let report = measure(&json!({
        "candidate": {"start": "2026-12-22T10:00:00-05:00", "end": "2026-12-22T11:00:00-05:00"},
        "bookings": [{"start": "2026-12-22T15:45:00Z", "end": "2026-12-22T17:00:00Z"}]}))
    .expect("measures");
    assert_eq!(report["bookings"][0]["overlap_minutes"], json!(15));
    assert_eq!(report["fits"], json!(false));
}

/// #13773 fix round: several bookings overlapping the candidate and each other.
#[test]
fn several_overlapping_bookings_are_each_measured() {
    let report = measure(&json!({
        "candidate": {"start": "2026-12-22T10:00:00Z", "end": "2026-12-22T11:00:00Z"},
        "bookings": [
            {"start": "2026-12-22T09:30:00Z", "end": "2026-12-22T10:20:00Z"},
            {"start": "2026-12-22T10:10:00Z", "end": "2026-12-22T10:40:00Z"},
            {"start": "2026-12-22T10:50:00Z", "end": "2026-12-22T12:00:00Z"},
            {"start": "2026-12-22T11:00:00Z", "end": "2026-12-22T11:30:00Z"}]}))
    .expect("measures");
    let overlaps: Vec<i64> = report["bookings"]
        .as_array()
        .expect("bookings")
        .iter()
        .map(|b| b["overlap_minutes"].as_i64().expect("minutes"))
        .collect();
    assert_eq!(overlaps, vec![20, 30, 10, 0]);
    assert_eq!(report["overlapping_bookings"], json!(3));
    assert_eq!(report["fits"], json!(false));
}

/// Case 9 of nonarrival-controls-14017.json: DST ambiguous hour is refused.
#[test]
fn case_9_an_ambiguous_fall_back_start_is_refused_and_each_reading_measures() {
    let err = refused(json!({"time_zone": "America/New_York",
        "candidate": {"start": "2026-11-01T01:30", "end": "2026-11-01T02:30"}}));
    assert_eq!(
        err,
        "`candidate.start` occurs twice in America/New_York (clock change): \
         give it with an offset"
    );
    // The control's two readings, once each 01:30 is given in UTC: 120 and 60.
    for (start, minutes) in [("2026-11-01T05:30:00Z", 120), ("2026-11-01T06:30:00Z", 60)] {
        let report = measure(&json!({"candidate": {"start": start,
            "end": "2026-11-01T07:30:00Z"}}))
        .expect("measures");
        assert_eq!(
            report["candidate"]["duration_minutes"],
            json!(minutes),
            "{start}"
        );
    }
}

/// Case 10 of nonarrival-controls-14017.json: cross-zone difference is 60.
#[test]
fn case_10_new_york_noon_to_los_angeles_ten_is_sixty_minutes() {
    // The tool takes one `time_zone`, so the Los Angeles end goes in with its offset.
    let la: Tz = "America/Los_Angeles".parse().expect("zone");
    let naive =
        NaiveDateTime::parse_from_str("2026-06-01T10:00", "%Y-%m-%dT%H:%M").expect("a local time");
    let end = la
        .from_local_datetime(&naive)
        .single()
        .expect("one meaning")
        .to_rfc3339();
    let report = measure(&json!({"time_zone": "America/New_York",
        "candidate": {"start": "2026-06-01T12:00", "end": end}}))
    .expect("measures");
    assert_eq!(report["candidate"]["duration_minutes"], json!(60));
}
