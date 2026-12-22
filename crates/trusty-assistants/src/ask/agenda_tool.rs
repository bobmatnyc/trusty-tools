//! `schedule_agenda`: calendar events, due tasks and plan runs as one read-only tool
//! (#13783).
//!
//! Why: an assistant must answer "what's on today?" from one computed list,
//! and must say which store it could not read instead of calling the list
//! complete or a source empty.
//! What: reads the bound account's own calendar and, when set, the owner
//! calendar through [`CalendarBackend::list_events`] (the read
//! `calendar_availability` uses), the native task lists as the turn's fixed
//! viewer, and the plan store; joins them with [`super::agenda`]. Each
//! source that fails, or is read only in part, is listed under `missing`
//! and `complete` is false. Times are shown in the `time_zone` argument,
//! else the own calendar's zone, else the owner calendar's; with none known
//! the call is refused, never answered in UTC. Task lists and plans are read only on the owner
//! channel, like `task_lists`. Registered for every instance with no
//! `[grants]` row: it writes nothing.
//! Test: `crate::ask::agenda_tool::tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::agenda::{
    AgendaItem, SourceRead, Window, calendar_items, order, plan_items, task_items,
};
use super::conflicts::Source;
use super::gw_backend::{AccountSource, CalendarBackend, LiveCalendar};
use crate::assistants::AssistantHome;
use crate::plan::PlanStore;
use crate::tasks::{Principal, TaskStore};

/// The tool's registered name.
pub const AGENDA_TOOL_NAME: &str = "schedule_agenda";

/// Every tool name [`register_agenda`] registers.
pub const AGENDA_TOOLS: &[&str] = &[AGENDA_TOOL_NAME];

/// Longest window one call reads, in days.
const MAX_WINDOW_DAYS: i64 = 14;

/// Most rows one answer returns; more makes the answer incomplete.
pub const MAX_ITEMS: usize = 100;

/// Why the task lists and plans are not read off the owner channel.
pub const OWNER_ONLY: &str = "read only when the owner asks directly";

/// Arguments that would pick whose calendar, lists or plans are read.
const STEERING_KEYS: &[&str] = &[
    "account",
    "calendar_id",
    "calendarId",
    "calendar",
    "user",
    "principal",
    "owner",
    "as",
    "list",
];

/// Register the agenda tool for `home`, reading tasks and plans as `viewer`.
/// Test: `register_agenda_adds_exactly_the_named_tools`.
pub fn register_agenda(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    viewer: Option<Principal>,
) {
    // #13783: reads only; no `[grants]` row, like `calendar_availability`.
    registry.register(Arc::new(AgendaTool {
        source: AccountSource::for_home(home),
        backend: Arc::new(LiveCalendar),
        tasks: TaskStore::for_home(home),
        plans: PlanStore::for_home(home),
        viewer,
    }));
}

/// The agenda tool. Test: `all_three_sources_join_in_time_order`.
pub struct AgendaTool {
    source: AccountSource,
    backend: Arc<dyn CalendarBackend>,
    tasks: TaskStore,
    plans: PlanStore,
    /// `None`: the turn is off the owner channel; tasks and plans are missing.
    viewer: Option<Principal>,
}

/// A parsed call: window start, window end, and the zone asked for.
pub type AgendaArgs = (DateTime<Utc>, DateTime<Utc>, Option<Tz>);

/// `{start, end, time_zone?}`, validated before any read.
/// Test: `bad_arguments_refuse_before_any_read`.
pub fn parse_args(args: &Value) -> Result<AgendaArgs, String> {
    if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
        return Err(format!(
            "`{key}` is not an argument: the calendars, lists and plans are fixed"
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
    let (start, end) = (instant("start")?, instant("end")?);
    if end <= start {
        return Err("the window must end after it starts".to_string());
    }
    if end - start > Duration::days(MAX_WINDOW_DAYS) {
        return Err(format!("the window is longer than {MAX_WINDOW_DAYS} days"));
    }
    let zone = match args.get("time_zone").and_then(Value::as_str) {
        None => None,
        Some(raw) => Some(
            raw.parse::<Tz>()
                .map_err(|_| "`time_zone` is not an IANA time zone")?,
        ),
    };
    Ok((start, end, zone))
}

impl AgendaTool {
    /// Read every source over `[start, end)` and join them; a source that
    /// cannot be read is named under `missing`. Refuses only when no zone is
    /// known: not given, and reported by neither calendar.
    async fn report(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        zone: Option<Tz>,
    ) -> Result<Value, String> {
        let mut missing: Vec<Value> = Vec::new();
        let mut read: Vec<&str> = Vec::new();
        let mut note =
            |source: &'static str, reason: Option<String>, read: &mut Vec<&str>| match reason {
                None => read.push(source),
                Some(reason) => missing.push(json!({"source": source, "reason": reason})),
            };
        // #13783: the calendar read `calendar_availability` uses, own then owner.
        let mut listings = Vec::new();
        match self.source.resolve().await {
            Ok(account) => {
                let (min, max) = (start.to_rfc3339(), end.to_rfc3339());
                let who = account.identity.as_str();
                let mut calendars = vec![(Source::Own, account.own_calendar())];
                if let Some(owner) = account.owner_calendar() {
                    calendars.push((Source::Owner, owner));
                }
                for (source, id) in calendars {
                    listings.push((source, self.backend.list_events(who, id, &min, &max).await));
                }
            }
            Err(e) => note(
                "calendar",
                Some(format!("no usable Google account: {e}")),
                &mut read,
            ),
        }
        // #13783: the argument, then the own calendar's zone, then the owner's;
        // never a silent UTC, which would put date-only items on the wrong day.
        let listed_zone = listings.iter().find_map(|(_, listing)| {
            listing
                .as_ref()
                .ok()
                .and_then(|body| body.get("timeZone"))
                .and_then(Value::as_str)
                .and_then(|z| z.parse::<Tz>().ok())
        });
        let zone = zone
            .or(listed_zone)
            .ok_or("no calendar reports a time zone; give `time_zone`")?;
        let window = Window { start, end, zone };
        let mut items: Vec<AgendaItem> = Vec::new();
        for (source, listing) in &listings {
            let (rows, reason) = calendar_items(*source, listing, &window);
            items.extend(rows);
            let label = match source {
                Source::Own => "calendar:own",
                Source::Owner => "calendar:owner",
            };
            note(label, reason, &mut read);
        }
        let (rows, reason) = self.read_tasks(&window).await;
        items.extend(rows);
        note("tasks", reason, &mut read);
        let (rows, reason) = self.read_plans(&window).await;
        items.extend(rows);
        note("plans", reason, &mut read);
        order(&mut items, window.zone);
        let dropped = items.len().saturating_sub(MAX_ITEMS);
        items.truncate(MAX_ITEMS);
        let complete = missing.is_empty() && dropped == 0;
        let local = |t: DateTime<Utc>| t.with_timezone(&window.zone).to_rfc3339();
        Ok(json!({
            "time_zone": window.zone.name(),
            "window_start": local(start), "window_end": local(end),
            "complete": complete,
            "sources_read": read, "missing": missing,
            "items": items.iter().map(|i| i.to_json(window.zone)).collect::<Vec<_>>(),
            "items_left_out": dropped,
            "note": if complete {
                "every source was read in full; give each time exactly as listed, and no end \
                 or duration where an item has none"
            } else {
                "the agenda is NOT complete: name each source under `missing` as not read, \
                 never as empty; give each time exactly as listed"
            },
        }))
    }

    /// The live tasks due in the window, or why the lists were not read.
    async fn read_tasks(&self, window: &Window) -> SourceRead {
        let Some(viewer) = self.viewer.clone() else {
            return (Vec::new(), Some(format!("task lists are {OWNER_ONLY}")));
        };
        let store = self.tasks.clone();
        let window = *window;
        // #13783: the same unlocked fold `task_lists` reads.
        let read = tokio::task::spawn_blocking(move || {
            store
                .fold()
                .map(|fold| task_items(&fold, &viewer, &window))
                .map_err(|e| e.to_string())
        })
        .await;
        match read {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => (Vec::new(), Some(format!("read failed: {e}"))),
            Err(e) => (Vec::new(), Some(format!("read failed: {e}"))),
        }
    }

    /// The plan runs in the window, or why the plans were not read.
    async fn read_plans(&self, window: &Window) -> SourceRead {
        if self.viewer.is_none() {
            return (Vec::new(), Some(format!("plans are {OWNER_ONLY}")));
        }
        match self.plans.fold().await {
            Ok(fold) => plan_items(&fold, window),
            Err(e) => (Vec::new(), Some(format!("read failed: {e}"))),
        }
    }
}

#[async_trait]
impl ToolExecutor for AgendaTool {
    fn name(&self) -> &str {
        AGENDA_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": AGENDA_TOOL_NAME,
                "description": "One agenda for a time window, in time order: events on this \
                                assistant's own calendar and the owner's calendar (when set), \
                                live tasks due in the window, and the runs of active plans. \
                                Each item names its source. Events have a start and end; a task \
                                has only a due date or time and a plan run only a time, so give \
                                them no end or duration. A source that could not be read is \
                                listed under `missing` and `complete` is false: say it was not \
                                read, never that it is empty. Reads only.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "start": {"type": "string", "description": "Window start, RFC 3339 with offset (included)."},
                        "end": {"type": "string", "description": "Window end, RFC 3339 with offset (excluded); at most 14 days after start."},
                        "time_zone": {"type": "string", "description": "IANA zone for the times returned; default: the own calendar's zone, else the owner calendar's."}
                    },
                    "required": ["start", "end"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        match parse_args(&args) {
            Ok((start, end, zone)) => match self.report(start, end, zone).await {
                Ok(report) => ToolResult::ok(report.to_string()),
                Err(cause) => ToolResult::err(format!("{AGENDA_TOOL_NAME}: {cause}")),
            },
            Err(cause) => ToolResult::err(format!("{AGENDA_TOOL_NAME}: {cause}")),
        }
    }
}

#[cfg(test)]
#[path = "agenda_tool_tests.rs"]
mod tests;
