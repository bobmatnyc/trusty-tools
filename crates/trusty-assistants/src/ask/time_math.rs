//! Deterministic clock arithmetic for arrival, lateness and interval
//! questions (#13994, #14017, parent #12453).
//!
//! Why: a model's own clock arithmetic is not deterministic, so the verdict,
//! the margin and a draft ETA could disagree (#13994). #14017: no reply,
//! draft or tool call may state a time the calculation did not produce.
//! What: [`arrival`] is the one arrival calculation: one signed margin drives
//! the verdict and the ETA. [`facts`] matches the owner's message; the
//! model-callable [`tool::ArrivalTimeTool`] (`arrival_time`) runs the same
//! calculation on the model's arguments. The engine gives the model no
//! computed value: [`render::slot_block`] and the tool give it slots only, and
//! [`turn::TurnTime`] holds the turn's one result. A timing-only ask is
//! answered by [`render::timing_only`] with no model call; a mixed reply goes
//! through [`gate::settle`] and [`gate::final_pass`], and a write tool's
//! arguments through [`args_guard`]. A date-free question uses a single local
//! clock; dates, zones or a missing am/pm give a typed [`TimeError`] or an
//! "unclear" fact, never a guess.
//! Test: `super::tests::time_math` and `super::tests::time_math_gate`.

use chrono::{Duration, NaiveDateTime, NaiveTime, TimeZone};
use chrono_tz::Tz;
use regex::Regex;
use std::sync::LazyLock;

use super::config::AskKind;
use super::owner_turns::{self, AskOrigin};

// #14017: the tool arguments of an arrival turn, checked before dispatch.
pub(crate) mod args_guard;
// #14017: withhold every time the calculation did not produce, then fill the slots.
pub(crate) mod gate;
// #14017: the timing-only reply and the prompt's slot block.
pub(crate) mod render;
// #13994: the model-callable form of [`arrival`]; #14017: it answers in slots.
pub(crate) mod tool;
// #14017: the one time result of a turn, from the owner's text and the tool calls.
pub(crate) mod turn;

pub(crate) use turn::TurnTime;

/// Why the arrival calculation refused its input. The text reaches the model
/// as a tool error, or the owner through an "unclear" fact.
/// Test: `super::tests::time_math::malformed_or_ambiguous_tool_input_is_a_typed_error`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum TimeError {
    /// A time that does not parse as `HH:MM` or `h:MM am/pm`.
    #[error("`{0}` is not a clock time; give HH:MM (24-hour) or h:MM am/pm")]
    BadClock(String),
    /// One time carries am/pm and the other does not.
    #[error("one time has am/pm and the other does not; give both times the same way")]
    MixedClock,
    /// Two 12-hour times without am/pm on different days.
    #[error("a time without am or pm cannot be placed on another day; add am or pm")]
    NoMeridian,
    /// A travel duration outside 0 to 1439 minutes.
    #[error("travel_minutes must be a whole number from 0 to 1439, got {0}")]
    Travel(i64),
    /// A day hint outside 0 to 7, or an appointment day before the leave day.
    #[error(
        "leave_day and appointment_day must be 0 to 7, and the appointment day cannot come \
         before the leave day"
    )]
    Days,
    /// The appointment clock time is before the leave time on the same day.
    #[error(
        "the appointment is earlier than the leave time on the same day; give appointment_day 1 \
         if it is the next day, or correct the times"
    )]
    Before,
}

/// How the owner wrote the times; the ETA is printed the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    /// `14:05`.
    H24,
    /// `2:05` on both ends, no am/pm.
    Short,
    /// `2:05 pm`.
    Meridian,
}

impl Style {
    /// The `chrono` format that prints a time in this style.
    fn format(self) -> &'static str {
        match self {
            Self::H24 => "%H:%M",
            Self::Short => "%-I:%M",
            Self::Meridian => "%-I:%M %P",
        }
    }
}

/// Whether `t` ends in am or pm.
fn meridian(t: &str) -> bool {
    let t = t.trim().to_lowercase();
    t.ends_with("am") || t.ends_with("pm")
}

/// The [`Style`] two times share, or [`TimeError::MixedClock`].
fn style_of(a: &str, b: &str) -> Result<Style, TimeError> {
    match (meridian(a), meridian(b)) {
        (true, true) => Ok(Style::Meridian),
        (false, false) if a.trim().find(':') == Some(1) && b.trim().find(':') == Some(1) => {
            Ok(Style::Short)
        }
        (false, false) => Ok(Style::H24),
        _ => Err(TimeError::MixedClock),
    }
}

/// `s` as a clock time: `HH:MM`, or `h:MM am/pm` in any case and spacing.
fn clock(s: &str) -> Option<NaiveTime> {
    let s = s.replace(' ', "").to_lowercase();
    let fmt = if s.ends_with("am") || s.ends_with("pm") {
        "%I:%M%P"
    } else {
        "%H:%M"
    };
    NaiveTime::parse_from_str(&s, fmt).ok()
}

/// One arrival result: the ETA as the owner wrote the times, the signed
/// margin (negative is late), and the two clock times it was computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Arrival {
    /// The arrival time, with ` the next day` when it crosses midnight.
    pub(crate) eta: String,
    /// Appointment minus arrival, in minutes.
    pub(crate) margin: i64,
    /// #14017: the leave time as given, trimmed; the `{{LEAVE}}` slot.
    pub(crate) leave: String,
    /// #14017: the appointment time as given, trimmed; the `{{APPOINTMENT}}` slot.
    pub(crate) appointment: String,
}

impl Arrival {
    /// `late`, `on_time` or `early`, from the margin's sign.
    pub(crate) fn verdict(&self) -> &'static str {
        match self.margin.cmp(&0) {
            std::cmp::Ordering::Less => "late",
            std::cmp::Ordering::Equal => "on_time",
            std::cmp::Ordering::Greater => "early",
        }
    }

    /// The margin in words: `5 minutes late`, `6 minutes to spare` or
    /// `exactly on time`.
    pub(crate) fn margin_text(&self) -> String {
        let n = self.margin.unsigned_abs();
        let units = if n == 1 { "minute" } else { "minutes" };
        match self.margin.cmp(&0) {
            std::cmp::Ordering::Less => format!("{n} {units} late"),
            std::cmp::Ordering::Greater => format!("{n} {units} to spare"),
            std::cmp::Ordering::Equal => "exactly on time".to_owned(),
        }
    }
}

/// The arrival for leaving at `leave` on day `leave_day`, travelling
/// `travel` minutes, to an appointment at `appointment` on `appointment_day`.
///
/// Why: #13994 — one calculation for the owner's text and the tool, so the
/// verdict, the margin and any draft ETA come from one signed number.
/// What: parses both times ([`clock`]); requires the same am/pm form, travel
/// in 0..1440 and day hints in 0..=7 with the appointment day not first. The
/// margin is the clock gap plus whole days between the day hints, minus the
/// travel; days are counted from the hints only, so two times on the same
/// later day add nothing. A same-day appointment before the leave time, or a
/// day change with no am/pm, is an error. The ETA keeps the input style.
/// Test: `super::tests::time_math::both_times_tomorrow_add_no_day`,
/// `super::tests::time_math::a_midnight_crossing_counts_one_day`,
/// `super::tests::time_math::twelve_hour_input_gives_twelve_hour_output`,
/// `super::tests::time_math::malformed_or_ambiguous_tool_input_is_a_typed_error`.
pub(crate) fn arrival(
    leave: &str,
    travel: i64,
    appointment: &str,
    leave_day: i64,
    appointment_day: i64,
) -> Result<Arrival, TimeError> {
    let bad = |s: &str| TimeError::BadClock(s.trim().chars().take(40).collect());
    let start = clock(leave).ok_or_else(|| bad(leave))?;
    let due = clock(appointment).ok_or_else(|| bad(appointment))?;
    let style = style_of(leave, appointment)?;
    if !(0..1440).contains(&travel) {
        return Err(TimeError::Travel(travel));
    }
    if !(0..=7).contains(&leave_day)
        || !(0..=7).contains(&appointment_day)
        || appointment_day < leave_day
    {
        return Err(TimeError::Days);
    }
    // #13994: whole days between the hints, never a day per "tomorrow".
    let days = appointment_day - leave_day;
    if days > 0 && style == Style::Short {
        return Err(TimeError::NoMeridian);
    }
    let travel = Duration::minutes(travel);
    let gap = due.signed_duration_since(start) + Duration::days(days);
    if gap < Duration::zero() {
        return Err(TimeError::Before);
    }
    let (at, offset) = start.overflowing_add_signed(travel);
    let next = if offset == 0 { "" } else { " the next day" };
    Ok(Arrival {
        eta: format!("{}{next}", at.format(style.format())),
        margin: (gap - travel).num_minutes(),
        leave: leave.trim().to_string(),
        appointment: appointment.trim().to_string(),
    })
}

/// What the matcher found in one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fact {
    /// An arrival question with every fact given.
    Arrival(Arrival),
    /// A plain clock shift or interval, as one result line.
    Value(String),
    /// A timing question whose facts are ambiguous or missing: why.
    Unclear(String),
}

/// An action word: a question holding one is not a pure timing question.
static ACTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(send|book|cancel|move|schedule|reschedule|delete|create|remind|call|email|post|save|look up|check my|search|translate|rewrite|summarize|proofread|update|forward|invite|accept|decline|notify|remember|forget|archive|pay)\b")
        .expect("the action pattern compiles")
});

/// A request word in lower-case owner text: a sentence holding one asks for
/// something beyond the timing facts.
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(what|who|where|why|which|please|can you|could you|would you|draft|text|tell|send|email|message|remind|know|weather|also|book|call|schedule|reply|add|note|correction)\b",
    )
    .expect("the request pattern compiles")
});

/// #14017 (A3): a word that corrects a time inside a quoted draft.
static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:but|now|confirmed|actually|instead)\b")
        .expect("the correction pattern compiles")
});

/// The reason given when an arrival question's facts do not settle.
const CLARIFY: &str = "the departure or arrival time, travel duration or appointment time is \
                       missing or ambiguous; dates and time zones are needed if they differ";

/// Resolve both local instants separately. An ambiguous or skipped wall
/// time at a DST transition cannot safely be resolved by guessing an offset.
fn zoned_interval(q: &str) -> Option<Fact> {
    static INTERVAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)^(?:how long|how many minutes) (?:from|between) ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}) ([a-z_/-]+) (?:and|to|until) ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}) ([a-z_/-]+)[?.]?$"
    ).expect("the zoned interval pattern compiles")
    });
    let c = INTERVAL.captures(q)?;
    let instant = |time: &str, zone: &str| {
        let wall = NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M").ok()?;
        zone.parse::<Tz>().ok()?.from_local_datetime(&wall).single()
    };
    let (Some(start), Some(end)) = (instant(&c[1], &c[2]), instant(&c[3], &c[4])) else {
        return Some(Fact::Unclear(
            "a date or time zone does not resolve, or a clock change makes a time ambiguous; \
             both times are needed in UTC"
                .into(),
        ));
    };
    let gap = end.signed_duration_since(start).num_minutes();
    if gap < 0 {
        return Some(Fact::Unclear("the end is before the start".into()));
    }
    Some(Fact::Value(format!(
        "{gap} minute{}",
        if gap == 1 { "" } else { "s" }
    )))
}

/// Pure clock arithmetic, matched against the whole message only.
fn arithmetic(q: &str) -> Option<Fact> {
    static SHIFT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:what(?:'s| is| time is)|calculate) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?) (plus|minus|[+-]) ([0-9]{1,4}) (hours?|minutes?|mins?)[?.]?$"
    ).expect("the clock shift pattern compiles")
    });
    static OFFSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:what(?:'s| is| time is)|calculate) ([0-9]{1,4}) (hours?|minutes?|mins?) (after|before) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?)[?.]?$"
    ).expect("the clock offset pattern compiles")
    });
    static ELAPSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:how long|how many minutes|how much time|what is the difference) (?:from|between) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?) (?:to|and|until) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?)( tomorrow| the next day)?[?.]?$"
    ).expect("the elapsed interval pattern compiles")
    });
    if let Some(c) = ELAPSED.captures(q) {
        let start = clock(&c[1])?;
        let end = clock(&c[2])?;
        let gap = end.signed_duration_since(start).num_minutes()
            + if c.get(3).is_some() { 1440 } else { 0 };
        if gap < 0 || meridian(&c[1]) != meridian(&c[2]) {
            return Some(Fact::Unclear(
                "the day and am or pm of each time are needed".into(),
            ));
        }
        return Some(Fact::Value(format!(
            "{gap} minute{}",
            if gap == 1 { "" } else { "s" }
        )));
    }
    let (time, n, unit, sign) = if let Some(c) = SHIFT.captures(q) {
        (
            c[1].to_string(),
            c[3].to_string(),
            c[4].to_string(),
            c[2].to_string(),
        )
    } else {
        let c = OFFSET.captures(q)?;
        (
            c[4].to_string(),
            c[1].to_string(),
            c[2].to_string(),
            c[3].to_string(),
        )
    };
    let delta = n.parse::<i64>().ok()?
        * if unit.starts_with('h') { 60 } else { 1 }
        * if matches!(sign.as_str(), "minus" | "-" | "before") {
            -1
        } else {
            1
        };
    let (at, offset) = clock(&time)?.overflowing_add_signed(Duration::minutes(delta));
    let suffix = match offset / 86400 {
        0 => String::new(),
        1 => " the next day".into(),
        -1 => " the previous day".into(),
        d => format!(" ({d:+} days)"),
    };
    // #13994: a 12-hour input gets a 12-hour result.
    let style = if meridian(&time) {
        Style::Meridian
    } else {
        Style::H24
    };
    Some(Fact::Value(format!(
        "{}{suffix}",
        at.format(style.format())
    )))
}

/// The text of the sentence holding `m`: from the last `.`, `?` or `!`
/// before it to the next one after it.
fn sentence_bounds(q: &str, m: &regex::Match<'_>) -> (usize, usize) {
    let start = q[..m.start()].rfind(['.', '?', '!']).map_or(0, |i| i + 1);
    let end = q[m.end()..]
        .find(['.', '?', '!'])
        .map_or(q.len(), |i| m.end() + i);
    (start, end)
}

/// The arrival fact in one lower-cased message, or `None` when it is not a
/// standalone arrival question. Never reads a request to act as a question.
fn arrival_fact(q: &str) -> Option<Fact> {
    static INTENT: LazyLock<Regex> = LazyLock::new(|| {
        // #13994: "am I going to be late", "running late" and the like match too.
        Regex::new(r"\b(make it|on time|how (early|late)|buffer|margin|time to spare|time to get there|be late|running late|can i get there)\b")
            .expect("the intent pattern compiles")
    });
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[0-9]{1,2}:[0-9]{2}(?: *(?:am|pm))?\b").expect("the time pattern compiles")
    });
    static MINS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b([0-9]{1,4})[ -]*(?:minutes?|mins?)\b")
            .expect("the minutes pattern compiles")
    });
    static COMPLEX: LazyLock<Regex> = LazyLock::new(|| {
        // #13994: a bare "or", a weekday or a price no longer counts; an
        // "or" between two figures, or a date, still does.
        Regex::new(r"\b(seconds?|yesterday|next week|utc|gmt|[ecmp][ds]?t|bst|ist|cet|cest|pst|jst|zones|eastern|pacific|central|mountain|dst|daylight|between|approximately|unless)\b|[0-9](?: ?(?:minutes?|mins?|hours?|hrs?|am|pm))? or [0-9]|[0-9][./-][0-9]|[0-9]:[0-9][0-9]:[0-9]")
            .expect("the complex-input pattern compiles")
    });
    static PRICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[$€£][0-9][0-9,]*(?:\.[0-9]+)?").expect("the price pattern compiles")
    });
    static WEEKDAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b")
            .expect("the weekday pattern compiles")
    });
    static HOURS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b([0-9]{1,2})[ -]*(?:hours?|hrs?)\b").expect("the hours pattern compiles")
    });
    static TRIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(walk|walking|trip|travel|ride|drive|commute|away|transfer|arrive|arrives|arrival|leave|depart|ends|finishes|journey|train|shuttle)\b")
            .expect("the trip pattern compiles")
    });
    static TOMORROW_NEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\s,]*tomorrow\b").expect("the leave-day suffix pattern compiles")
    });
    let unsent = q
        .replace("don't send", "")
        .replace("do not send", "")
        .replace("published schedule", "");
    if !INTENT.is_match(q) || !TRIP.is_match(q) || ACTION.is_match(&unsent) {
        return None;
    }
    let times: Vec<_> = TIME.find_iter(q).collect();
    if times.len() < 2 {
        return None;
    }
    let clarify = || Some(Fact::Unclear(CLARIFY.to_string()));
    let duration: Vec<_> = MINS.captures_iter(q).collect();
    let hours: Vec<_> = HOURS.captures_iter(q).collect();
    // #13994: a price is not a date or a decimal duration.
    let plain = PRICE.replace_all(q, "");
    let mut weekdays: Vec<&str> = WEEKDAY.find_iter(q).map(|m| m.as_str()).collect();
    weekdays.dedup();
    if COMPLEX.is_match(&plain)
        || weekdays.len() > 1
        || duration.len() > 1
        || hours.len() > 1
        || (duration.is_empty() && hours.is_empty())
    {
        return clarify();
    }
    let value = |parts: &[regex::Captures<'_>]| {
        parts
            .first()
            .map_or(0, |c| c[1].parse::<i64>().unwrap_or(-1))
    };
    let minutes = value(&hours) * 60 + value(&duration);
    let (a, b) = match times.as_slice() {
        [a, b] => (*a, *b),
        [a, old, b] if q[a.end()..old.start()].contains("instead of") => (*a, *b),
        [old, a, b]
            if ["confirmed", "corrected", "now", "but the confirmed"]
                .iter()
                .any(|w| q[old.end()..a.start()].contains(w)) =>
        {
            (*a, *b)
        }
        _ => return clarify(),
    };
    // #13994: each day is read from its own time's sentence, so a leave time
    // and an appointment both tomorrow add no day.
    let (a_from, _) = sentence_bounds(q, &a);
    let (b_from, b_to) = sentence_bounds(q, &b);
    // #13994: the leave day is "tomorrow" before the leave clock in its
    // sentence, or right after it ("I leave at 10:53 tomorrow"); a later
    // "tomorrow" in the same sentence is the appointment's, never the leave's.
    let leave_day = i64::from(
        q[a_from..a.start()].contains("tomorrow") || TOMORROW_NEXT.is_match(&q[a.end()..]),
    );
    // #14017: a day word between the two clocks of one sentence, past the
    // leave clock's own suffix, is not placed (#14026); it clarifies.
    let between = &q[a.end()..b.start()];
    let past_suffix = TOMORROW_NEXT
        .find(between)
        .map_or(between, |m| &between[m.end()..]);
    if a_from == b_from && (past_suffix.contains("tomorrow") || past_suffix.contains("next day")) {
        return clarify();
    }
    let due_text = &q[a.end().max(b_from)..b_to];
    let appointment_day = if due_text.contains("next day") {
        leave_day + 1
    } else if due_text.contains("tomorrow") {
        1
    } else {
        leave_day
    };
    match arrival(a.as_str(), minutes, b.as_str(), leave_day, appointment_day) {
        Ok(result) => Some(Fact::Arrival(result)),
        Err(_) => clarify(),
    }
}

/// The [`Fact`] in `question`, if it asks a supported timing question.
/// #14017: a quoted earlier draft that asks for nothing is left out, so its
/// clock never displaces the stated facts; one that corrects a time or holds
/// two clocks (A3) makes the facts unclear.
/// Test: `super::tests::time_math::clock_shifts_and_intervals`,
/// `super::tests::time_math::a_quoted_draft_with_a_correction_is_unclear`.
pub(crate) fn facts(question: &str) -> Option<Fact> {
    if question.len() > 2048 || !question.contains(':') {
        return None;
    }
    let q = question.to_lowercase().replace('’', "'");
    let mut stated = String::with_capacity(q.len());
    for span in sentence_spans(&q) {
        if !is_quoted_draft(span) {
            stated.push_str(span);
        } else if CORRECTION.is_match(span) || turn::clock_spans(span).len() > 1 {
            return Some(Fact::Unclear(CLARIFY.to_string()));
        }
    }
    whole_message_fact(question).or_else(|| arrival_fact(&stated))
}

/// A sentence quoting an earlier draft or message: "my earlier text said ETA 11:12".
static QUOTED_DRAFT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:earlier|previous|last|old|first|original)\s+(text|draft|message|note|email|reply)\b[^.?!]*\b(?:said|says|read|reads|had|gave)\b",
    )
    .expect("the quoted draft pattern compiles")
});

/// Whether lower-case `sentence` quotes an earlier draft or message and asks
/// for nothing else. #14017: such a sentence is neither a fact nor a
/// request, so the matcher and the timing-only check skip it; one with an
/// action or a request word (A1) is kept.
/// Test: `super::tests::time_math::an_old_quoted_draft_clock_does_not_displace_the_facts`,
/// `super::tests::time_math::a_quoted_draft_sentence_with_a_request_is_mixed`.
pub(crate) fn is_quoted_draft(sentence: &str) -> bool {
    // #14017 (N2): blank only the quoted noun; the greedy match can span a request.
    let Some(noun) = QUOTED_DRAFT.captures(sentence).and_then(|c| c.get(1)) else {
        return false;
    };
    let rest = [&sentence[..noun.start()], " ", &sentence[noun.end()..]].concat();
    !ACTION.is_match(&rest) && !REQUEST.is_match(&rest)
}

/// The [`Fact`] of a question that is nothing but a clock shift, an interval
/// or a zoned interval: each pattern is anchored at both ends of the message.
/// #14017: such a match is a timing-only ask by construction.
/// Test: `super::tests::time_math::a_value_question_renders_the_computed_value`.
pub(crate) fn whole_message_fact(question: &str) -> Option<Fact> {
    if question.len() > 2048 || !question.contains(':') {
        return None;
    }
    if let Some(fact) = zoned_interval(question.trim()) {
        return Some(fact);
    }
    let q = question.to_lowercase().replace('’', "'");
    arithmetic(q.trim())
}

/// The owner's own words of an everyday ask that is not an event or plan
/// turn ([`owner_turns::owner_part`]); `None` for every other turn.
/// #14017: event and plan turns are out of scope (ruling 8).
pub(crate) fn owner_text(kind: AskKind, origin: Option<AskOrigin>, question: &str) -> Option<&str> {
    if kind != AskKind::Ask || matches!(origin, Some(AskOrigin::Event | AskOrigin::Plan)) {
        return None;
    }
    Some(owner_turns::owner_part(question))
}

/// The one [`Fact`] a turn computes from the owner's text: [`facts`] over
/// [`owner_text`]. #14017: shared by the slot block, the timing-only reply
/// and [`TurnTime`], so every step reads the same result.
/// Test: `super::tests::time_math::only_an_everyday_owner_ask_is_computed`.
pub(crate) fn turn_fact(kind: AskKind, origin: Option<AskOrigin>, question: &str) -> Option<Fact> {
    owner_text(kind, origin, question).and_then(facts)
}

/// The text of each sentence of `text`, split after `.`, `?` or `!` that is
/// followed by white space or the end, so `11.17` and `$4.50` stay whole.
/// #14017: the timing-only check and the gate split sentences the same way.
pub(crate) fn sentence_spans(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next_blank = chars.peek().is_none_or(|(_, n)| n.is_whitespace());
        if matches!(c, '.' | '?' | '!') && next_blank {
            let mut end = i + c.len_utf8();
            while let Some(&(j, n)) = chars.peek() {
                if !n.is_whitespace() {
                    break;
                }
                end = j + n.len_utf8();
                chars.next();
            }
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}
