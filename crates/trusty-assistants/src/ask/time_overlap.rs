//! `time_overlap`: minutes of overlap and duration for typed times (#13773).
//!
//! Why: on build 736fa924b both assistants said a moved event fits when it
//! overlapped a booking by 12 minutes, and one gave 50 minutes for
//! 11:20-11:35. Minutes must come from code, never from the model.
//! What: a pure tool. It takes a candidate interval and a list of bookings
//! and returns each interval's `duration_minutes` and the candidate's
//! `overlap_minutes` against each booking. It reads no calendar, no account,
//! no file and no clock. Intervals are half-open, so two that only touch at
//! an endpoint share 0 minutes. Bad input fails with a tool error: an
//! unknown key, an unparseable time, an end not after its start, seconds in
//! a time, a local time with no zone, or a local time a clock change makes
//! ambiguous or nonexistent. Errors name an expected key, or an unknown key
//! only when it is an identifier; never the typed value or free text.
//! Test: `crate::ask::time_overlap::tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::offset::LocalResult;
use chrono::{DateTime, NaiveDateTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

/// The tool's registered name.
pub const TIME_OVERLAP_TOOL_NAME: &str = "time_overlap";

/// Most bookings one call takes; bounds the result and its log line.
pub const MAX_BOOKINGS: usize = 50;

/// The local forms accepted with `time_zone`; no offset, whole minutes.
const LOCAL_FORMATS: &[&str] = &["%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S"];

/// Register the tool; it holds no state. Test: `the_tool_is_registered_under_its_name`.
pub fn register_time_overlap(registry: &mut ToolRegistry) {
    // #13773: pure, so unconditional and never behind `grants.allows`.
    registry.register(Arc::new(TimeOverlapTool));
}

/// One interval, already validated: `start < end`, whole minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Interval {
    /// A validated interval; `where_` names it in the error.
    /// Test: `an_end_before_or_at_its_start_is_refused`.
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>, where_: &str) -> Result<Self, String> {
        if end <= start {
            return Err(format!("`{where_}`: `end` is not after `start`"));
        }
        Ok(Self { start, end })
    }

    /// Whole minutes from start to end. Test: `row_b_duration_is_fifteen_minutes`.
    pub fn duration_minutes(&self) -> i64 {
        (self.end - self.start).num_minutes()
    }

    /// Minutes both intervals cover; 0 when they are apart or only touch.
    /// Test: `overlap_covers_none_partial_containment_and_touching`.
    pub fn overlap_minutes(&self, other: &Interval) -> i64 {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (end - start).num_minutes().max(0)
    }
}

/// Parse one time: RFC 3339 with an offset, or a local date-time in `zone`.
/// Test: `a_local_time_needs_a_zone_and_a_single_meaning`, `an_unparseable_time_is_refused`.
pub fn parse_time(raw: &str, zone: Option<Tz>, key: &str) -> Result<DateTime<Utc>, String> {
    let parsed = match DateTime::parse_from_rfc3339(raw) {
        Ok(t) => t.with_timezone(&Utc),
        Err(_) => {
            let naive = LOCAL_FORMATS
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(raw, f).ok())
                .ok_or(format!(
                    "`{key}` is not a time: use RFC 3339 with an offset, or \
                     YYYY-MM-DDTHH:MM with `time_zone`"
                ))?;
            let zone = zone.ok_or(format!(
                "`{key}` has no UTC offset: add one, or give `time_zone`"
            ))?;
            // #13773: a clock change makes a local time double or absent; never guess.
            match zone.from_local_datetime(&naive) {
                LocalResult::Single(t) => t.with_timezone(&Utc),
                LocalResult::Ambiguous(..) => {
                    return Err(format!(
                        "`{key}` occurs twice in {} (clock change): give it with an offset",
                        zone.name()
                    ));
                }
                LocalResult::None => {
                    return Err(format!(
                        "`{key}` does not exist in {} (clock change): give it with an offset",
                        zone.name()
                    ));
                }
            }
        }
    };
    if parsed.second() != 0 || parsed.nanosecond() != 0 {
        return Err(format!("`{key}` must be a whole minute, with no seconds"));
    }
    Ok(parsed)
}

/// `value` as an object holding only `allowed` keys; `where_` names it.
fn object<'a>(
    value: &'a Value,
    allowed: &[&str],
    where_: &str,
) -> Result<&'a Map<String, Value>, String> {
    let map = value
        .as_object()
        .ok_or(format!("`{where_}` must be an object"))?;
    if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        // #13773: the key is echoed only when it is an identifier; free text
        // never reaches the error, so never the detail log line.
        return Err(if is_identifier(key) {
            format!("`{where_}` has an unknown key `{key}`")
        } else {
            format!("`{where_}` has an unknown key")
        });
    }
    Ok(map)
}

/// Whether `key` matches `^[A-Za-z_][A-Za-z0-9_]{0,31}$`.
/// Test: `a_free_text_key_is_never_echoed`.
fn is_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && key.len() <= 32
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One `{start, end}` object: the typed strings and the interval.
fn interval(
    value: &Value,
    zone: Option<Tz>,
    where_: &str,
) -> Result<(String, String, Interval), String> {
    let map = object(value, &["start", "end"], where_)?;
    let text = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(format!("`{where_}.{key}` is required, as a string"))
    };
    let (start, end) = (text("start")?, text("end")?);
    let parsed = Interval::new(
        parse_time(&start, zone, &format!("{where_}.start"))?,
        parse_time(&end, zone, &format!("{where_}.end"))?,
        where_,
    )?;
    Ok((start, end, parsed))
}

/// The whole call: validate `args`, then measure. Pure; the tool's body.
///
/// Why: the minutes are the answer, so they are computed here and returned
/// next to the typed times they came from.
/// What: `{candidate: {start, end}, bookings?: [{start, end}], time_zone?}`
/// in; out the typed times, `duration_minutes` of each interval,
/// `overlap_minutes` of the candidate against each booking (in input order),
/// `overlapping_bookings` and `fits`: true when every overlap is 0, and
/// null when no booking was given, since nothing was checked.
/// Test: `row_a_the_moved_event_overlaps_the_later_booking_by_twelve_minutes`,
/// `row_b_duration_is_fifteen_minutes`, `bad_arguments_are_refused_with_the_key_named`,
/// `no_bookings_checks_no_fit`.
pub fn measure(args: &Value) -> Result<Value, String> {
    let top = object(args, &["candidate", "bookings", "time_zone"], "arguments")?;
    let zone = match top.get("time_zone") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .and_then(|z| z.parse::<Tz>().ok())
                .ok_or("`time_zone` is not an IANA time zone")?,
        ),
    };
    let candidate = top.get("candidate").ok_or("`candidate` is required")?;
    let (c_start, c_end, cand) = interval(candidate, zone, "candidate")?;
    let listed = match top.get("bookings") {
        None => &[][..],
        Some(v) => v
            .as_array()
            .ok_or("`bookings` must be an array")?
            .as_slice(),
    };
    if listed.len() > MAX_BOOKINGS {
        return Err(format!("`bookings` holds more than {MAX_BOOKINGS} entries"));
    }
    let mut bookings = Vec::with_capacity(listed.len());
    for (i, value) in listed.iter().enumerate() {
        let (start, end, booking) = interval(value, zone, &format!("bookings[{i}]"))?;
        bookings.push(json!({
            "index": i, "start": start, "end": end,
            "duration_minutes": booking.duration_minutes(),
            "overlap_minutes": cand.overlap_minutes(&booking),
        }));
    }
    let overlapping = bookings
        .iter()
        .filter(|b| b["overlap_minutes"].as_i64().is_some_and(|m| m > 0))
        .count();
    // #13773: with no bookings nothing was checked, so `fits` is null, never true.
    let (fits, note) = if bookings.is_empty() {
        (
            Value::Null,
            "computed in code: quote these minutes; the fit was not checked because no \
             bookings were given; a fit against the calendar is the `calendar_availability` \
             tool's answer",
        )
    } else {
        (
            json!(overlapping == 0),
            "computed in code: quote these minutes; `fits` covers only the bookings given; \
             intervals that only touch at an endpoint share 0 minutes",
        )
    };
    Ok(json!({
        "candidate": {"start": c_start, "end": c_end,
                      "duration_minutes": cand.duration_minutes()},
        "bookings": bookings,
        "overlapping_bookings": overlapping,
        "fits": fits,
        "note": note,
    }))
}

/// The tool. Test: `the_tool_answers_through_its_executor`.
pub struct TimeOverlapTool;

#[async_trait]
impl ToolExecutor for TimeOverlapTool {
    fn name(&self) -> &str {
        TIME_OVERLAP_TOOL_NAME
    }

    fn schema(&self) -> Value {
        let span = |what: &str| {
            json!({"type": "object", "additionalProperties": false, "description": what,
                   "properties": {
                       "start": {"type": "string", "description": "RFC 3339 with offset, or YYYY-MM-DDTHH:MM with `time_zone`."},
                       "end": {"type": "string", "description": "Same form as start; must be after it."}},
                   "required": ["start", "end"]})
        };
        json!({
            "type": "function",
            "function": {
                "name": TIME_OVERLAP_TOOL_NAME,
                "description": "Exact minutes for times the user typed or a tool returned: the \
                                duration of a candidate interval, and how many minutes it \
                                overlaps each booking. Use it for every duration, overlap or \
                                'does it fit' answer instead of working minutes out by hand; \
                                pass the times as given, and the whole moved interval, not only \
                                its start. Intervals that only touch at an endpoint overlap by \
                                0 minutes. `fits` covers only the bookings passed in, and is \
                                null when none are given; whether a time is free on the \
                                calendar is the `calendar_availability` tool's answer. Reads \
                                no calendar; computes only.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "candidate": span("The interval to measure or place."),
                        "bookings": {"type": "array", "maxItems": MAX_BOOKINGS,
                                     "items": span("A booked interval."),
                                     "description": "Bookings to check the candidate against; default none."},
                        "time_zone": {"type": "string", "description": "IANA zone for times given without an offset."}
                    },
                    "required": ["candidate"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        match measure(&args) {
            Ok(report) => ToolResult::ok(report.to_string()),
            Err(cause) => ToolResult::err(format!("{TIME_OVERLAP_TOOL_NAME}: {cause}")),
        }
    }
}

#[cfg(test)]
#[path = "time_overlap_tests.rs"]
mod tests;
