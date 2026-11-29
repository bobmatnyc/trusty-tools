//! Relative time text for usage alerts and plans: `usage.py`'s `_dur`,
//! `_in` and `_reset_text`.
//!
//! Why: since Architect 653462c481 the alert and plan texts give times as
//! hours from now ("resets in 39 h") instead of an ISO / New York pair, and
//! 1da5afcd92 prints "reset passed" for a reset already behind `now`. The
//! fingerprints keep ISO times, so only display text uses these (#12030).
//! What: [`dur`] renders a span, [`in_text`] a future instant relative to
//! `now`, [`reset_text`] a reset time. Python's `round` rounds half to even.
//! Test: `display_matches_python_goldens` (`tests/parity_usage.rs`),
//! `test_relative_hours_boundaries_and_stable_fingerprint` (`tests/usage_ported.rs`).

use super::utc::UtcTime;

/// Python's `round(x)` to an integer: half to even. Usage spans are far
/// inside `i64`; `as` saturates beyond it.
fn round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// `_dur(seconds)`: under an hour minutes, up to 72 h hours, beyond that
/// days and hours. A negative span counts as zero.
pub fn dur(seconds: f64) -> String {
    let s = if seconds > 0.0 { seconds } else { 0.0 };
    if s < 3600.0 {
        return format!("{} min", round_int(s / 60.0));
    }
    let h = round_int(s / 3600.0);
    if h > 72 {
        return format!("{} d {} h", h / 24, h % 24);
    }
    format!("{h} h")
}

/// `_in(dt, now, approx)`: `-` for no time, `now` at or before `now`, else
/// `in <dur>` (`in ~<dur>` when `approx`).
pub fn in_text(dt: Option<UtcTime>, now: UtcTime, approx: bool) -> String {
    let Some(dt) = dt else {
        return "-".to_owned();
    };
    let secs = dt.seconds_since(now);
    if secs <= 0.0 {
        return "now".to_owned();
    }
    format!("in {}{}", if approx { "~" } else { "" }, dur(secs))
}

/// `_reset_text(dt, now)`: `reset passed` at or before `now`, else
/// `resets <in_text>`.
pub fn reset_text(dt: Option<UtcTime>, now: UtcTime) -> String {
    if dt.is_some_and(|d| d <= now) {
        return "reset passed".to_owned();
    }
    format!("resets {}", in_text(dt, now, false))
}
