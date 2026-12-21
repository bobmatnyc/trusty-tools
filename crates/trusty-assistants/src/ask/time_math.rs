//! Deterministic clock arithmetic for arrival, lateness and interval
//! questions (#13994, parent #12453).
//!
//! Why: a model's own clock arithmetic is not deterministic, so the verdict,
//! the margin and a draft ETA could disagree (#13994 criteria 1 and 2).
//! What: [`arrival`] is the one arrival calculation: one signed margin drives
//! the verdict and the ETA. The model reaches it two ways, and the model
//! always writes the reply: [`fact_block_for`] matches the owner's message
//! and returns a fact block for the system prompt, and [`tool::ArrivalTimeTool`]
//! (`arrival_time`) lets the model call it with its own arguments.
//! [`reply_check::checked`] then corrects a reply that contradicts the fact
//! block's arrival, margin or verdict before it is shown or logged. A
//! date-free question uses a single local clock; dates, zones or a missing
//! am/pm give a typed [`TimeError`] or an "unclear" fact, never a guess.
//! Test: `super::tests::time_math` — the whole module.

use chrono::{Duration, NaiveDateTime, NaiveTime, TimeZone};
use chrono_tz::Tz;
use regex::Regex;
use std::sync::LazyLock;

use super::config::AskKind;
use super::owner_turns::{self, AskOrigin};

// #13994: the model-callable form of [`arrival`].
pub(crate) mod tool;
// #13994 criterion 2: the reply is checked against the computed facts.
pub(crate) mod reply_check;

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

/// One arrival result: the ETA as the owner wrote the times, and the signed
/// margin (negative is late).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Arrival {
    /// The arrival time, with ` the next day` when it crosses midnight.
    pub(crate) eta: String,
    /// Appointment minus arrival, in minutes.
    pub(crate) margin: i64,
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
/// Why: #13994 — one calculation for the fact block and the tool, so the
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
    static ACTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(send|book|cancel|move|schedule|reschedule|delete|create|remind|call|email|post|save|look up|check my|search|translate|rewrite|summarize|proofread|update|forward|invite|accept|decline|notify|remember|forget|archive|pay)\b")
            .expect("the action pattern compiles")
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
/// Test: `super::tests::time_math::clock_shifts_and_intervals`.
pub(crate) fn facts(question: &str) -> Option<Fact> {
    if question.len() > 2048 || !question.contains(':') {
        return None;
    }
    if let Some(fact) = zoned_interval(question.trim()) {
        return Some(fact);
    }
    let q = question.to_lowercase().replace('’', "'");
    arithmetic(q.trim()).or_else(|| arrival_fact(&q))
}

/// The heading the fact block opens with.
pub(crate) const FACTS_HEADING: &str = "## Computed time facts";

/// `fact` as the system-prompt block the model must use.
fn render(fact: &Fact) -> String {
    let body = match fact {
        Fact::Arrival(a) => format!(
            "- arrival: {}\n- margin_minutes: {}\n- verdict: {} ({})\nUse these exact \
             figures for the verdict, the margin and any draft ETA; do not recompute them.",
            a.eta,
            a.margin,
            a.verdict(),
            a.margin_text()
        ),
        Fact::Value(v) => format!("- result: {v}\nUse this exact result; do not recompute it."),
        Fact::Unclear(why) => format!(
            "- not computed: {why}.\nAsk for the missing facts before giving any arrival time, \
             margin or verdict."
        ),
    };
    format!(
        "\n\n{FACTS_HEADING}\nThe engine computed these from the owner's message.\n{body}\n\
         Handle every other request in the message as usual."
    )
}

/// The fact block for one ask, or an empty string.
///
/// Why: #13994 criterion 2 — when the engine can compute the timing, the
/// model gets the result and still writes the whole reply, so another
/// request in the same message ("text the host", "what's the weather?") is
/// answered too. The old path replaced the reply and dropped them.
/// What: for an everyday ask ([`AskKind::Ask`]) that is not an event or plan
/// turn, [`facts`] over the owner's part of `question`
/// ([`owner_turns::owner_part`]), rendered under [`FACTS_HEADING`] with a
/// leading blank line; empty otherwise. Writes nothing and calls nothing.
/// Test: `super::tests::time_math::both_roles_get_the_same_facts_and_write_the_reply`,
/// `super::tests::time_math::a_time_question_and_a_text_request_keep_both`,
/// `super::tests::time_math::am_i_going_to_be_late_gets_the_fact_block`.
pub(crate) fn fact_block_for(kind: AskKind, origin: Option<AskOrigin>, question: &str) -> String {
    turn_fact(kind, origin, question)
        .map(|fact| render(&fact))
        .unwrap_or_default()
}

/// The one [`Fact`] a turn computes: [`facts`] over the owner's part of
/// `question`, for an everyday ask that is not an event or plan turn.
/// #13994: shared by the fact block and [`reply_check::checked`], so the
/// reply is checked against exactly the facts the model was given.
fn turn_fact(kind: AskKind, origin: Option<AskOrigin>, question: &str) -> Option<Fact> {
    if kind != AskKind::Ask || matches!(origin, Some(AskOrigin::Event | AskOrigin::Plan)) {
        return None;
    }
    facts(owner_turns::owner_part(question))
}
