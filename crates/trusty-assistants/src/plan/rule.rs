//! Plan rules and the next-run computation (#12835).
//!
//! Why: a plan runs on local wall-clock time in a named zone, but the store
//! and the runner compare UTC instants. One pure function turns a rule, its
//! zone and an instant into the next run, so DST behaviour is tested once.
//! What: [`Rule`] is one of `once`, `every`, `hourly`, `daily`, `weekly`,
//! `monthly`. [`next_run`] returns the first slot strictly after an instant.
//! A local time inside a DST gap resolves to the first valid instant after
//! the gap; a local time inside a fall-back overlap resolves to its first
//! occurrence. A monthly day past the month's end clamps to its last day.
//! Test: `super::tests::rule_tests` — the whole module.

use std::str::FromStr;

use chrono::{
    DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc, Weekday,
};
use chrono::{LocalResult, TimeZone};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use super::PlanError;

/// The longest `--every` interval accepted: one year.
const MAX_EVERY_SECS: u64 = 366 * 24 * 3600;

/// When a plan runs. Wall-clock times are local to the plan's zone.
/// Test: `super::tests::rule_tests::every_rule_form_parses_and_round_trips`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rule {
    /// One run at a local date and time.
    Once {
        #[serde(with = "local_minute")]
        at: NaiveDateTime,
    },
    /// Every `secs` seconds, counted from the plan's creation.
    Every { secs: u64 },
    /// At minute :00 of every local hour.
    Hourly,
    /// Every local day at `at`.
    Daily {
        #[serde(with = "clock")]
        at: NaiveTime,
    },
    /// Every week on `weekday` at `at`.
    Weekly {
        #[serde(with = "weekday_name")]
        weekday: Weekday,
        #[serde(with = "clock")]
        at: NaiveTime,
    },
    /// Every month on `day` (1..=31, clamped to the month's last day) at `at`.
    Monthly {
        day: u32,
        #[serde(with = "clock")]
        at: NaiveTime,
    },
}

impl Rule {
    /// A one-line description for `ta plan list`, e.g. `daily at 09:00`.
    /// Test: `super::tests::rule_tests::every_rule_form_parses_and_round_trips`.
    pub fn cadence(&self) -> String {
        let hm = |t: &NaiveTime| t.format("%H:%M").to_string();
        match self {
            Self::Once { at } => format!("once at {}", at.format("%Y-%m-%d %H:%M")),
            Self::Every { secs } if secs % 3600 == 0 => format!("every {}h", secs / 3600),
            Self::Every { secs } => format!("every {}m", secs / 60),
            Self::Hourly => "hourly at :00".to_string(),
            Self::Daily { at } => format!("daily at {}", hm(at)),
            Self::Weekly { weekday, at } => {
                format!("weekly on {} at {}", weekday_long(*weekday), hm(at))
            }
            Self::Monthly { day, at } => format!("monthly on day {day} at {}", hm(at)),
        }
    }
}

/// A rule bound to its zone and its anchor (the creation instant).
/// Test: `super::tests::rule_tests` — the whole module.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    pub rule: Rule,
    pub tz: Tz,
    /// `every` counts from here; the other rules ignore it.
    pub anchor: DateTime<Utc>,
}

/// The first run of `schedule` strictly after `after`, or `None` when there
/// is none (a `once` rule already past).
///
/// Why: the store keeps the next run as a UTC instant; this is the one place
/// it is computed.
/// What: `once` resolves its local time. `every` is `anchor + k * secs`.
/// The wall-clock rules walk candidate local dates (hours for `hourly`)
/// from the day before `after`'s local date and return the first resolved
/// instant after `after`. Ambiguous local times use the first occurrence,
/// so a fall-back day still has one slot.
/// Test: `super::tests::rule_tests::a_daily_plan_has_one_slot_per_local_day_across_dst`,
/// `super::tests::rule_tests::monthly_day_31_clamps_to_the_last_day`,
/// `super::tests::rule_tests::every_counts_from_the_anchor`,
/// `super::tests::rule_tests::a_gap_time_runs_at_the_end_of_the_gap`.
pub fn next_run(schedule: &Schedule, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let tz = schedule.tz;
    let local = after.with_timezone(&tz).naive_local();
    let first_after = |candidates: &mut dyn Iterator<Item = NaiveDateTime>| {
        candidates
            .filter_map(|naive| resolve_local(tz, naive))
            .find(|t| *t > after)
    };
    match &schedule.rule {
        Rule::Once { at } => resolve_local(tz, *at).filter(|t| *t > after),
        Rule::Every { secs } => {
            let step = i64::try_from(*secs).ok().filter(|s| *s > 0)?;
            let anchor = schedule.anchor;
            if after < anchor {
                return Some(anchor);
            }
            let k = (after - anchor).num_seconds() / step + 1;
            anchor.checked_add_signed(Duration::seconds(k.checked_mul(step)?))
        }
        Rule::Hourly => {
            let hour = local.date().and_hms_opt(local.hour(), 0, 0)?;
            first_after(&mut (-1..=48).filter_map(|h| hour.checked_add_signed(Duration::hours(h))))
        }
        Rule::Daily { at } => {
            first_after(&mut local_days(local.date(), 3).map(|d| d.and_time(*at)))
        }
        Rule::Weekly { weekday, at } => first_after(
            &mut local_days(local.date(), 9)
                .filter(|d| d.weekday() == *weekday)
                .map(|d| d.and_time(*at)),
        ),
        Rule::Monthly { day, at } => {
            let month0 = local.year() * 12 + i32::try_from(local.month0()).ok()?;
            first_after(&mut (-1..=14).filter_map(|i| {
                let index = month0 + i;
                let month = u32::try_from(index.rem_euclid(12)).ok()? + 1;
                clamped_day(index.div_euclid(12), month, *day).map(|d| d.and_time(*at))
            }))
        }
    }
}

/// The local dates from the day before `start` to `days` days after it.
fn local_days(start: NaiveDate, days: i64) -> impl Iterator<Item = NaiveDate> {
    (-1..=days).filter_map(move |i| start.checked_add_signed(Duration::days(i)))
}

/// `day` of `year`-`month`, or the month's last day when `day` is past it.
fn clamped_day(year: i32, month: u32, day: u32) -> Option<NaiveDate> {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let last = NaiveDate::from_ymd_opt(next_year, next_month, 1)?
        .pred_opt()?
        .day();
    NaiveDate::from_ymd_opt(year, month, day.min(last))
}

/// The UTC instant of local time `naive` in `tz`.
///
/// What: a unique time maps directly; an ambiguous one takes the earlier
/// instant; a time inside a gap takes the first valid minute after it
/// (searched minute by minute, at most two days, so `None` is unreachable
/// for real zones).
/// Test: `super::tests::rule_tests::a_gap_time_runs_at_the_end_of_the_gap`.
pub fn resolve_local(tz: Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    let mut probe = naive;
    for _ in 0..=2 * 24 * 60 {
        match tz.from_local_datetime(&probe) {
            LocalResult::Single(t) => return Some(t.with_timezone(&Utc)),
            LocalResult::Ambiguous(a, b) => {
                return Some(a.with_timezone(&Utc).min(b.with_timezone(&Utc)));
            }
            LocalResult::None => probe = probe.checked_add_signed(Duration::minutes(1))?,
        }
    }
    None
}

/// Parse an IANA zone name.
/// Test: `super::tests::rule_tests::an_unknown_zone_is_refused`.
pub fn parse_zone(name: &str) -> Result<Tz, PlanError> {
    Tz::from_str(name.trim()).map_err(|_| PlanError::InvalidZone(name.to_string()))
}

/// The plan's zone: `--tz` first, else the user profile's `timezone`.
///
/// Why: Architect ruling 2026-12-06 — a schedule with no zone is refused,
/// never guessed from the host.
/// What: a given `--tz` must parse; a blank profile zone counts as unset.
/// Test: `super::tests::rule_tests::a_schedule_without_a_zone_is_refused`.
pub fn resolve_zone(flag: Option<&str>, profile: Option<&str>) -> Result<Tz, PlanError> {
    match (flag, profile.filter(|p| !p.trim().is_empty())) {
        (Some(name), _) | (None, Some(name)) => parse_zone(name),
        (None, None) => Err(PlanError::NoZone),
    }
}

/// `--every <N><m|h>`: the interval in seconds, 1 minute to 1 year.
/// Test: `super::tests::rule_tests::every_rule_form_parses_and_round_trips`,
/// `super::tests::rule_tests::invalid_rules_are_refused`.
pub fn parse_every(text: &str) -> Result<u64, PlanError> {
    let bad = || {
        PlanError::InvalidRule(format!(
            "`--every {text}`: give <N>m or <N>h, from 1 minute to one year"
        ))
    };
    let (digits, unit) = match (text.strip_suffix('m'), text.strip_suffix('h')) {
        (Some(d), _) => (d, 60),
        (_, Some(d)) => (d, 3600),
        _ => return Err(bad()),
    };
    let n = all_digits(digits).ok_or_else(bad)?;
    n.checked_mul(unit)
        .filter(|secs| (60..=MAX_EVERY_SECS).contains(secs))
        .ok_or_else(bad)
}

/// `HH:MM`, 00:00 to 23:59 (`H:MM` accepted).
/// Test: `super::tests::rule_tests::invalid_rules_are_refused`.
pub fn parse_clock(text: &str) -> Result<NaiveTime, PlanError> {
    let bad = || PlanError::InvalidRule(format!("time `{text}`: give HH:MM, 00:00 to 23:59"));
    let (h, m) = text.split_once(':').ok_or_else(bad)?;
    if !(1..=2).contains(&h.len()) || m.len() != 2 {
        return Err(bad());
    }
    let hour = u32::try_from(all_digits(h).ok_or_else(bad)?).map_err(|_| bad())?;
    let minute = u32::try_from(all_digits(m).ok_or_else(bad)?).map_err(|_| bad())?;
    NaiveTime::from_hms_opt(hour, minute, 0).ok_or_else(bad)
}

/// `mon`..`sun` or the full name, any case.
/// Test: `super::tests::rule_tests::every_rule_form_parses_and_round_trips`.
pub fn parse_weekday(text: &str) -> Result<Weekday, PlanError> {
    let lower = text.trim().to_ascii_lowercase();
    [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ]
    .into_iter()
    .find(|d| lower == weekday_long(*d) || lower == weekday_long(*d)[..3])
    .ok_or_else(|| {
        PlanError::InvalidRule(format!("weekday `{text}`: give mon..sun or a full name"))
    })
}

/// A monthly day, 1..=31; a day past a month's end runs on its last day.
/// Test: `super::tests::rule_tests::invalid_rules_are_refused`.
pub fn parse_month_day(text: &str) -> Result<u32, PlanError> {
    all_digits(text)
        .and_then(|d| u32::try_from(d).ok())
        .filter(|d| (1..=31).contains(d))
        .ok_or_else(|| PlanError::InvalidRule(format!("day `{text}`: give a day from 1 to 31")))
}

/// `--once YYYY-MM-DDTHH:MM`, a local time.
/// Test: `super::tests::rule_tests::every_rule_form_parses_and_round_trips`.
pub fn parse_once(text: &str) -> Result<NaiveDateTime, PlanError> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M").map_err(|e| {
        PlanError::InvalidRule(format!("`--once {text}`: give YYYY-MM-DDTHH:MM ({e})"))
    })
}

/// `text` as a number when it is one or more ASCII digits and nothing else.
fn all_digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The full lowercase English name of `day`.
fn weekday_long(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}

/// Serde for a clock time as `HH:MM`.
mod clock {
    use chrono::NaiveTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &NaiveTime, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&t.format("%H:%M"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveTime, D::Error> {
        let text = String::deserialize(d)?;
        NaiveTime::parse_from_str(&text, "%H:%M").map_err(serde::de::Error::custom)
    }
}

/// Serde for a local date and time as `YYYY-MM-DDTHH:MM`.
mod local_minute {
    use chrono::NaiveDateTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &NaiveDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&t.format("%Y-%m-%dT%H:%M"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveDateTime, D::Error> {
        let text = String::deserialize(d)?;
        NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M").map_err(serde::de::Error::custom)
    }
}

/// Serde for a weekday as its full lowercase name.
mod weekday_name {
    use chrono::Weekday;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(day: &Weekday, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(super::weekday_long(*day))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Weekday, D::Error> {
        let text = String::deserialize(d)?;
        super::parse_weekday(&text).map_err(serde::de::Error::custom)
    }
}
