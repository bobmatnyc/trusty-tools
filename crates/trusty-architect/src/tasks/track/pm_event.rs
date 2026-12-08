//! `pm_event.pm_held`, the one helper of `pm_event.py` the sync and `task_progress` read (#12294, freeze 2b2096bf06).
//!
//! Why: a PM reports progress through a PM event (`progress.basis` starting
//! `PM `); the IL estimate must not overwrite a figure that is newer, or
//! higher, than it.
//! What: [`pm_held`], over [`py_int`] and [`iso_epoch`]. The PM-event writer of `pm_event.py` is not ported.
//! Test: `pm_held_matches_pm_event`, `progress_run_goldens_replay_against_the_port`;
//! the sync port's golden case `pm-figure-holds` covers it too.

use crate::il::Json;
use crate::ilcron::Crash;

/// Why: see the module doc.
/// What: `pm_held(progress, since, new_pct)`: true when `progress` is an
/// object whose `basis` (as `str(basis or "")`) starts with `PM `, its
/// `estimated_at` parses, and either `since` is `None`, the event is newer
/// than `since`, or `new_pct` is lower than the event's integer `pct`.
/// Test: `pm_held_matches_pm_event`.
///
/// # Errors
/// `int(new_pct)` raising, as the script's call does.
pub fn pm_held(progress: &Json, since: Option<f64>, new_pct: Option<&Json>) -> Result<bool, Crash> {
    if !matches!(progress, Json::Obj(_)) {
        return Ok(false);
    }
    let basis = progress
        .get("basis")
        .filter(|v| v.truthy())
        .map_or_else(String::new, Json::py_str);
    if !basis.starts_with("PM ") {
        return Ok(false);
    }
    let Some(at) = iso_epoch(progress.get("estimated_at")) else {
        return Ok(false);
    };
    // `isinstance(progress.get("pct"), int)`: a bool is an int in Python.
    let have = match progress.get("pct") {
        Some(Json::Int(n)) => Some(*n),
        Some(Json::Bool(b)) => Some(i64::from(*b)),
        _ => None,
    };
    let low = match (new_pct.filter(|v| !matches!(v, Json::Null)), have) {
        (Some(new), Some(have)) => py_int(new)? < have,
        _ => false,
    };
    Ok(since.is_none_or(|s| at > s) || low)
}

/// `int(v)`.
///
/// # Errors
/// `ValueError` / `TypeError` as `int()` raises.
pub fn py_int(v: &Json) -> Result<i64, Crash> {
    match v {
        Json::Int(n) => Ok(*n),
        Json::Bool(b) => Ok(i64::from(*b)),
        Json::Float(f) if f.is_finite() => Ok(f.trunc() as i64),
        Json::Float(_) => Err(Crash::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Json::Str(s) => {
            let clean: String = crate::pystr::strip(s)
                .chars()
                .filter(|c| *c != '_')
                .collect();
            clean.parse::<i64>().map_err(|_| {
                Crash::new(
                    "ValueError",
                    format!(
                        "invalid literal for int() with base 10: {}",
                        crate::pystr::py_repr(s)
                    ),
                )
            })
        }
        other => Err(Crash::new(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                crate::ilcron::type_name(other)
            ),
        )),
    }
}

/// `iso_epoch(t)`: the three `strptime` forms the ledger writes, as UTC epoch seconds.
pub fn iso_epoch(v: Option<&Json>) -> Option<f64> {
    let s = v?.as_str()?;
    [
        "%Y-%m-%dT%H:%M:%S.%fZ",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%MZ",
    ]
    .iter()
    .find_map(|f| crate::pystrptime::strptime(s, f))
    .map(|(us, _)| us as f64 / 1e6)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> Json {
        Json::parse(s).unwrap_or_else(|e| panic!("{e}: {s}"))
    }

    /// #12294: the cases of `pm_event.pm_held` at the freeze.
    #[test]
    fn pm_held_matches_pm_event() {
        let ev = j(r#"{"basis": "PM report", "pct": 60, "estimated_at": "2026-10-17T05:30:00Z"}"#);
        let since = iso_epoch(Some(&Json::from("2026-10-17T05:00:00Z")));
        let later = iso_epoch(Some(&Json::from("2026-10-17T06:00:00Z")));
        let held = |p: &Json, s: Option<f64>, n: Option<&Json>| pm_held(p, s, n).ok();
        // Newer than the IL estimate, or no IL time at all: held.
        assert_eq!(held(&ev, since, None), Some(true));
        assert_eq!(held(&ev, None, None), Some(true));
        // Older, and the IL figure is not lower: not held.
        assert_eq!(held(&ev, later, Some(&Json::Int(70))), Some(false));
        // Older, but the IL figure is lower than the event's: held.
        assert_eq!(held(&ev, later, Some(&Json::Int(40))), Some(true));
        // Not a PM basis, no event time, not an object: not held.
        let plain = j(r#"{"basis": "built", "estimated_at": "2026-10-17T05:30:00Z"}"#);
        assert_eq!(held(&plain, since, None), Some(false));
        assert_eq!(held(&j(r#"{"basis": "PM x"}"#), since, None), Some(false));
        assert_eq!(held(&Json::Null, since, None), Some(false));
        // `int(new_pct)` raises on text that is not a number.
        assert!(pm_held(&ev, later, Some(&Json::from("lots"))).is_err());
    }
}
