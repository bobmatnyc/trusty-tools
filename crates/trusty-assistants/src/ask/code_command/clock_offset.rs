//! "N minutes before or after a clock time", calculated with its day (#14110).
//!
//! Why: the model did this arithmetic in prose, and across midnight it could
//! give a wrong time or name no day.
//! What: [`answer`] takes a message only when the whole of it is one offset
//! from one clock time; any other word leaves the message to the model. The
//! answer is clock arithmetic: it names the day relative to the given time.
//! The message gives no date, so an answer whose span touches the hours in
//! which clocks change says that no such change is counted
//! ([`meets_clock_change`]). A message naming a date or a zone is not taken.
//!
//! | Message | Answer |
//! |---|---|
//! | 30 minutes before 00:10 | 23:40 on the previous day |
//! | What time is 45 minutes after 11:30 pm? | 12:15 am on the next day |
//! | What is 23:50 plus 30 minutes? | 00:20 on the next day |
//! | 30 minutes before 12:10 | the model: noon and midnight give two days |
//! | in 20 minutes | the model: no clock time |
//! | 30 minutes before 00:10 UTC | the model: a zone |
//!
//! Test: `crate::ask::tests::clock_offset_tests` — the whole module.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::ask::{AskEngine, AskKind, TurnRecord, owner_turns};

const HOUR: i64 = 60;
const NOON: i64 = 12 * HOUR;
const DAY: i64 = 24 * HOUR;

/// The hours in which clocks change, 01:00 to 03:00, both ends included.
/// A zone that changes at another hour gets no [`CLOCK_ONLY`] sentence.
const CHANGE_START: i64 = HOUR;
const CHANGE_END: i64 = 3 * HOUR;

/// What closes an answer whose span [`meets_clock_change`].
const CLOCK_ONLY: &str = " This counts clock time only, not a daylight saving change.";

/// `30 minutes`, `2 h` or `1 hour and 30 minutes`.
const DURATION: &str = concat!(
    r"(?:\d{1,4} ?(?:hours?|hrs?|h)(?:,? (?:and )?\d{1,4} ?(?:minutes?|mins?))?",
    r"|\d{1,4} ?(?:minutes?|mins?))",
);

/// `00:10`, `11:30 pm` or `5 p.m.`; a bare `5` too, which [`clock_of`] refuses.
const TIME: &str = r"\d{1,2}(?::\d{2})?(?: ?[ap]\.?m\.?)?";

/// The whole message, lower-cased with single spaces: an optional question
/// opener (`lead`), one offset and one clock time in either order, and an
/// optional "and which day?".
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        concat!(
            r"^(?P<lead>(?:what(?: time and day| day and time| time)?(?: is|'s| will it be)",
            r"(?: it)?(?: the time)?|when(?: is|'s)|calculate) )?",
            r"(?:(?P<dur>{d}) (?P<dir>before|after|earlier than|later than) (?P<at>{t})",
            r"|(?P<at2>{t}) (?P<op>plus|minus|\+) (?P<dur2>{d}))",
            r"(?:,? and (?:on )?(?:what|which) day(?: is (?:it|that))?)?(?:,? please)?[?.!]*$",
        ),
        d = DURATION,
        t = TIME,
    ))
    .expect("static regex")
});

/// A number and the first letter of its unit, in a duration `REQUEST` matched.
static PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+) ?([hm])").expect("static regex"));

/// The hour, the minutes and the am/pm letter of a time `REQUEST` matched.
static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?P<h>\d{1,2})(?::(?P<m>\d{2}))?(?: ?(?P<half>[ap])\.?m\.?)?$")
        .expect("static regex")
});

/// How a clock time was written, so the answer is written the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    /// `00:10`, `08:05` or `17:30`.
    Day24,
    /// `11:30 pm`.
    Half,
    /// `5:00`: morning or evening, or a 24-hour time.
    Open,
}

/// The calculated reply to this turn's `question`, or `None` for the model.
///
/// Why: a bare "30 minutes before 00:10" can also be the owner's reply to the
/// assistant's own question ("When should I remind you?"), which only the
/// model can act on.
/// What: `None` for a turn with files or a kind other than [`AskKind::Ask`],
/// and for a message without a question opener when the last answer in
/// `window` [`asks`] something; otherwise [`answer`].
/// Test: `crate::ask::tests::clock_offset_tests::a_bare_reply_to_a_question_is_left_to_the_model`,
/// `crate::ask::tests::clock_offset_tests::a_turn_with_a_file_is_left_to_the_model`.
pub(super) fn reply(engine: &AskEngine, question: &str, window: &[TurnRecord]) -> Option<String> {
    if engine.kind != AskKind::Ask || !engine.attachments.is_empty() {
        return None;
    }
    let pending = window.last().is_some_and(|turn| asks(&turn.answer));
    answer(owner_turns::owner_question(question), pending)
}

/// Whether `answer` waits for the owner's reply.
fn asks(answer: &str) -> bool {
    let lower = answer.to_lowercase();
    ["?", "tell me", "let me know", "reply yes"]
        .iter()
        .any(|cue| lower.contains(cue))
}

/// The answer to `text` when the whole of it is one offset from one clock
/// time, else `None`. `pending`: the assistant's last answer waits for a
/// reply, so `text` needs a question opener.
///
/// What: a time that does not exist, and a time without am/pm whose day or
/// hour depends on which half of the day is meant, give `None`.
/// Test: `crate::ask::tests::clock_offset_tests::the_time_and_the_day_are_calculated`,
/// `crate::ask::tests::clock_offset_tests::unclear_messages_are_not_taken`.
pub(in crate::ask) fn answer(text: &str, pending: bool) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.to_lowercase().replace('’', "'");
    let found = REQUEST.captures(&text)?;
    if pending && found.name("lead").is_none() {
        return None;
    }
    let part = |a: &str, b: &str| named(&found, a).or_else(|| named(&found, b));
    let duration = part("dur", "dur2")?;
    let at = part("at", "at2")?;
    let back = matches!(part("dir", "op")?, "before" | "earlier than" | "minus");
    let minutes = minutes_of(duration)?;
    let (start, style) = clock_of(at)?;
    let offset = if back { -minutes } else { minutes };
    let (time, day) = shifted(start, style, offset)?;
    let side = if back { "before" } else { "after" };
    // The time and the duration are repeated, so a misread request shows.
    let at = written(start, style);
    // An open time can be meant in either half of the day.
    let change = meets_clock_change(start, offset)
        || (style == Style::Open && meets_clock_change((start + NOON) % DAY, offset));
    let note = if change { CLOCK_ONLY } else { "" };
    Some(format!(
        "{time} {day}. That is {duration} {side} {at}.{note}"
    ))
}

/// The text of group `name`, when it took part in the match.
fn named<'t>(found: &Captures<'t>, name: &str) -> Option<&'t str> {
    found.name(name).map(|m| m.as_str())
}

/// The minutes in a duration such as `1 hour and 30 minutes`.
fn minutes_of(duration: &str) -> Option<i64> {
    PART.captures_iter(duration).try_fold(0, |sum, part| {
        let count: i64 = part[1].parse().ok()?;
        Some(sum + if &part[2] == "h" { count * HOUR } else { count })
    })
}

/// The minutes since midnight of `at` and its style; `None` for no such time
/// and for a bare number such as `5`.
fn clock_of(at: &str) -> Option<(i64, Style)> {
    let found = CLOCK.captures(at)?;
    let digits = named(&found, "h")?;
    let hour: i64 = digits.parse().ok()?;
    let minute: i64 = match named(&found, "m") {
        Some(minute) => minute.parse().ok()?,
        None if found.name("half").is_some() => 0,
        None => return None,
    };
    if minute >= HOUR {
        return None;
    }
    match named(&found, "half") {
        Some(half) => (1..=12).contains(&hour).then(|| {
            let noon = if half == "p" { NOON } else { 0 };
            (hour % 12 * HOUR + minute + noon, Style::Half)
        }),
        None if hour > 23 => None,
        None if hour == 0 || hour > 12 || digits.starts_with('0') => {
            Some((hour * HOUR + minute, Style::Day24))
        }
        None => Some((hour * HOUR + minute, Style::Open)),
    }
}

/// `start` moved by `offset` minutes: the time in `style`, and its day.
///
/// What: an [`Style::Open`] time is moved from both halves of the day; the
/// two must land on the same day and the time must read the same in both,
/// else `None`.
/// Test: `crate::ask::tests::clock_offset_tests::unclear_messages_are_not_taken`.
fn shifted(start: i64, style: Style, offset: i64) -> Option<(String, String)> {
    let total = start + offset;
    let (days, time) = (total.div_euclid(DAY), total.rem_euclid(DAY));
    if style == Style::Open {
        let other = (start + NOON) % DAY + offset;
        if other.div_euclid(DAY) != days || !(1..=12).contains(&(time / HOUR)) {
            return None;
        }
    }
    let day = match days {
        0 => "on the same day".to_string(),
        -1 => "on the previous day".to_string(),
        1 => "on the next day".to_string(),
        n if n < 0 => format!("{} days earlier", -n),
        n => format!("{n} days later"),
    };
    Some((written(time, style), day))
}

/// Whether the span from `start` to `start + offset` touches 01:00 to 03:00
/// on any day, by an end or by passing through.
/// Test: `crate::ask::tests::clock_offset_tests::a_span_that_ends_in_the_change_hours_says_so`,
/// `crate::ask::tests::clock_offset_tests::a_span_through_the_change_hours_says_so`,
/// `crate::ask::tests::clock_offset_tests::a_span_outside_the_change_hours_says_nothing`.
fn meets_clock_change(start: i64, offset: i64) -> bool {
    let first = start.min(start + offset);
    let last = start.max(start + offset);
    // The day of the first 03:00 at or after `first`.
    let day = -(CHANGE_END - first).div_euclid(DAY);
    last >= day * DAY + CHANGE_START
}

/// `time`, in minutes since midnight, as `style` writes it.
fn written(time: i64, style: Style) -> String {
    let (hour, minute) = (time / HOUR, time % HOUR);
    match style {
        Style::Day24 => format!("{hour:02}:{minute:02}"),
        Style::Half => {
            let half = if hour < 12 { "am" } else { "pm" };
            format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
        }
        Style::Open => format!("{hour}:{minute:02}"),
    }
}
