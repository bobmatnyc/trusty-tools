//! A result date read from the start of its snippet.
//!
//! Why: engines give no structured date, but about half the snippets start
//! with one, and the research agent needs freshness.
//! What: two anchored forms, each followed by ` · ` or ` ... `:
//! `Mon D, YYYY` (for example `Nov 22, 2026 · `) and `N unit(s) ago` with
//! unit minute, hour, day or week (for example `5 hours ago · `). A relative
//! date is counted back from `now`. Anything else, including look-alikes such
//! as `Python courses · `, gives `None`.
//! Test: `reads_absolute_and_relative_dates`, `ignores_look_alikes`.

use chrono::{DateTime, Duration, NaiveDate, Utc};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The date a snippet starts with, if it starts with one of the two forms.
pub fn snippet_date(snippet: &str, now: DateTime<Utc>) -> Option<NaiveDate> {
    let parts: Vec<&str> = snippet.splitn(5, ' ').collect();
    let [first, second, third, separator, _rest] = parts.as_slice() else {
        return None;
    };
    if !matches!(*separator, "·" | "...") {
        return None;
    }
    absolute(first, second, third).or_else(|| relative(first, second, third, now))
}

fn absolute(month: &str, day: &str, year: &str) -> Option<NaiveDate> {
    let month = MONTHS.iter().position(|m| *m == month)? + 1;
    let day = day.strip_suffix(',')?;
    if day.is_empty() || day.len() > 2 || year.len() != 4 {
        return None;
    }
    NaiveDate::from_ymd_opt(
        year.parse().ok()?,
        u32::try_from(month).ok()?,
        day.parse().ok()?,
    )
}

fn relative(amount: &str, unit: &str, ago: &str, now: DateTime<Utc>) -> Option<NaiveDate> {
    if ago != "ago" || amount.is_empty() || !amount.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let amount: i64 = amount.parse().ok()?;
    let span = match unit.strip_suffix('s').unwrap_or(unit) {
        "minute" => Duration::try_minutes(amount)?,
        "hour" => Duration::try_hours(amount)?,
        "day" => Duration::try_days(amount)?,
        "week" => Duration::try_weeks(amount)?,
        _ => return None,
    };
    Some(now.checked_sub_signed(span)?.date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T07:00:00Z")
            .expect("constant date parses")
            .with_timezone(&Utc)
    }

    fn day(y: i32, m: u32, d: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(y, m, d)
    }

    #[test]
    fn reads_absolute_and_relative_dates() {
        assert_eq!(
            snippet_date("Nov 22, 2026 · COP31 closes", now()),
            day(2026, 11, 22)
        );
        assert_eq!(snippet_date("Sep 3, 2026 ... text", now()), day(2026, 9, 3));
        assert_eq!(
            snippet_date("5 hours ago · AI regulation", now()),
            day(2026, 12, 1)
        );
        assert_eq!(
            snippet_date("8 days ago ... Negotiations", now()),
            day(2026, 11, 23)
        );
        assert_eq!(snippet_date("1 day ago · x", now()), day(2026, 11, 30));
    }

    #[test]
    fn ignores_look_alikes() {
        for snippet in [
            "Fed interest rate decision · The Federal Reserve",
            "Python courses · Learn Python",
            "May 2026 · a month only",
            "Nov 22, 2026 without a separator",
            "Nov 31, 2026 · not a real day",
            "3 months ago · unit not read",
            "In 5 hours ago · not anchored",
        ] {
            assert_eq!(snippet_date(snippet, now()), None, "{snippet}");
        }
    }
}
