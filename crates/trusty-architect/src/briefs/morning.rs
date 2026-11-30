//! The morning brief's clock: the port of `morning_brief.py` (#12285).
//!
//! Why: the brief is standard Architect behaviour, so a deterministic clock,
//! not the Architect's memory, decides when it is due; each user sets it in
//! the dashboard settings (`meta/settings.morning_brief`).
//! What: [`resolve`] turns the settings body into a [`BriefConfig`]
//! (defaults: enabled, `07:30`, weekdays, `morning_brief.tz`, else `tz`, else
//! the host zone); an invalid value falls back to its default and is named
//! in `warnings`. [`step`] returns a [`Due`] when a configured day's time has
//! passed by at most 4 hours and the local date has not fired yet
//! (`state["morning_brief"]["last"]`); the window starts at the previous
//! configured day's brief time. [`host_zone`] is `TZ`, else the
//! `/etc/localtime` link target, else UTC.
//! Known gap: zone data is chrono-tz's bundled IANA 2024a (see
//! [`crate::poller::steps::usage::Zone`]); a dict-valued setting's repr in a
//! warning lists keys sorted, where Python keeps the file's order.
//! Test: `morning_brief_matches_python_goldens` (tests/briefs_parity.rs).

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::to_py;
use crate::classify::alerts::{civil_from_days, days_from_civil};
use crate::poller::steps::usage::{UtcTime, Wall, Zone};
use crate::pystr::{digit_value, strip};
use crate::pyval::{py_str, repr, truthy};

/// `DEFAULT_TIME`.
pub const DEFAULT_TIME: &str = "07:30";
/// `LATE_LIMIT`, seconds: a first tick later than this past the time skips the day.
pub const LATE_LIMIT_SECS: i64 = 4 * 3600;
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// The effective settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BriefConfig {
    /// `enabled`.
    pub enabled: bool,
    /// `time`, as written (`HH:MM`).
    pub time: String,
    /// Weekday indexes, Monday 0.
    pub days: BTreeSet<i64>,
    /// The zone the brief time is read in.
    pub tz: Zone,
    /// One line per setting that fell back to its default.
    pub warnings: Vec<String>,
}

/// One due brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// The local date, `YYYY-MM-DD`.
    pub date: String,
    /// Window start, ISO UTC.
    pub start: String,
    /// Window end (now), ISO UTC.
    pub end: String,
    /// `HH:MM`.
    pub time: String,
    /// The zone key.
    pub tz: String,
    /// [`BriefConfig::warnings`].
    pub warnings: Vec<String>,
}

/// `_hhmm(text)`: `(h, m)` for a `\d{2}:\d{2}` string under 24:00, else `None`.
pub(crate) fn hhmm(v: &Value) -> Option<(i64, i64)> {
    let Value::String(s) = v else { return None };
    let c: Vec<char> = s.chars().collect();
    if c.len() != 5 || c[2] != ':' {
        return None;
    }
    let num = |a: char, b: char| Some(i64::from(digit_value(a)? * 10 + digit_value(b)?));
    let (h, m) = (num(c[0], c[1])?, num(c[3], c[4])?);
    (h < 24 && m < 60).then_some((h, m))
}

fn zone(name: &str) -> Option<Zone> {
    if name.is_empty() {
        None
    } else {
        Zone::parse(name).ok()
    }
}

/// Why: the brief and the dream pass read times in the owner's zone, which
/// falls back to the host's.
/// What: `TZ`, else the `/etc/localtime` target after `zoneinfo/`, else UTC.
/// Test: `morning_brief_matches_python_goldens` (the `host-*` cases).
pub fn host_zone(tz_env: Option<&str>, localtime_target: Option<&str>) -> Zone {
    let from_link = localtime_target
        .and_then(|t| t.split_once("zoneinfo/"))
        .map(|(_, n)| n);
    [tz_env, from_link]
        .into_iter()
        .flatten()
        .find_map(zone)
        .or_else(|| zone("UTC"))
        .unwrap_or(Zone::NEW_YORK)
}

/// The `/etc/localtime` link target, as `os.path.realpath` reads it.
pub fn localtime_target() -> Option<String> {
    std::fs::canonicalize("/etc/localtime")
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

fn days_of(spec: &Value) -> Option<BTreeSet<i64>> {
    match spec {
        Value::String(s) if s == "weekdays" => Some((0..5).collect()),
        Value::String(s) if s == "daily" => Some((0..7).collect()),
        Value::Array(items) => items
            .iter()
            .map(|d| {
                let Value::String(s) = d else { return None };
                let key: String = strip(s).to_lowercase().chars().take(3).collect();
                DAYS.iter().position(|x| *x == key).map(|i| i as i64)
            })
            .collect(),
        _ => None,
    }
}

/// Why: `resolve(data)`; one place turns the settings into the schedule.
/// What: as the module doc says; `host` is [`host_zone`]'s answer.
/// Test: `morning_brief_matches_python_goldens` (the `resolve-*` cases).
pub fn resolve(settings: Option<&Value>, host: Zone) -> BriefConfig {
    let empty = Map::new();
    let data = match settings {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    let mut warnings = Vec::new();
    let raw = match data.get("morning_brief") {
        Some(Value::Object(m)) => m,
        // #12285: the script warns only when the value is not None and not a dict.
        None | Some(Value::Null) => &empty,
        Some(_) => {
            warnings.push("morning_brief is not an object; defaults used".to_owned());
            &empty
        }
    };
    let enabled = match raw.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(v) => {
            warnings.push(format!(
                "enabled {} is not a boolean; default true used",
                repr(&to_py(v))
            ));
            true
        }
    };
    let default_time = Value::String(DEFAULT_TIME.to_owned());
    let text = raw.get("time").unwrap_or(&default_time);
    let time = if hhmm(text).is_some() {
        py_str(&to_py(text))
    } else {
        warnings.push(format!(
            "time {} is not HH:MM; default {DEFAULT_TIME} used",
            repr(&to_py(text))
        ));
        DEFAULT_TIME.to_owned()
    };
    let weekdays = Value::String("weekdays".to_owned());
    let spec = raw.get("days").unwrap_or(&weekdays);
    let days = days_of(spec).unwrap_or_else(|| {
        warnings.push(format!(
            "days {} is not weekdays, daily or a list of mon..sun; default weekdays used",
            repr(&to_py(spec))
        ));
        (0..5).collect()
    });
    let mut tz = None;
    for (label, name) in [("morning_brief.tz", raw.get("tz")), ("tz", data.get("tz"))] {
        let Some(name) = name.map(to_py).filter(truthy) else {
            continue;
        };
        tz = zone(&py_str(&name));
        if tz.is_some() {
            break;
        }
        warnings.push(format!(
            "{label} {} is not an IANA zone; next fallback used",
            repr(&name)
        ));
    }
    BriefConfig {
        enabled,
        time,
        days,
        tz: tz.unwrap_or(host),
        warnings,
    }
}

/// Days since the epoch of a wall date, and its weekday (Monday 0).
fn day_index(w: &Wall) -> (i64, i64) {
    let d = days_from_civil(w.year, w.month, w.day);
    (d, (d + 3).rem_euclid(7))
}

fn wall_on(day: i64, (h, m): (i64, i64)) -> Wall {
    let (year, month, day) = civil_from_days(day);
    Wall {
        year,
        month,
        day,
        hour: h,
        minute: m,
        second: 0,
        micro: 0,
    }
}

fn date_text(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Why: `step(state, now, root)`; the poller asks every cycle and fires at most once a local day.
/// What: as the module doc says; records `state["morning_brief"]["last"]` when it returns a brief.
/// Test: `morning_brief_matches_python_goldens` (the `step-*` cases).
pub fn step(state: &mut Map<String, Value>, now: f64, cfg: &BriefConfig) -> Option<Due> {
    if !cfg.enabled {
        return None;
    }
    let end = UtcTime::from_unix(now).ok()?;
    let local = cfg.tz.wall(end).ok()?;
    let (today, weekday) = day_index(&local);
    if !cfg.days.contains(&weekday) {
        return None;
    }
    let hm = hhmm(&Value::String(cfg.time.clone()))?;
    let due = cfg.tz.resolve(wall_on(today, hm)).ok()?;
    let late = end.micros() - due.micros();
    if !(0..=LATE_LIMIT_SECS * 1_000_000).contains(&late) {
        return None;
    }
    let date = date_text(today);
    let mark = state
        .entry("morning_brief")
        .or_insert_with(|| Value::Object(Map::new()));
    if !mark.is_object() {
        *mark = Value::Object(Map::new());
    }
    if mark.get("last").and_then(Value::as_str) == Some(date.as_str()) {
        return None;
    }
    let prev = (1..=8)
        .map(|k| today - k)
        .find(|d| cfg.days.contains(&(d + 3).rem_euclid(7)));
    let start = match prev {
        Some(p) => cfg.tz.resolve(wall_on(p, hm)).ok()?,
        None => UtcTime::from_micros(end.micros() - 86_400 * 1_000_000).ok()?,
    };
    if let Some(m) = mark.as_object_mut() {
        m.insert("last".to_owned(), Value::String(date.clone()));
    }
    Some(Due {
        date,
        start: start.iso(),
        end: end.iso(),
        time: cfg.time.clone(),
        tz: cfg.tz.name().to_owned(),
        warnings: cfg.warnings.clone(),
    })
}
