//! The GitHub cooldown stamp of `gh_limit.py` (#12294 C3, freeze 2b2096bf06).
//!
//! Why: after GitHub refused the Architect's calls (2026-12-04), the poll
//! writes `inbox/gh-cooldown.json`, and the Architect's own gh callers skip
//! their calls while the stamp's `until` is in the future.
//! What: the caller half of `gh_limit.py`: [`stamp_path`], [`until`] and
//! [`skip_line`], with the script's lenient reads (an unreadable or malformed
//! stamp holds nothing) and its crashes (a NaN or out-of-range `until` raises
//! in `time.gmtime`), returned as [`GhLimitError`]. The poll half (log tail,
//! REST quota meter, quota file) is [`poll::poll`] (#12294 C4a).
//! Known gap: the `OSError` text for a year past the C `int` range is the
//! macOS text (errno 84), where Linux Python prints errno 75.
//! Test: `gh_limit_stamp_matches_the_freeze_goldens`.

use std::path::{Path, PathBuf};

use crate::architect_config::Env;
use crate::poller::pyfmt::py_float;
use crate::pyjson_load::{PyInt, PyValue, loads};

// See #12294 C4a: the poll half (log tail, REST quota meter, quota file).
pub mod poll;
pub(crate) mod pyconv;
pub mod quota;
pub mod tail;

/// The stamp's file name in the inbox.
pub const STAMP_NAME: &str = "gh-cooldown.json";

/// An exception the script does not catch: its class and `str()`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{class}: {text}")]
pub struct GhLimitError {
    /// The Python exception class.
    pub class: String,
    /// The exception's message.
    pub text: String,
}

pub(crate) fn raised(class: &str, text: &str) -> GhLimitError {
    GhLimitError {
        class: class.to_owned(),
        text: text.to_owned(),
    }
}

/// `stamp_path()`: `GH_COOLDOWN_FILE`, else `<SUPERVISOR_INBOX_DIR or
/// <root>/inbox>/gh-cooldown.json`; an empty variable counts as unset.
pub fn stamp_path(root: &Path, env: Env<'_>) -> PathBuf {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    if let Some(p) = set("GH_COOLDOWN_FILE") {
        return PathBuf::from(p);
    }
    set("SUPERVISOR_INBOX_DIR")
        .map_or_else(|| root.join("inbox"), PathBuf::from)
        .join(STAMP_NAME)
}

/// `load(path)`: the stamp's object; empty when the file is missing,
/// unreadable, not UTF-8, not JSON or not an object.
fn load(path: &Path) -> Vec<(String, PyValue)> {
    let Ok(text) = std::fs::read(path).map(String::from_utf8) else {
        return Vec::new();
    };
    match text.ok().map(|t| loads(&t)) {
        Some(Ok(PyValue::Dict(pairs))) => pairs,
        _ => Vec::new(),
    }
}

/// `until(path)`: `float(load(path).get("until") or 0)`, `0.0` where
/// `float()` raises `TypeError` or `ValueError`.
///
/// # Errors
/// `OverflowError` for an integer too large for a float, as `float()` raises.
pub fn until(path: &Path) -> Result<f64, GhLimitError> {
    let pairs = load(path);
    // json.load keeps the last of a repeated key.
    let v = pairs
        .iter()
        .rev()
        .find(|(k, _)| k == "until")
        .map(|(_, v)| v);
    Ok(match v {
        None | Some(PyValue::Null | PyValue::Bool(false)) => 0.0,
        Some(PyValue::Bool(true)) => 1.0,
        Some(PyValue::Int(PyInt::Small(n))) => *n as f64,
        Some(PyValue::Int(PyInt::Big(s))) => match s.parse::<f64>() {
            Ok(x) if x.is_finite() => x,
            _ => return Err(raised("OverflowError", "int too large to convert to float")),
        },
        Some(PyValue::Float(x)) => *x,
        Some(PyValue::Str(s)) if s.is_empty() => 0.0,
        Some(PyValue::Str(s)) => py_float(s).unwrap_or(0.0),
        Some(PyValue::List(_) | PyValue::Dict(_)) => 0.0,
    })
}

/// The proleptic Gregorian year of a day count since 1970-01-01 (Hinnant's `civil_from_days`).
fn civil_year(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

/// `time.strftime('%H:%M:%SZ', time.gmtime(u))` on macOS.
pub(crate) fn hhmmss(u: f64) -> Result<String, GhLimitError> {
    if u.is_nan() {
        return Err(raised("ValueError", "Invalid value NaN (not a number)"));
    }
    let secs = u.floor();
    // `_PyTime_ObjectToTime_t`: the value must fit a 64-bit `time_t`.
    if !(-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&secs) {
        return Err(raised(
            "OverflowError",
            "timestamp out of range for platform time_t",
        ));
    }
    let secs = secs as i64;
    // gmtime fails when tm_year (year - 1900) leaves the C int range.
    let year = civil_year(secs.div_euclid(86_400));
    if !(i64::from(i32::MIN) + 1900..=i64::from(i32::MAX) + 1900).contains(&year) {
        return Err(raised(
            "OSError",
            "[Errno 84] Value too large to be stored in data type",
        ));
    }
    let s = secs.rem_euclid(86_400);
    Ok(format!(
        "{:02}:{:02}:{:02}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    ))
}

/// `skip_line(who, now, path)`: the one line a caller prints when it skips
/// its gh calls, `None` when no cooldown is in force.
///
/// Why: every gh caller of the Architect honours the same stamp
/// (`gh-session-track.py`, `track_gh.py`, `board_feed.py`).
/// What: `None` when `now >= until`; else
/// `<who>: GitHub cooldown until HH:MM:SSZ; gh calls skipped`.
/// Test: `gh_limit_stamp_matches_the_freeze_goldens`.
///
/// # Errors
/// What `until()` and `time.gmtime()` raise for the stored value.
pub fn skip_line(who: &str, now: f64, path: &Path) -> Result<Option<String>, GhLimitError> {
    let u = until(path)?;
    if now >= u {
        return Ok(None);
    }
    Ok(Some(format!(
        "{who}: GitHub cooldown until {}; gh calls skipped",
        hhmmss(u)?
    )))
}
