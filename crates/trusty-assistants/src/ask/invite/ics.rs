//! iCalendar reading for meeting invites found in Gmail (#12974).
//!
//! Why: a rescheduled invite arrives as a second message whose calendar part
//! shares the first one's UID. trusty-gworkspace returns Gmail's raw
//! `format=full` JSON, and nothing decoded or parsed the calendar part.
//! What: [`calendar_parts`] lists a message's calendar parts (inline
//! base64url data, or an attachment id); [`decode_base64url`] decodes them;
//! [`parse_ics`] unfolds the lines and reads each top-level VEVENT into an
//! [`IcsEvent`]; [`latest`] picks the organizer's latest version.
//! Test: `crate::ask::invite::tests::ics_tests` — the whole module.

use std::cmp::Ordering;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

/// Calendar parts read from one message.
const MAX_PARTS: usize = 4;

/// Base64url characters of one calendar part read before it is refused.
pub const MAX_PART_CHARS: usize = 512 * 1024;

/// Hosts whose https link is a meeting join link.
const JOIN_HOSTS: &[&str] = &[
    "meet.google.com",
    "zoom.us",
    "teams.microsoft.com",
    "teams.live.com",
    "webex.com",
    "gotomeeting.com",
    "chime.aws",
];

/// Windows zone names some organizers write as TZID, and their IANA zone.
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("Eastern Standard Time", "America/New_York"),
    ("Central Standard Time", "America/Chicago"),
    ("Mountain Standard Time", "America/Denver"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("GMT Standard Time", "Europe/London"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
];

/// One calendar part of a Gmail message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarPart {
    /// The part's base64url data, carried in the message.
    Inline(String),
    /// The id of the attachment that holds the part.
    Attachment(String),
}

/// The calendar parts of a Gmail `format=full` message, in payload order.
///
/// What: a part counts when its MIME type is `text/calendar` or
/// `application/ics`, or its file name ends `.ics`; at most [`MAX_PARTS`].
/// Test: `calendar_parts_are_found_inline_and_behind_an_attachment_id`.
pub fn calendar_parts(message: &Value) -> Vec<CalendarPart> {
    let mut out = Vec::new();
    if let Some(payload) = message.get("payload") {
        walk(payload, &mut out, 0);
    }
    out
}

fn walk(part: &Value, out: &mut Vec<CalendarPart>, depth: usize) {
    if depth > 8 || out.len() >= MAX_PARTS {
        return;
    }
    let lower = |key: &str| {
        part.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let (mime, file) = (lower("mimeType"), lower("filename"));
    if mime.starts_with("text/calendar") || mime == "application/ics" || file.ends_with(".ics") {
        let body = part.get("body");
        let field = |key: &str| {
            body.and_then(|b| b.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let Some(data) = field("data") {
            out.push(CalendarPart::Inline(data));
        } else if let Some(id) = field("attachmentId") {
            out.push(CalendarPart::Attachment(id));
        }
    }
    if let Some(children) = part.get("parts").and_then(Value::as_array) {
        for child in children {
            walk(child, out, depth + 1);
        }
    }
}

/// Decode base64url (or standard base64) text; padding and line breaks are
/// skipped. `None` for any other character.
/// Test: `base64url_decodes_with_and_without_padding`.
pub fn decode_base64url(raw: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for byte in raw.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// A start or end time as the invite gives it.
#[derive(Debug, Clone, PartialEq)]
pub enum IcsTime {
    /// A UTC date-time (`...Z`).
    Utc(DateTime<Utc>),
    /// A local date-time in a known zone.
    Zoned { at: DateTime<Utc>, zone: Tz },
    /// A local date-time with no zone, or a TZID this tool does not know.
    Unzoned {
        local: NaiveDateTime,
        tzid: Option<String>,
    },
    /// An all-day date.
    Date(NaiveDate),
}

impl IcsTime {
    /// The IANA zone name, `UTC`, or `None` when the zone is not known.
    pub fn zone_name(&self) -> Option<String> {
        match self {
            IcsTime::Utc(_) => Some("UTC".to_string()),
            IcsTime::Zoned { zone, .. } => Some(zone.name().to_string()),
            IcsTime::Unzoned { .. } | IcsTime::Date(_) => None,
        }
    }

    /// The time as Google Calendar's `start`/`end` object; `None` without a
    /// known zone.
    pub fn google(&self) -> Option<Value> {
        match self {
            IcsTime::Utc(at) => Some(json!({"dateTime": rfc(*at), "timeZone": "UTC"})),
            IcsTime::Zoned { at, zone } => Some(json!({
                "dateTime": at.with_timezone(zone).to_rfc3339_opts(SecondsFormat::Secs, false),
                "timeZone": zone.name(),
            })),
            IcsTime::Date(date) => Some(json!({"date": date.format("%Y-%m-%d").to_string()})),
            IcsTime::Unzoned { .. } => None,
        }
    }

    /// The time for a tool answer: local text, zone, and UTC when known.
    /// Test: `a_tzid_time_is_reported_with_its_zone_and_utc`.
    pub fn report(&self) -> Value {
        match self {
            IcsTime::Utc(at) => json!({"local": rfc(*at), "time_zone": "UTC", "utc": rfc(*at)}),
            IcsTime::Zoned { at, zone } => json!({
                "local": at.with_timezone(zone).to_rfc3339_opts(SecondsFormat::Secs, false),
                "time_zone": zone.name(), "utc": rfc(*at),
            }),
            IcsTime::Unzoned { local, tzid } => json!({
                "local": local.format("%Y-%m-%dT%H:%M:%S").to_string(),
                "time_zone": tzid, "time_zone_known": false, "utc": Value::Null,
            }),
            IcsTime::Date(date) => {
                json!({"date": date.format("%Y-%m-%d").to_string(), "all_day": true})
            }
        }
    }

    /// This time plus `span`, in the same form.
    fn plus(&self, span: Duration) -> IcsTime {
        match self {
            IcsTime::Utc(at) => IcsTime::Utc(*at + span),
            IcsTime::Zoned { at, zone } => IcsTime::Zoned {
                at: *at + span,
                zone: *zone,
            },
            IcsTime::Unzoned { local, tzid } => IcsTime::Unzoned {
                local: *local + span,
                tzid: tzid.clone(),
            },
            IcsTime::Date(date) => IcsTime::Date(*date + Duration::days(span.num_days())),
        }
    }
}

fn rfc(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// One VEVENT of one invite message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IcsEvent {
    /// The VCALENDAR `METHOD`, upper case; `REQUEST` when absent.
    pub method: String,
    pub uid: String,
    /// The `RECURRENCE-ID` value, for one changed instance of a series.
    pub recurrence_id: Option<String>,
    pub sequence: i64,
    /// `DTSTAMP` as written (UTC basic form sorts as text).
    pub dtstamp: Option<String>,
    pub status: Option<String>,
    pub summary: Option<String>,
    pub organizer: Option<String>,
    pub location: Option<String>,
    pub start: Option<IcsTime>,
    pub end: Option<IcsTime>,
    pub join_link: Option<String>,
    /// The event carries an `RRULE`: a whole series.
    pub series: bool,
}

impl IcsEvent {
    /// Whether this version cancels the meeting.
    pub fn cancelled(&self) -> bool {
        self.method == "CANCEL" || self.status.as_deref() == Some("CANCELLED")
    }

    /// Whether this version is the organizer's: a request, publish or cancel.
    pub fn from_organizer(&self) -> bool {
        matches!(self.method.as_str(), "REQUEST" | "PUBLISH" | "CANCEL")
    }
}

/// One content line: upper-case name, parameters, value.
struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Line {
    fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Unfold RFC 5545 lines: a line starting with a space or tab continues the
/// one before it, less that one character.
/// Test: `a_folded_line_is_unfolded_before_it_is_read`.
pub fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = lines.last_mut()
        {
            last.push_str(rest);
        } else if !raw.is_empty() {
            lines.push(raw.to_string());
        }
    }
    lines
}

/// Split `NAME;P=V;P2="a:b":value` at the first colon outside quotes.
fn split_line(raw: &str) -> Option<Line> {
    let mut quoted = false;
    let colon = raw.char_indices().find_map(|(i, c)| match c {
        '"' => {
            quoted = !quoted;
            None
        }
        ':' if !quoted => Some(i),
        _ => None,
    })?;
    let (head, value) = (&raw[..colon], &raw[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_ascii_uppercase(),
                v.trim().trim_matches('"').to_string(),
            )
        })
        .collect();
    Some(Line {
        name,
        params,
        value: value.to_string(),
    })
}

/// RFC 5545 TEXT unescape: `\n`, `\,`, `\;`, `\\`.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// The zone a TZID names: an IANA name, or a known Windows name.
fn zone_of(tzid: &str) -> Option<Tz> {
    let tzid = tzid.trim().trim_start_matches('/');
    tzid.parse::<Tz>().ok().or_else(|| {
        WINDOWS_ZONES
            .iter()
            .find(|(win, _)| win.eq_ignore_ascii_case(tzid))
            .and_then(|(_, iana)| iana.parse::<Tz>().ok())
    })
}

/// A DTSTART or DTEND line as an [`IcsTime`].
/// Test: `a_tzid_time_is_reported_with_its_zone_and_utc`.
fn time_of(line: &Line) -> Option<IcsTime> {
    let value = line.value.trim();
    if line.param("VALUE") == Some("DATE") || value.len() == 8 {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(IcsTime::Date);
    }
    if let Some(utc) = value.strip_suffix('Z') {
        let naive = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some(IcsTime::Utc(Utc.from_utc_datetime(&naive)));
    }
    let local = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    let tzid = line.param("TZID").map(str::to_string);
    let zoned = tzid.as_deref().and_then(zone_of).and_then(|zone| {
        zone.from_local_datetime(&local)
            .earliest()
            .map(|at| IcsTime::Zoned {
                at: at.with_timezone(&Utc),
                zone,
            })
    });
    Some(zoned.unwrap_or(IcsTime::Unzoned { local, tzid }))
}

/// A DURATION of the form `[+]P[nW][nD][T[nH][nM][nS]]`, up to 31 days.
fn duration_of(raw: &str) -> Option<Duration> {
    let raw = raw.trim().trim_start_matches('+').strip_prefix('P')?;
    let (mut total, mut number, mut time) = (0i64, String::new(), false);
    for c in raw.chars() {
        match c {
            '0'..='9' if number.len() < 6 => number.push(c),
            'T' => time = true,
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                total += n * match (unit, time) {
                    ('W', false) => 604_800,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    if number.is_empty() && total > 0 && total <= 31 * 86_400 {
        Some(Duration::seconds(total))
    } else {
        None
    }
}

/// The first https link in `text` whose host is a meeting host.
fn join_link_in(text: &str) -> Option<String> {
    text.match_indices("https://").find_map(|(at, _)| {
        let rest = &text[at..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(rest.len());
        let link = rest[..end].trim_end_matches(['.', ',', ';', ')']);
        let host = link["https://".len()..]
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        JOIN_HOSTS
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
            .then(|| link.to_string())
    })
}

/// Every top-level VEVENT of `text`, with the VCALENDAR method applied.
///
/// What: properties of nested components (VALARM) are skipped; a VEVENT
/// without a UID is dropped. The join link is, in order, the first meeting
/// link in `X-GOOGLE-CONFERENCE`, `X-MICROSOFT-SKYPETEAMSMEETINGURL`, `URL`,
/// `LOCATION`, then `DESCRIPTION`.
/// Test: `two_versions_of_one_uid_yield_the_higher_sequence`,
/// `a_folded_line_is_unfolded_before_it_is_read`,
/// `a_cancel_method_marks_the_version_cancelled`.
pub fn parse_ics(text: &str) -> Vec<IcsEvent> {
    let (mut events, mut method) = (Vec::new(), "REQUEST".to_string());
    let mut current: Option<Open> = None;
    let mut depth = 0usize;
    for raw in unfold(text) {
        let Some(line) = split_line(&raw) else {
            continue;
        };
        let value = line.value.trim().to_ascii_uppercase();
        match line.name.as_str() {
            "BEGIN" if value == "VEVENT" && depth == 0 => {
                current = Some(Open::default());
                depth = 1;
                continue;
            }
            "BEGIN" if current.is_some() => depth += 1,
            "END" if value == "VEVENT" && depth == 1 => {
                if let Some(open) = current.take() {
                    events.extend(open.finish());
                }
                depth = 0;
                continue;
            }
            "END" if current.is_some() => depth = depth.saturating_sub(1),
            "METHOD" if current.is_none() => method = value,
            _ => {}
        }
        if depth != 1 {
            continue;
        }
        if let Some(open) = current.as_mut() {
            open.read(line);
        }
    }
    for event in &mut events {
        event.method = method.clone();
    }
    events
}

/// One VEVENT being read: the event, its link sources, its DURATION.
#[derive(Default)]
struct Open {
    event: IcsEvent,
    links: Vec<(String, String)>,
    duration: Option<String>,
}

impl Open {
    /// Read one VEVENT property; link sources go to `links`.
    fn read(&mut self, line: Line) {
        let event = &mut self.event;
        let text = || Some(unescape(line.value.trim())).filter(|s| !s.is_empty());
        match line.name.as_str() {
            "UID" => event.uid = line.value.trim().to_string(),
            "RECURRENCE-ID" => event.recurrence_id = text(),
            "SEQUENCE" => event.sequence = line.value.trim().parse().unwrap_or(0),
            "DTSTAMP" => event.dtstamp = text(),
            "STATUS" => event.status = text().map(|s| s.to_ascii_uppercase()),
            "SUMMARY" => event.summary = text(),
            "ORGANIZER" => {
                let address = line.value.trim();
                let address = address
                    .strip_prefix("mailto:")
                    .or_else(|| address.strip_prefix("MAILTO:"))
                    .unwrap_or(address);
                event.organizer = Some(address.to_string()).filter(|s| !s.is_empty());
            }
            "LOCATION" => {
                event.location = text();
                self.links.push(("LOCATION".into(), unescape(&line.value)));
            }
            "DTSTART" => event.start = time_of(&line),
            "DTEND" => event.end = time_of(&line),
            "DURATION" => self.duration = Some(line.value.clone()),
            "RRULE" => event.series = true,
            "X-GOOGLE-CONFERENCE" | "X-MICROSOFT-SKYPETEAMSMEETINGURL" | "URL" | "DESCRIPTION" => {
                self.links.push((line.name.clone(), unescape(&line.value)));
            }
            _ => {}
        }
    }

    /// Close the VEVENT: the end from DURATION when DTEND is absent, the join
    /// link; `None` without a UID.
    fn finish(self) -> Option<IcsEvent> {
        let Open {
            mut event,
            links,
            duration,
        } = self;
        if event.uid.is_empty() {
            return None;
        }
        let span = duration.as_deref().and_then(duration_of);
        if event.end.is_none()
            && let (Some(start), Some(span)) = (&event.start, span)
        {
            event.end = Some(start.plus(span));
        }
        let order = [
            "X-GOOGLE-CONFERENCE",
            "X-MICROSOFT-SKYPETEAMSMEETINGURL",
            "URL",
            "LOCATION",
            "DESCRIPTION",
        ];
        event.join_link = order.iter().find_map(|name| {
            links
                .iter()
                .filter(|(n, _)| n == name)
                .find_map(|(_, v)| join_link_in(v))
        });
        Some(event)
    }
}

/// One version of an invite: the event and the message it came in.
#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    pub event: IcsEvent,
    pub message_id: String,
    /// Gmail's `internalDate`, milliseconds; 0 when absent.
    pub received_ms: i64,
}

/// The tie rule, in words, as tool answers state it.
pub const TIE_RULE: &str = "highest SEQUENCE wins; on equal SEQUENCE the later DTSTAMP wins; \
                            then the later Gmail receipt time; then the greater message id";

/// Order two versions of one invite by [`TIE_RULE`].
fn rank(a: &Version, b: &Version) -> Ordering {
    a.event
        .sequence
        .cmp(&b.event.sequence)
        .then_with(|| a.event.dtstamp.cmp(&b.event.dtstamp))
        .then_with(|| a.received_ms.cmp(&b.received_ms))
        .then_with(|| a.message_id.cmp(&b.message_id))
}

/// The organizer's latest version among `versions` by [`TIE_RULE`]; replies
/// and counter-proposals are not the organizer's and are skipped.
/// Test: `two_versions_of_one_uid_yield_the_higher_sequence`,
/// `equal_sequences_fall_back_to_dtstamp_then_receipt`.
pub fn latest(versions: &[Version]) -> Option<&Version> {
    versions
        .iter()
        .filter(|v| v.event.from_organizer())
        .max_by(|a, b| rank(a, b))
}
