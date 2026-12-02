//! The time readers of the tracking scripts.
//!
//! Why: every tracking script turns a log timestamp into epoch seconds, and
//! each uses a different Python reader; a different reader moves an event
//! across a window edge.
//! What: [`epoch`] (`task_events.epoch`: `datetime.fromisoformat` after
//! `Z` -> `+00:00`, naive read as UTC, `int()` of the timestamp);
//! [`strptime_utc`] (`datetime.strptime(s, fmt)` read as UTC);
//! [`hour_key`] (`task_tokens.hour_key`).
//! Test: `tests/tasks_track_parity.rs` (`epoch_matches_python`).
// #12292: W3d1 tasks part 1.

use chrono::{DateTime, NaiveDate, NaiveDateTime};

/// Two ASCII digits at `b[i..i + 2]`.
pub(super) fn two(b: &[u8], i: usize) -> Option<i64> {
    match (b.get(i), b.get(i + 1)) {
        (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
            Some(i64::from(x - b'0') * 10 + i64::from(y - b'0'))
        }
        _ => None,
    }
}

/// `HH[:MM[:SS[.f+]]]`: (seconds of day, fraction).
pub(super) fn clock(b: &[u8]) -> Option<(i64, f64)> {
    let h = two(b, 0)?;
    let mut frac = 0.0;
    let (m, s) = match b.len() {
        2 => (0, 0),
        5 if b[2] == b':' => (two(b, 3)?, 0),
        n if n >= 8 && b[2] == b':' && b[5] == b':' => {
            if n > 8 {
                let digits = &b[9..];
                if !(b[8] == b'.' || b[8] == b',')
                    || digits.is_empty()
                    || !digits.iter().all(u8::is_ascii_digit)
                {
                    return None;
                }
                let text = std::str::from_utf8(&digits[..digits.len().min(6)]).ok()?;
                frac = format!("0.{text}").parse::<f64>().ok()?;
            }
            (two(b, 3)?, two(b, 6)?)
        }
        _ => return None,
    };
    (h <= 23 && m <= 59 && s <= 59).then_some((h * 3600 + m * 60 + s, frac))
}

/// `+HH[:MM[:SS]]` / `+HHMM` after the sign: offset seconds.
fn offset(b: &[u8]) -> Option<i64> {
    let h = two(b, 0)?;
    let (m, s) = match b.len() {
        2 => (0, 0),
        4 => (two(b, 2)?, 0),
        5 if b[2] == b':' => (two(b, 3)?, 0),
        8 if b[2] == b':' && b[5] == b':' => (two(b, 3)?, two(b, 6)?),
        _ => return None,
    };
    (h <= 23 && m <= 59 && s <= 59).then_some(h * 3600 + m * 60 + s)
}

/// `task_events.epoch(s)`: `None` for an empty or unreadable string.
pub fn epoch(s: &str) -> Option<i64> {
    let s = s.replace('Z', "+00:00");
    let b = s.as_bytes();
    if b.len() < 10 || !s.is_ascii() {
        return None;
    }
    let (y, mo, d) = (
        std::str::from_utf8(&b[..4]).ok()?.parse::<i32>().ok()?,
        two(b, 5)?,
        two(b, 8)?,
    );
    if !b[..4].iter().all(u8::is_ascii_digit) || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(y, u32::try_from(mo).ok()?, u32::try_from(d).ok()?)?;
    let days = date
        .signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1)?)
        .num_days();
    let (mut secs, mut frac) = (days * 86400, 0.0);
    if b.len() > 10 {
        if !(b[10] == b'T' || b[10] == b' ') {
            return None;
        }
        let rest = &b[11..];
        let cut = rest.iter().position(|c| *c == b'+' || *c == b'-');
        let (time, off) = match cut {
            Some(k) => (&rest[..k], Some((rest[k], &rest[k + 1..]))),
            None => (rest, None),
        };
        let (day_secs, f) = clock(time)?;
        secs += day_secs;
        frac = f;
        if let Some((sign, o)) = off {
            let o = offset(o)?;
            secs -= if sign == b'+' { o } else { -o };
        }
    }
    // `int()` truncates toward zero.
    Some(if secs < 0 && frac > 0.0 {
        secs + 1
    } else {
        secs
    })
}

/// `datetime.strptime(s, fmt).replace(tzinfo=utc).timestamp()`.
pub fn strptime_utc(s: &str, fmt: &str) -> Option<f64> {
    NaiveDateTime::parse_from_str(s, fmt)
        .ok()
        .map(|d| d.and_utc().timestamp() as f64)
}

/// `task_tokens.hour_key(t)`: the UTC hour `YYYY-MM-DDTHH` of epoch `t`.
pub fn hour_key(t: i64) -> String {
    DateTime::from_timestamp(t - t.rem_euclid(3600), 0)
        .map(|d| d.format("%Y-%m-%dT%H").to_string())
        .unwrap_or_default()
}

/// `task_tokens.hour_epoch(h)`: `epoch(h + ":00:00Z")`.
pub fn hour_epoch(h: &str) -> Option<i64> {
    epoch(&format!("{h}:00:00Z"))
}
