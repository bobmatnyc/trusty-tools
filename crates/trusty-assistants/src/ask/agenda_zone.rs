//! The time zone an agenda is shown in, and where it came from (#14036).
//!
//! Why: with no calendar zone the whole agenda was refused, so tasks and
//! plans were lost with the calendar; a fallback zone the answer does not
//! name would be a silent guess.
//! What: [`pick_zone`] takes the `time_zone` argument, then each calendar's
//! zone, then the owner profile's. [`listing_zone`] and [`profile_zone`] read
//! one source each and give the reason when it has no zone, so a calendar
//! that failed stays distinct from one that reports none.
//! Test: `crate::ask::agenda_zone::tests` — the whole module.

use std::path::Path;

use chrono_tz::Tz;
use serde_json::Value;

use super::gw_backend::BackendError;
use crate::settings::SettingsError;
use crate::settings::profile::view_at;

/// The source name of the call's own `time_zone`.
pub const FROM_ARGUMENT: &str = "time_zone argument";

/// The source name of the owner profile's `timezone`.
pub const FROM_PROFILE: &str = "owner_profile";

/// One source's zone, or why it gives none.
pub type ZoneRead = (&'static str, Result<Tz, String>);

/// The zone in use, its source, and the sources before it that gave none.
/// Test: `the_first_source_with_a_zone_wins_and_the_rest_are_named`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedZone {
    pub zone: Tz,
    pub source: &'static str,
    pub passed_over: Vec<(&'static str, String)>,
}

/// The argument, else the first calendar with a zone, else the owner profile.
///
/// What: `profile` is read only when nothing before it gives a zone.
///
/// # Errors
///
/// With no zone at all: each source and its reason, asking for `time_zone`.
/// Test: `the_first_source_with_a_zone_wins_and_the_rest_are_named`,
/// `no_zone_anywhere_names_every_source`.
pub fn pick_zone(
    given: Option<Tz>,
    calendars: Vec<ZoneRead>,
    profile: impl FnOnce() -> Result<Tz, String>,
) -> Result<PickedZone, String> {
    let mut passed_over = Vec::new();
    if let Some(zone) = given {
        return Ok(PickedZone {
            zone,
            source: FROM_ARGUMENT,
            passed_over,
        });
    }
    for (source, read) in calendars {
        match read {
            Ok(zone) => {
                return Ok(PickedZone {
                    zone,
                    source,
                    passed_over,
                });
            }
            Err(reason) => passed_over.push((source, reason)),
        }
    }
    match profile() {
        Ok(zone) => Ok(PickedZone {
            zone,
            source: FROM_PROFILE,
            passed_over,
        }),
        Err(reason) => {
            passed_over.push((FROM_PROFILE, reason));
            let tried: Vec<String> = passed_over
                .iter()
                .map(|(source, reason)| format!("{source}: {reason}"))
                .collect();
            Err(format!(
                "no source gives a time zone ({}); give `time_zone`",
                tried.join("; ")
            ))
        }
    }
}

/// The zone one calendar listing reports. The value itself is never echoed.
/// Test: `a_failed_read_a_missing_zone_and_a_bad_zone_read_differently`.
pub fn listing_zone(listing: &Result<Value, BackendError>) -> Result<Tz, String> {
    let body = listing.as_ref().map_err(|e| format!("read failed: {e}"))?;
    named_zone(body.get("timeZone"), "the calendar was read but")
}

/// The owner profile's `timezone`, read from the profile file at `path`.
///
/// What: `None` is a host with no home directory. A file that cannot be read
/// or parsed is logged, and the reason given back carries no path.
/// Test: `each_profile_without_a_zone_says_why`.
pub fn profile_zone(path: Option<&Path>) -> Result<Tz, String> {
    let path = path.ok_or("no home directory resolves")?;
    let view = view_at(path).map_err(|e| match e {
        SettingsError::NotFound(_) => "no profile is set",
        other => {
            tracing::warn!(error = %other, "schedule_agenda: the owner profile was not read");
            "the profile could not be read"
        }
    })?;
    named_zone(view.get("timezone"), "the profile")
}

/// `value` as an IANA zone; `who` opens the reason when it is not one.
fn named_zone(value: Option<&Value>, who: &str) -> Result<Tz, String> {
    let name = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("{who} gives no time zone"))?;
    name.parse::<Tz>()
        .map_err(|_| format!("{who} gives a time zone that is not an IANA name"))
}

#[cfg(test)]
#[path = "agenda_zone_tests.rs"]
mod tests;
