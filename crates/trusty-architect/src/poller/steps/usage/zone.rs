//! Named IANA zones: the part of Python's `zoneinfo` that `usage.py` uses.
//!
//! Why: `usage.py` renders times in `ZoneInfo("America/New_York")` and reads
//! `/usage` reset phrases in the zone the capture names (#12030). A hand
//! written US rule covers one zone after 2007 only; owner ruling D3d approves
//! chrono-tz for the zone data.
//! What: [`Zone::parse`] is `ZoneInfo(key)`: a key that is not a normalized
//! relative path, or one the bundled data lacks, is an error, never UTC.
//! [`Zone::offset_secs`] is `utcoffset()` at an instant, [`Zone::wall`] is
//! `astimezone(tz)`, and [`Zone::resolve`] is
//! `datetime(..., tzinfo=tz).astimezone(UTC)` with `fold=0`: an ambiguous
//! wall time takes the earlier instant and a skipped one takes the offset in
//! force before the gap. [`Zone::wall_fold`] and [`Zone::resolve_fold`] carry
//! the `fold` attribute that `astimezone` sets and `replace` keeps (#12030
//! P3c2: `parse_reset`'s time-only form).
//! Divergences from zoneinfo (pinned by tests below): the zone data is IANA
//! 2024a as bundled in chrono-tz 0.9.0, so a zone added later (for example
//! `America/Coyhaique`, 2025b) is unknown here and later rule changes are
//! absent (Paraguay, western and central Canada, Cuba, Moldova, Morocco;
//! none for `America/New_York` from 2024 to 2099); chrono-tz holds transitions
//! for years before 2100 only, so from 2100 every zone keeps its last offset,
//! where zoneinfo extends the POSIX rule; keys are case-sensitive, where
//! zoneinfo on a case-insensitive file system accepts `america/new_york`.
//! Test: `zone_parse_refuses_bad_and_unknown_keys`,
//! `zone_resolve_matches_zoneinfo_fold_zero`, `zone_wall_matches_astimezone`,
//! `zone_data_is_2024a`, `zone_rules_stop_after_2099`,
//! `zone_fold_matches_zoneinfo`.

use std::str::FromStr;

use chrono::{DateTime, LocalResult, NaiveDate, Offset, TimeZone};
use chrono_tz::Tz;

use super::utc::UtcTime;
use crate::classify::alerts::civil_from_days;
use crate::error::UsageError;

const US_PER_S: i64 = 1_000_000;

/// One IANA zone, by key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zone(Tz);

/// Wall-clock fields in some zone, as `datetime` holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wall {
    /// Year, 1-9999.
    pub year: i64,
    /// Month, 1-12.
    pub month: i64,
    /// Day of the month.
    pub day: i64,
    /// Hour, 0-23.
    pub hour: i64,
    /// Minute, 0-59.
    pub minute: i64,
    /// Second, 0-59.
    pub second: i64,
    /// Microsecond, 0-999999.
    pub micro: i64,
}

impl Zone {
    /// `ZoneInfo("America/New_York")`, the prototype's `NY`.
    pub const NEW_YORK: Self = Self(Tz::America__New_York);

    /// Why: a `/usage` capture names its zone, and a zone the port cannot
    /// read must stop the reading rather than shift it to UTC (Fail-Open).
    /// What: `ZoneInfo(key)`. An empty or absolute key, or one with an empty,
    /// `.` or `..` segment, is [`UsageError::BadZoneKey`] (zoneinfo's
    /// `ValueError`); any other key the bundled data lacks is
    /// [`UsageError::UnknownZone`]. Keys are case-sensitive.
    /// Test: `zone_parse_refuses_bad_and_unknown_keys`, `zone_data_is_2024a`.
    ///
    /// # Errors
    /// [`UsageError::BadZoneKey`] or [`UsageError::UnknownZone`], as above.
    pub fn parse(key: &str) -> Result<Self, UsageError> {
        let normalized = !key.is_empty()
            && !key.starts_with('/')
            && key
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..");
        if !normalized {
            return Err(UsageError::BadZoneKey(key.to_owned()));
        }
        Tz::from_str(key)
            .map(Self)
            .map_err(|_| UsageError::UnknownZone(key.to_owned()))
    }

    /// The zone's key, as `str(ZoneInfo(key))` prints it.
    pub fn name(self) -> &'static str {
        self.0.name()
    }

    /// `astimezone(tz).utcoffset()` in seconds, at the whole second of `t`.
    pub fn offset_secs(self, t: UtcTime) -> i64 {
        self.offset_at(t.micros().div_euclid(US_PER_S))
    }

    /// Why: `parse_reset` reads the capture time as a wall clock in the
    /// capture's zone before it picks the next reset.
    /// What: `t.astimezone(tz)`'s fields; the microseconds carry over.
    /// Test: `zone_wall_matches_astimezone`.
    ///
    /// # Errors
    /// [`UsageError::OutOfRange`] when the local date leaves years 1-9999,
    /// as `astimezone` raises `OverflowError` there.
    pub fn wall(self, t: UtcTime) -> Result<Wall, UsageError> {
        let us = t.micros();
        let local = us.div_euclid(US_PER_S) + self.offset_secs(t);
        let (days, rem) = (local.div_euclid(86_400), local.rem_euclid(86_400));
        let (year, month, day) = civil_from_days(days);
        if !(1..=9999).contains(&year) {
            return Err(UsageError::OutOfRange);
        }
        Ok(Wall {
            year,
            month,
            day,
            hour: rem / 3600,
            minute: rem % 3600 / 60,
            second: rem % 60,
            micro: us.rem_euclid(US_PER_S),
        })
    }

    /// Why: a reset phrase gives a wall time in a zone; the ledger stores UTC.
    /// What: `datetime(*w, tzinfo=tz).astimezone(UTC)` with `fold=0`. In a
    /// fall-back overlap the earlier instant wins; in a spring-forward gap the
    /// offset in force a day before applies, so 02:30 in New York on a
    /// change day reads as 07:30Z.
    /// Test: `zone_resolve_matches_zoneinfo_fold_zero`.
    ///
    /// # Errors
    /// [`UsageError::BadDate`] for fields `datetime()` rejects;
    /// [`UsageError::OutOfRange`] when the instant leaves years 1-9999.
    pub fn resolve(self, w: Wall) -> Result<UtcTime, UsageError> {
        self.resolve_fold(w, false)
    }

    /// Why: `cap.replace(hour=h, ...)` keeps `cap`'s `fold`, so a reset read
    /// during a repeated hour resolves with `fold=1` (#12030 P3c2).
    /// What: [`Zone::resolve`] for `fold=0`; with `fold=1` an ambiguous wall
    /// time takes the later instant and a skipped one the offset after the
    /// gap, as zoneinfo does.
    /// Test: `zone_fold_matches_zoneinfo`.
    ///
    /// # Errors
    /// As [`Zone::resolve`].
    pub fn resolve_fold(self, w: Wall, fold: bool) -> Result<UtcTime, UsageError> {
        let naive = wall_secs(w)?;
        let offset = match self.0.offset_from_local_datetime(&naive_dt(naive)) {
            LocalResult::Single(o) => i64::from(o.fix().local_minus_utc()),
            LocalResult::Ambiguous(early, late) => {
                i64::from(if fold { late } else { early }.fix().local_minus_utc())
            }
            LocalResult::None => {
                let before = self.offset_at(naive - 86_400);
                if fold {
                    self.offset_at(naive - before)
                } else {
                    before
                }
            }
        };
        let us = (naive - offset)
            .checked_mul(US_PER_S)
            .and_then(|s| s.checked_add(w.micro))
            .ok_or(UsageError::OutOfRange)?;
        UtcTime::from_micros(us)
    }

    /// Why: `astimezone` sets `fold=1` on the second pass through a repeated
    /// hour, and `parse_reset` carries that fold into its candidate.
    /// What: [`Zone::wall`] plus `fold`: true when the wall time is ambiguous
    /// and `t` is its later instant.
    /// Test: `zone_fold_matches_zoneinfo`.
    ///
    /// # Errors
    /// As [`Zone::wall`].
    pub fn wall_fold(self, t: UtcTime) -> Result<(Wall, bool), UsageError> {
        let w = self.wall(t)?;
        let at = naive_dt(wall_secs(w)?);
        let fold = match self.0.offset_from_local_datetime(&at) {
            LocalResult::Ambiguous(early, late) => {
                let off = self.offset_secs(t);
                off != i64::from(early.fix().local_minus_utc())
                    && off == i64::from(late.fix().local_minus_utc())
            }
            _ => false,
        };
        Ok((w, fold))
    }

    /// The offset in seconds at `utc` seconds since the epoch.
    fn offset_at(self, utc: i64) -> i64 {
        let at = naive_dt(utc);
        i64::from(self.0.offset_from_utc_datetime(&at).fix().local_minus_utc())
    }
}

impl Wall {
    /// The naive time in microseconds since 1970-01-01, after the checks
    /// `datetime()` makes; two walls in one zone compare by it, as aware
    /// datetimes sharing a `tzinfo` compare.
    ///
    /// # Errors
    /// [`UsageError::BadDate`] for fields `datetime()` rejects.
    pub fn naive_micros(self) -> Result<i64, UsageError> {
        Ok(wall_secs(self)? * US_PER_S + self.micro)
    }

    /// `self + timedelta(days=1)`: the same clock time on the next date.
    ///
    /// # Errors
    /// [`UsageError::BadDate`] for bad fields; [`UsageError::OutOfRange`]
    /// past 9999-12-31, as `datetime` raises `OverflowError`.
    pub fn next_day(self) -> Result<Self, UsageError> {
        let days = wall_secs(self)?.div_euclid(86_400) + 1;
        let (year, month, day) = civil_from_days(days);
        if year > 9999 {
            return Err(UsageError::OutOfRange);
        }
        Ok(Self {
            year,
            month,
            day,
            ..self
        })
    }
}

/// Seconds since the epoch read as a naive date-time.
fn naive_dt(secs: i64) -> chrono::NaiveDateTime {
    // UtcTime and Wall keep years 1-9999 (a day either side at most), well
    // inside chrono's range of about 262,000 years.
    DateTime::from_timestamp(secs, 0)
        .expect("years 1-9999 are inside chrono's range")
        .naive_utc()
}

/// The wall fields as naive seconds since the epoch, checked as `datetime()`
/// checks them.
fn wall_secs(w: Wall) -> Result<i64, UsageError> {
    let bad = |what: &str| Err(UsageError::BadDate(what.to_owned()));
    if !(1..=9999).contains(&w.year) {
        return bad(&format!("year {} is out of range", w.year));
    }
    if !(1..=12).contains(&w.month) {
        return bad("month must be in 1..12");
    }
    let field = |v: i64| u32::try_from(v).ok();
    let date = field(w.day)
        .and_then(|d| NaiveDate::from_ymd_opt(w.year as i32, w.month as u32, d))
        .ok_or(UsageError::BadDate(
            "day is out of range for month".to_owned(),
        ))?;
    if !(0..24).contains(&w.hour) {
        return bad("hour must be in 0..23");
    }
    if !(0..60).contains(&w.minute) {
        return bad("minute must be in 0..59");
    }
    if !(0..60).contains(&w.second) {
        return bad("second must be in 0..59");
    }
    if !(0..US_PER_S).contains(&w.micro) {
        return bad("microsecond must be in 0..999999");
    }
    let days = date.signed_duration_since(NaiveDate::default()).num_days();
    Ok(days * 86_400 + (w.hour * 60 + w.minute) * 60 + w.second)
}

#[cfg(test)]
#[path = "zone_tests.rs"]
mod tests;
