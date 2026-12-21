//! One signed margin controls both the verdict and the optional unsent draft.
//! A date-free question uses a single local clock. Ask about dates or
//! differing zones instead of treating offset changes as travel time.
use chrono::{Duration, NaiveDateTime, NaiveTime, TimeZone};
use chrono_tz::Tz;

#[derive(Debug)]
struct Arrival {
    eta: String,
    spare: i64,
}

impl Arrival {
    fn calculate(
        start: NaiveTime,
        due: NaiveTime,
        minutes: i64,
        next: bool,
        short: bool,
    ) -> Option<Self> {
        let travel = Duration::try_minutes(minutes)?;
        let (at, offset) = start.overflowing_add_signed(travel);
        let day = match offset {
            0 => "",
            86400 => " the next day",
            _ => return None,
        };
        let gap = due.signed_duration_since(start) + Duration::days(i64::from(next));
        let fmt = if short { "%-I:%M" } else { "%H:%M" };
        Some(Self {
            eta: format!("{}{day}", at.format(fmt)),
            spare: (gap - travel).num_minutes(),
        })
    }

    fn render(&self, draft: bool) -> String {
        let n = self.spare.unsigned_abs();
        let units = if n == 1 { "minute" } else { "minutes" };
        let verdict = match self.spare.cmp(&0) {
            std::cmp::Ordering::Less => format!("You’ll be {n} {units} late."),
            std::cmp::Ordering::Greater => format!("You’ll have {n} {units} to spare."),
            std::cmp::Ordering::Equal => "You’ll arrive exactly on time.".to_owned(),
        };
        let mut result = format!("{verdict} Your ETA is {}.", self.eta);
        if draft {
            result.push_str(&format!("\n\nDraft\nI expect to arrive at {}.", self.eta));
        }
        result
    }
}

use regex::Regex;
use std::sync::LazyLock;

fn clock(s: &str) -> Option<NaiveTime> {
    let s = s.replace(' ', "");
    let fmt = if s.ends_with("am") || s.ends_with("pm") {
        "%I:%M%P"
    } else {
        "%H:%M"
    };
    NaiveTime::parse_from_str(&s, fmt).ok()
}
const CLARIFY: &str = "What are the confirmed departure or arrival time, travel duration and appointment time? Please include dates and time zones if they differ.";

/// Resolve both local instants separately. An ambiguous or skipped wall
/// time at a DST transition cannot safely be resolved by guessing an offset.
fn zoned_interval(q: &str) -> Option<String> {
    static INTERVAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)^(?:how long|how many minutes) (?:from|between) ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}) ([a-z_/-]+) (?:and|to|until) ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}) ([a-z_/-]+)[?.]?$"
    ).unwrap()
    });
    let c = INTERVAL.captures(q)?;
    let instant = |time: &str, zone: &str| {
        let wall = NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M").ok()?;
        zone.parse::<Tz>().ok()?.from_local_datetime(&wall).single()
    };
    let (Some(start), Some(end)) = (instant(&c[1], &c[2]), instant(&c[3], &c[4])) else {
        return Some("Please confirm the dates and time zones. If a clock change makes a time ambiguous, give both times in UTC.".into());
    };
    let gap = end.signed_duration_since(start).num_minutes();
    if gap < 0 {
        return Some(
            "The end is before the start. Can you confirm the dates and time zones?".into(),
        );
    }
    Some(format!("{gap} minute{}.", if gap == 1 { "" } else { "s" }))
}

/// Pure clock arithmetic, with complete matching to avoid consuming other tasks.
fn arithmetic(q: &str) -> Option<String> {
    static SHIFT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:what(?:'s| is| time is)|calculate) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?) (plus|minus|[+-]) ([0-9]{1,4}) (hours?|minutes?|mins?)[?.]?$"
    ).unwrap()
    });
    static OFFSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:what(?:'s| is| time is)|calculate) ([0-9]{1,4}) (hours?|minutes?|mins?) (after|before) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?)[?.]?$"
    ).unwrap()
    });
    static ELAPSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:how long|how many minutes|how much time|what is the difference) (?:from|between) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?) (?:to|and|until) ([0-9]{1,2}:[0-9]{2}(?: ?[ap]m)?)( tomorrow| the next day)?[?.]?$"
    ).unwrap()
    });
    if let Some(c) = ELAPSED.captures(q) {
        let start = clock(&c[1])?;
        let end = clock(&c[2])?;
        let gap = end.signed_duration_since(start).num_minutes()
            + if c.get(3).is_some() { 1440 } else { 0 };
        if gap < 0 || c[1].ends_with('m') != c[2].ends_with('m') {
            return Some("Please confirm the day and AM or PM for each time.".into());
        }
        return Some(format!("{gap} minute{}.", if gap == 1 { "" } else { "s" }));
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
    Some(format!("{}{suffix}.", at.format("%H:%M")))
}

/// Only handle standalone timing questions. Never interpret a request to act
/// on a calendar, or to send a message, as a calculation.
pub(crate) fn answer(question: &str) -> Option<String> {
    static INTENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(make it|on time|how (early|late)|buffer|margin|time to spare|time to get there|will i be late|can i get there)\b").unwrap()
    });
    static TIME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b[0-9]{1,2}:[0-9]{2}(?: *(?:am|pm))?\b").unwrap());
    static MINS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([0-9]{1,4})[ -]*(?:minutes?|mins?)\b").unwrap());
    static ACTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(send|book|cancel|move|schedule|reschedule|delete|create|remind|call|email|post|save|look up|check my|search|translate|rewrite|summarize|proofread|update|forward|invite|accept|decline|notify|remember|forget|archive|pay)\b").unwrap()
    });
    static COMPLEX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(seconds?|yesterday|next week|utc|gmt|[ecmp][ds]?t|bst|ist|cet|cest|pst|jst|zones|eastern|pacific|central|mountain|dst|daylight|monday|tuesday|wednesday|thursday|friday|saturday|sunday|between|approximately|or|unless)\b|[0-9][./-][0-9]|[0-9]:[0-9][0-9]:[0-9]").unwrap()
    });
    static HOURS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([0-9]{1,2})[ -]*(?:hours?|hrs?)\b").unwrap());
    static TRIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(walk|walking|trip|travel|ride|drive|commute|away|transfer|arrive|arrives|arrival|leave|depart|ends|finishes|journey|train|shuttle)\b").unwrap()
    });
    if question.len() > 2048 || !question.contains(':') {
        return None;
    }
    if let Some(result) = zoned_interval(question.trim()) {
        return Some(result);
    }
    let q = question.to_lowercase().replace('’', "'");
    if let Some(value) = arithmetic(q.trim()) {
        return Some(value);
    }
    if !INTENT.is_match(&q)
        || !TRIP.is_match(&q)
        || ACTION.is_match(
            &q.replace("don't send", "")
                .replace("do not send", "")
                .replace("published schedule", ""),
        )
    {
        return None;
    }
    let times: Vec<_> = TIME.find_iter(&q).collect();
    if times.len() < 2 {
        return None;
    }
    let clarify = || Some(CLARIFY.to_string());
    let duration: Vec<_> = MINS.captures_iter(&q).collect();
    let hours: Vec<_> = HOURS.captures_iter(&q).collect();
    if COMPLEX.is_match(&q)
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
    if !(0..1440).contains(&minutes) {
        return clarify();
    }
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
    let (Some(start), Some(due)) = (clock(a.as_str()), clock(b.as_str())) else {
        return clarify();
    };
    let next = q[b.start()..].contains("tomorrow")
        || q[a.end()..].contains("next day")
        || q[a.end()..b.start()].contains("tomorrow at");
    if q.contains("tomorrow") && !next && !q[..a.start()].contains("tomorrow") {
        return clarify();
    }
    if q.contains("don't draft") || q.contains("do not draft") || q.contains("no draft") {
        return None;
    }
    let meridian = |t: &str| t.ends_with("am") || t.ends_with("pm");
    if meridian(a.as_str()) != meridian(b.as_str()) {
        return clarify();
    }
    let short =
        !meridian(a.as_str()) && a.as_str().find(':') == Some(1) && b.as_str().find(':') == Some(1);
    if next && short {
        return clarify();
    }
    if !next && due < start {
        return clarify();
    }
    let Some(result) = Arrival::calculate(start, due, minutes, next, short) else {
        return clarify();
    };
    Some(result.render(q.contains("draft") || q.contains("what would you text")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoned_times_use_elapsed_minutes_and_reject_gaps_and_folds() {
        let gap = |start: &str, end: &str| {
            answer(&format!(
                "How long from {start} America/New_York to {end} America/New_York?"
            ))
            .unwrap()
        };
        assert_eq!(gap("2026-03-08 01:30", "2026-03-08 03:30"), "60 minutes.");
        assert_eq!(gap("2026-11-01 00:30", "2026-11-01 02:30"), "180 minutes.");
        assert!(gap("2026-11-01 01:30", "2026-11-01 02:30").contains("confirm"));
        assert!(gap("2026-03-08 02:30", "2026-03-08 03:30").contains("confirm"));
        assert_eq!(answer("How long from 2026-06-01 12:00 America/New_York to 2026-06-01 10:00 America/Los_Angeles?").unwrap(),"60 minutes.");
    }
    #[test]
    fn clock_shifts_and_intervals() {
        for (q, result) in [
            ("What is 23:54 plus 11 minutes?", "00:05 the next day."),
            (
                "What time is 30 minutes before 00:10?",
                "23:40 the previous day.",
            ),
            (
                "How many minutes between 8:46 am and 9:05 am?",
                "19 minutes.",
            ),
            ("How long from 23:58 to 00:05 tomorrow?", "7 minutes."),
            ("What is 1:00 pm minus 1 hour?", "12:00."),
        ] {
            assert_eq!(answer(q).as_deref(), Some(result), "{q}");
        }
    }
    #[test]
    fn signed_margin_and_draft_agree_across_clock_boundaries() {
        for (start, travel, due, margin, eta) in [
            (
                "11:58 am",
                "4 minutes",
                "12:03 pm",
                "1 minute to spare",
                "12:02",
            ),
            (
                "10:30",
                "1 hour 31 minutes",
                "12:00",
                "1 minute late",
                "12:01",
            ),
            (
                "23:59",
                "1 minute",
                "00:00 tomorrow",
                "exactly on time",
                "00:00 the next day",
            ),
            ("09:00", "0 minutes", "09:01", "1 minute to spare", "09:00"),
        ] {
            let q = format!(
                "I leave at {start}. The trip takes {travel}. Will I make it by {due}? Draft my ETA."
            );
            let out = answer(&q).unwrap();
            assert!(out.contains(margin), "{q}: {out}");
            assert_eq!(out.matches(eta).count(), 2, "{q}: {out}");
        }
    }
    #[test]
    fn ambiguous_inputs_do_not_produce_a_verdict() {
        for facts in [
            "23:59 to 00:20",
            "12:80 to 13:30",
            "10:30 PT to 11:25 ET",
            "01:45 to 03:00 on DST change",
            "10:30 to 11:20 or 11:30",
            "10:30 to 11:30 with a 15 minute stop",
        ] {
            assert_eq!(
                answer(&format!("Will I make it? Walk 10 minutes, {facts}.")).as_deref(),
                Some(CLARIFY)
            );
        }
    }
    #[test]
    fn leave_other_work_alone() {
        for q in [
            "Is my train on time?",
            "Schedule a 10:30 train with 15 minutes buffer before 11:00.",
            "Will I make it? Walk from 12:00 for 30 minutes to 13:00. Send an email.",
            "Is the server buffer between 10:40 and 11:00 twenty minutes?",
        ] {
            assert!(answer(q).is_none());
        }
    }
}
