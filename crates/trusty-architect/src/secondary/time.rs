//! `parse_ts`, `iso` and the guard's clock (#12286).
//!
//! Why: every expiry, burst window and retention age compares aware
//! datetimes, and `iso()` prints the wall clock of whatever zone the value
//! carries; the port keeps both.
//! What: [`Stamp`] is an aware instant with its own UTC offset; [`parse_ts`]
//! is `fromisoformat(str(s).replace("Z", "+00:00"))` refusing a naive value.
//! Known gap: a date Python parses but rejects by range (`2026-02-30`,
//! `T25:00`) reads `Invalid isoformat string: ...` here, where Python names
//! the field and its range.
//! Test: `parse_ts_keeps_the_offset_and_refuses_naive`.

use crate::dashboard::pending::from_iso_zoned;
use crate::pyjson_load::PyValue;
use crate::pystr::py_repr;

use super::pyerr::PyErr;

const US_PER_MINUTE: i64 = 60_000_000;
const US_PER_DAY: i64 = 86_400_000_000;

/// An aware datetime: wall-clock microseconds and their UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    wall_us: i64,
    offset: i64,
}

impl Stamp {
    /// `datetime.now(timezone.utc)`.
    pub fn now_utc() -> Self {
        let us = chrono::Utc::now().timestamp_micros();
        Self {
            wall_us: us,
            offset: 0,
        }
    }

    /// Microseconds since the Unix epoch, UTC.
    pub(crate) fn instant(self) -> i64 {
        self.wall_us - self.offset
    }

    /// `self + timedelta(minutes=m)` (the offset is kept).
    pub(crate) fn plus_minutes(self, m: i64) -> Self {
        Self {
            wall_us: self.wall_us + m * US_PER_MINUTE,
            offset: self.offset,
        }
    }

    /// `self + timedelta(seconds=s)` (the offset is kept).
    pub(crate) fn plus_seconds(self, s: i64) -> Self {
        Self {
            wall_us: self.wall_us + s * 1_000_000,
            offset: self.offset,
        }
    }

    /// `iso(t)`: `t.strftime("%Y-%m-%dT%H:%M:%SZ")` of the wall clock.
    pub(crate) fn iso(self) -> String {
        let secs = self.wall_us.div_euclid(1_000_000);
        chrono::DateTime::from_timestamp(secs, 0).map_or_else(
            || "0001-01-01T00:00:00Z".to_owned(),
            |t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        )
    }
}

/// Microseconds in `n` days.
pub(crate) fn days(n: i64) -> i64 {
    n * US_PER_DAY
}

/// `parse_ts(s)` on a string.
///
/// # Errors
/// `ValueError` as Python raises it: an unparseable string or a naive one.
pub(crate) fn parse_ts(s: &str) -> Result<Stamp, PyErr> {
    let text = s.replace('Z', "+00:00");
    match from_iso_zoned(&text) {
        None => Err(PyErr::value(&format!(
            "Invalid isoformat string: {}",
            py_repr(&text)
        ))),
        Some((_, _, false)) => Err(PyErr::value("naive timestamp")),
        Some((local, offset, true)) => Ok(Stamp {
            wall_us: local,
            offset,
        }),
    }
}

/// `parse_ts(v)` on any decoded value (`str(v)` first).
///
/// # Errors
/// As [`parse_ts`].
pub(crate) fn parse_value(v: &PyValue) -> Result<Stamp, PyErr> {
    parse_ts(&crate::pyval::py_str(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ts_keeps_the_offset_and_refuses_naive() {
        let t = parse_ts("2026-11-30T17:00:00+05:00").unwrap();
        assert_eq!(t.iso(), "2026-11-30T17:00:00Z");
        assert_eq!(
            t.instant(),
            parse_ts("2026-11-30T12:00:00Z").unwrap().instant()
        );
        assert_eq!(t.plus_minutes(15).iso(), "2026-11-30T17:15:00Z");
        assert_eq!(
            parse_ts("2026-11-30T12:00:00").unwrap_err().text,
            "naive timestamp"
        );
        assert_eq!(
            parse_ts("soon Z").unwrap_err().text,
            "Invalid isoformat string: 'soon +00:00'"
        );
        assert_eq!(parse_ts("2026-11-30").unwrap_err().text, "naive timestamp");
    }
}
