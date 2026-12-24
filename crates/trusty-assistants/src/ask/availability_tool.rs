//! `calendar_availability`: free slots of a window as a read-only tool (#13773).
//!
//! Why: the model must ask for free slots, never compute them from a raw list.
//! What: reads the bound account's own calendar and, when set, the owner
//! calendar through [`CalendarBackend::list_events`] (the live backend lists
//! with `singleEvents=true` and follows every page), then runs
//! [`free_slots`]. A failed calendar read is reported as missing, never as
//! free time. Registered for every instance, with no `[grants]` row: it
//! writes nothing.
//! Test: `crate::ask::availability_tool::tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::availability::{AvailabilityRequest, CalendarRead, free_slots};
use super::calendar::STEERING_KEYS;
use super::conflicts::Source;
use super::gw_backend::{
    AccountSource, BoundAccount, CalendarBackend, LiveCalendar, account_refusal,
};
use crate::assistants::AssistantHome;

/// The tool's registered name.
pub const AVAILABILITY_TOOL_NAME: &str = "calendar_availability";

/// Every tool name [`register_availability`] registers.
pub const AVAILABILITY_TOOLS: &[&str] = &[AVAILABILITY_TOOL_NAME];

/// Longest window one call reads, in days.
const MAX_WINDOW_DAYS: i64 = 14;

/// Longest buffer or duration, in minutes (one day).
const MAX_MINUTES: i64 = 24 * 60;

/// Register the availability tool for `home`. Test: `register_availability_adds_exactly_the_named_tools`.
pub fn register_availability(registry: &mut ToolRegistry, home: &AssistantHome) {
    // #13773: reads only; no `[grants]` row, like the conflict read.
    registry.register(Arc::new(AvailabilityTool::new(
        AccountSource::for_home(home),
        Arc::new(LiveCalendar),
    )));
}

/// The availability tool. Test: `the_tool_lists_both_calendars_with_buffer_reach`.
pub struct AvailabilityTool {
    source: AccountSource,
    backend: Arc<dyn CalendarBackend>,
}

impl AvailabilityTool {
    /// A tool over an account source and a backend; touches nothing.
    pub fn new(source: AccountSource, backend: Arc<dyn CalendarBackend>) -> Self {
        Self { source, backend }
    }
}

/// Parsed tool arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct AvailabilityArgs {
    pub request: AvailabilityRequest,
    pub zone: Option<Tz>,
}

/// `{start, end, duration_minutes, buffer_before_minutes?, buffer_after_minutes?,
/// time_zone?}` validated before any call.
/// Test: `bad_tool_arguments_refuse_before_any_call`.
pub fn parse_args(args: &Value) -> Result<AvailabilityArgs, String> {
    if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
        return Err(format!(
            "`{key}` is not an argument: the calendars are set by the owner"
        ));
    }
    let instant = |key: &str| {
        let raw = args
            .get(key)
            .and_then(Value::as_str)
            .ok_or(format!("`{key}` is required, as RFC 3339 with an offset"))?;
        DateTime::parse_from_rfc3339(raw)
            .map(|t| t.with_timezone(&Utc))
            .map_err(|_| format!("`{key}` must be RFC 3339 with an offset"))
    };
    let minutes = |key: &str, required: bool| -> Result<Duration, String> {
        match args.get(key) {
            None if !required => Ok(Duration::zero()),
            None => Err(format!("`{key}` is required")),
            Some(v) => match v.as_i64() {
                Some(m) if (0..=MAX_MINUTES).contains(&m) => Ok(Duration::minutes(m)),
                _ => Err(format!("`{key}` must be whole minutes, 0 to {MAX_MINUTES}")),
            },
        }
    };
    let (window_start, window_end) = (instant("start")?, instant("end")?);
    if window_end - window_start > Duration::days(MAX_WINDOW_DAYS) {
        return Err(format!("the window is longer than {MAX_WINDOW_DAYS} days"));
    }
    let zone = match args.get("time_zone").and_then(Value::as_str) {
        None => None,
        Some(raw) => Some(
            raw.parse::<Tz>()
                .map_err(|_| "`time_zone` is not an IANA time zone")?,
        ),
    };
    Ok(AvailabilityArgs {
        request: AvailabilityRequest {
            window_start,
            window_end,
            duration: minutes("duration_minutes", true)?,
            buffer_before: minutes("buffer_before_minutes", false)?,
            buffer_after: minutes("buffer_after_minutes", false)?,
        },
        zone,
    })
}

impl AvailabilityTool {
    /// List the calendars over the window plus its buffer reach, then compute.
    async fn report(
        &self,
        account: &BoundAccount,
        args: &AvailabilityArgs,
    ) -> Result<Value, String> {
        let req = &args.request;
        // #13773: events just outside the window still cost their buffer.
        let min = (req.window_start - req.buffer_before).to_rfc3339();
        let max = (req.window_end + req.buffer_after).to_rfc3339();
        let who = account.identity.as_str();
        let mut calendars = vec![(Source::Own, account.own_calendar())];
        if let Some(owner) = account.owner_calendar() {
            calendars.push((Source::Owner, owner));
        }
        let mut listings = Vec::with_capacity(calendars.len());
        for (source, id) in calendars {
            listings.push((source, self.backend.list_events(who, id, &min, &max).await));
        }
        let reads: Vec<CalendarRead<'_>> = listings
            .iter()
            .map(|(source, listing)| CalendarRead {
                source: *source,
                listing,
            })
            .collect();
        let found = free_slots(req, &reads).map_err(|e| e.to_string())?;
        // #13773: the argument, then the own calendar's zone, then the owner's;
        // never a silent UTC.
        let listed_zone = listings.iter().find_map(|(_, listing)| {
            listing
                .as_ref()
                .ok()
                .and_then(|body| body.get("timeZone"))
                .and_then(Value::as_str)
                .and_then(|z| z.parse::<Tz>().ok())
        });
        let zone = args
            .zone
            .or(listed_zone)
            .ok_or("no calendar reports a time zone; give `time_zone`")?;
        let local = |t: DateTime<Utc>| t.with_timezone(&zone).to_rfc3339();
        let slots: Vec<Value> = found
            .slots
            .iter()
            .map(|s| {
                json!({"start": local(s.start), "end": local(s.end),
                       "latest_start": local(s.latest_start)})
            })
            .collect();
        let missing: Vec<Value> = found
            .missing
            .iter()
            .map(|m| json!({"calendar": m.source.as_str(), "reason": m.reason}))
            .collect();
        Ok(json!({
            "time_zone": zone.name(),
            "window_start": local(req.window_start), "window_end": local(req.window_end),
            "duration_minutes": req.duration.num_minutes(),
            "buffer_before_minutes": req.buffer_before.num_minutes(),
            "buffer_after_minutes": req.buffer_after.num_minutes(),
            "calendars": listings.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
            "complete": found.complete(),
            "slots": slots, "missing": missing,
            "busy_events": found.busy.len(), "all_day_events": found.all_day_events,
            "note": if found.complete() {
                "a meeting fits when it starts at or after a slot's start and at or before its \
                 latest_start; propose only such times"
            } else {
                "a calendar could not be read in full, so no time is confirmed free; say which"
            },
        }))
    }
}

#[async_trait]
impl ToolExecutor for AvailabilityTool {
    fn name(&self) -> &str {
        AVAILABILITY_TOOL_NAME
    }

    fn schema(&self) -> Value {
        let minutes = |what: &str| json!({"type": "integer", "minimum": 0, "maximum": MAX_MINUTES, "description": what});
        json!({
            "type": "function",
            "function": {
                "name": AVAILABILITY_TOOL_NAME,
                "description": "Free slots in a time window on this assistant's own calendar and \
                                the owner's calendar (when the owner set one), computed exactly, \
                                with recurring events expanded and busy all-day events blocking their whole days. Use it for any free-time or \
                                scheduling answer instead of working times out by hand. Buffers \
                                keep a slot clear of events before and after it; they do not apply \
                                at the window's start or end, so a slot may start exactly at \
                                `start` and end exactly at `end`. A calendar that could not be read \
                                is listed under `missing` and no slot is returned. Reads only.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "start": {"type": "string", "description": "Window start, RFC 3339 with offset."},
                        "end": {"type": "string", "description": "Window end, RFC 3339 with offset; at most 14 days after start."},
                        "duration_minutes": minutes("Meeting length in minutes."),
                        "buffer_before_minutes": minutes("Clear minutes required after the previous event; default 0."),
                        "buffer_after_minutes": minutes("Clear minutes required before the next event; default 0."),
                        "time_zone": {"type": "string", "description": "IANA zone for the times returned; default: the own calendar's zone, else the owner calendar's."}
                    },
                    "required": ["start", "end", "duration_minutes"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let parsed = match parse_args(&args) {
            Ok(parsed) => parsed,
            Err(cause) => return ToolResult::err(format!("{AVAILABILITY_TOOL_NAME}: {cause}")),
        };
        let account = match self.source.resolve().await {
            Ok(account) => account,
            Err(e) => return account_refusal(AVAILABILITY_TOOL_NAME, &e),
        };
        match self.report(&account, &parsed).await {
            Ok(report) => ToolResult::ok(report.to_string()),
            Err(cause) => ToolResult::err(format!("{AVAILABILITY_TOOL_NAME}: {cause}")),
        }
    }
}

#[cfg(test)]
#[path = "availability_tool_tests.rs"]
mod tests;
