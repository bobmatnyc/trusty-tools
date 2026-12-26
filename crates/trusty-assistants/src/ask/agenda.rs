//! One ordered agenda from calendar events, due tasks and plan runs (#13783).
//!
//! Why: the three stores sat apart, so the model joined them by hand and
//! moved times, invented durations and called a partial read complete.
//! What: [`calendar_items`], [`task_items`] and [`plan_items`] turn one
//! source's read into [`AgendaItem`]s inside a window `[start, end)`, each
//! with the reason it is missing or partial, if it is; [`order`] sorts the
//! joined list. No item carries an end the source did not give. Reads only.
//! Test: `crate::ask::agenda::tests` — the whole module.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::conflicts::{Source, day_bounds};
use super::gw_backend::BackendError;
use crate::plan::{Plan, PlanFold, PlanState, next_run};
use crate::tasks::{Principal, TaskFold, TaskStatus};

/// Most plan runs one plan contributes to one window.
pub const MAX_RUNS_PER_PLAN: usize = 50;

/// The window an agenda covers: `[start, end)`, shown in `zone`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub zone: Tz,
}

impl Window {
    /// Whether the instant `t` lies in `[start, end)`.
    pub fn holds(&self, t: DateTime<Utc>) -> bool {
        self.start <= t && t < self.end
    }

    /// Whether `[from, to)` overlaps the window; spans that only touch do not.
    pub fn overlaps(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
        from < self.end && self.start < to
    }

    /// The window's instants of local date `day`, or `None` past the calendar.
    fn day(&self, day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        day_bounds(day, self.zone)
    }
}

/// A point on the agenda: an instant, or a whole local date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    At(DateTime<Utc>),
    Day(NaiveDate),
}

/// Where an item came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemSource {
    /// A calendar event; `end` is the event's own end.
    Calendar { calendar: Source, end: When },
    /// A live task with a due date, from the list named here.
    Task { list: String, state: TaskStatus },
    /// One scheduled run of an active plan.
    PlanRun,
}

/// One agenda row. Test: `items_from_all_sources_sort_by_time_then_source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgendaItem {
    pub source: ItemSource,
    pub title: String,
    pub start: When,
}

impl AgendaItem {
    /// Sort key: start instant (a date at its local midnight), dates before
    /// times at the same instant, then calendar, task, plan, then title.
    fn key(&self, zone: Tz) -> (DateTime<Utc>, u8, u8, String) {
        let (at, dated) = match self.start {
            When::At(t) => (t, 1),
            When::Day(d) => (
                day_bounds(d, zone).map_or(DateTime::<Utc>::MIN_UTC, |b| b.0),
                0,
            ),
        };
        let rank = match self.source {
            ItemSource::Calendar { .. } => 0,
            ItemSource::Task { .. } => 1,
            ItemSource::PlanRun => 2,
        };
        (at, dated, rank, self.title.clone())
    }

    /// The row as the tool returns it; times in the window's zone. Only a
    /// calendar event has an end, because only it has one at its source.
    /// Test: `a_task_and_a_plan_run_carry_no_end`.
    pub fn to_json(&self, zone: Tz) -> Value {
        let show = |w: When| match w {
            When::At(t) => t.with_timezone(&zone).to_rfc3339(),
            When::Day(d) => d.to_string(),
        };
        match &self.source {
            ItemSource::Calendar { calendar, end } => {
                let mut row = json!({"source": "calendar", "calendar": calendar.as_str(),
                                     "title": self.title, "start": show(self.start)});
                // #13783: an all-day end date is exclusive; show the last day.
                let end = match (self.start, *end) {
                    (When::Day(_), When::Day(d)) => When::Day(d.pred_opt().unwrap_or(d)),
                    (_, e) => e,
                };
                row["end"] = json!(show(end));
                row["all_day"] = json!(matches!(self.start, When::Day(_)));
                row
            }
            ItemSource::Task { list, state } => json!({"source": "task", "list": list,
                "title": self.title, "due": show(self.start), "state": state.as_str()}),
            ItemSource::PlanRun => {
                json!({"source": "plan_run", "title": self.title, "at": show(self.start)})
            }
        }
    }
}

/// Sort `items` into agenda order. Test: `items_from_all_sources_sort_by_time_then_source`.
pub fn order(items: &mut [AgendaItem], zone: Tz) {
    items.sort_by_cached_key(|item| item.key(zone));
}

/// What one source read gave: its items in the window, and why it is
/// missing or partial when it is (`None`: read in full).
pub type SourceRead = (Vec<AgendaItem>, Option<String>);

/// The events of one `list_events` body that overlap the window.
///
/// What: a failed read, a body with no `items`, or no body is missing. A
/// `nextPageToken`, an unexpanded series row or an unreadable row makes the
/// source partial: the readable rows are kept and the reason is given.
/// Cancelled rows and rows this account declined are not on the agenda.
/// Test: `a_partial_calendar_keeps_its_rows_and_is_named`,
/// `window_edges_are_start_inclusive_end_exclusive`.
pub fn calendar_items(
    calendar: Source,
    listing: &Result<Value, BackendError>,
    window: &Window,
) -> SourceRead {
    let body = match listing {
        Ok(body) => body,
        Err(e) => return (Vec::new(), Some(format!("read failed: {e}"))),
    };
    let Some(rows) = body.get("items").and_then(Value::as_array) else {
        return (Vec::new(), Some("the list has no items".to_string()));
    };
    let mut partial = body
        .get("nextPageToken")
        .map(|_| "the list is partial (nextPageToken)".to_string());
    let mut items = Vec::new();
    for row in rows {
        if row.get("recurrence").is_some() {
            partial = Some("an unexpanded recurring series".to_string());
            continue;
        }
        match event_span(row, window) {
            Some(Some((start, end))) => items.push(AgendaItem {
                source: ItemSource::Calendar { calendar, end },
                title: text_of(row, "summary").unwrap_or("(no title)").to_string(),
                start,
            }),
            Some(None) => {}
            None => partial = Some("an event has no readable start and end".to_string()),
        }
    }
    (items, partial)
}

/// `None`: unreadable. `Some(None)`: not on the agenda (cancelled, declined,
/// outside the window). `Some(Some(..))`: its start and end.
fn event_span(row: &Value, window: &Window) -> Option<Option<(When, When)>> {
    let declined = row
        .get("attendees")
        .and_then(Value::as_array)
        .is_some_and(|all| {
            all.iter().any(|a| {
                a.get("self").and_then(Value::as_bool) == Some(true)
                    && text_of(a, "responseStatus") == Some("declined")
            })
        });
    if text_of(row, "status") == Some("cancelled") || declined {
        return Some(None);
    }
    let at = |key: &str, kind: &str| row.get(key).and_then(|v| text_of(v, kind));
    if let (Some(s), Some(e)) = (at("start", "date"), at("end", "date")) {
        let (s, e) = (s.parse::<NaiveDate>().ok()?, e.parse::<NaiveDate>().ok()?);
        let (from, to) = (window.day(s)?.0, window.day(e)?.0);
        return Some(
            window
                .overlaps(from, to)
                .then_some((When::Day(s), When::Day(e))),
        );
    }
    let instant = |key: &str| {
        at(key, "dateTime")
            .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let (s, e) = (instant("start")?, instant("end")?);
    if e < s {
        return None;
    }
    Some(window.overlaps(s, e).then_some((When::At(s), When::At(e))))
}

/// Live tasks `viewer` can read whose due date falls in the window.
///
/// What: a date-only due counts when its local day overlaps the window; an
/// RFC 3339 due when its instant is in `[start, end)`. A due value neither
/// form parses makes the source partial. Done and cancelled tasks, undated
/// tasks and lists `viewer` cannot read never appear.
/// Test: `only_readable_live_tasks_due_in_the_window_appear`,
/// `window_edges_are_start_inclusive_end_exclusive`.
pub fn task_items(fold: &TaskFold, viewer: &Principal, window: &Window) -> SourceRead {
    let mut partial = None;
    let mut items = Vec::new();
    for list in fold.visible_lists(viewer) {
        for task in fold.tasks_in(&list.id) {
            let Some(due) = task.due.as_deref().filter(|_| task.state.is_live()) else {
                continue;
            };
            let start = match parse_due(due) {
                Some(start) => start,
                None => {
                    partial = Some(format!("a task has an unreadable due date `{due}`"));
                    continue;
                }
            };
            let inside = match start {
                When::At(t) => window.holds(t),
                When::Day(d) => window.day(d).is_some_and(|(a, b)| window.overlaps(a, b)),
            };
            if inside {
                items.push(AgendaItem {
                    source: ItemSource::Task {
                        list: list.name.clone(),
                        state: task.state,
                    },
                    title: task.title.clone(),
                    start,
                });
            }
        }
    }
    (items, partial)
}

/// A stored due value: `YYYY-MM-DD` as a date, RFC 3339 as an instant.
fn parse_due(due: &str) -> Option<When> {
    NaiveDate::parse_from_str(due, "%Y-%m-%d")
        .map(When::Day)
        .ok()
        .or_else(|| {
            DateTime::parse_from_rfc3339(due)
                .ok()
                .map(|t| When::At(t.with_timezone(&Utc)))
        })
}

/// The runs of active plans in the window, from each plan's stored next run.
///
/// What: a paused, complete, missed or deleted plan has no runs. The first
/// run is the stored `next_run` when it is in or after the window start
/// (slots before it will not run), else the first rule slot at or after the
/// start; later runs follow [`next_run`]. At most [`MAX_RUNS_PER_PLAN`] per
/// plan: more, or a rule that cannot be evaluated, makes the source partial.
/// Test: `a_daily_plan_lists_each_run_in_the_window`,
/// `window_edges_are_start_inclusive_end_exclusive`.
pub fn plan_items(fold: &PlanFold, window: &Window) -> SourceRead {
    let mut partial = None;
    let mut items = Vec::new();
    // #12800: a check that runs every 15 minutes is no agenda entry.
    let shown = |p: &&Plan| p.state == PlanState::Active && p.check.is_none();
    for plan in fold.live().filter(shown) {
        let Some(stored) = plan.next_run else {
            continue;
        };
        let schedule = plan.schedule().ok();
        if schedule.is_none() && stored < window.end {
            partial = Some(format!("plan `{}` has an unreadable rule", plan.title));
        }
        let mut slot = if stored >= window.start {
            Some(stored)
        } else {
            let before = window.start - chrono::Duration::nanoseconds(1);
            schedule.as_ref().and_then(|s| next_run(s, before))
        };
        let mut count = 0;
        while let Some(t) = slot.filter(|t| *t < window.end) {
            if count == MAX_RUNS_PER_PLAN {
                partial = Some(format!(
                    "plan `{}` runs more than {MAX_RUNS_PER_PLAN} times in the window",
                    plan.title
                ));
                break;
            }
            items.push(AgendaItem {
                source: ItemSource::PlanRun,
                title: plan.title.clone(),
                start: When::At(t),
            });
            count += 1;
            slot = schedule.as_ref().and_then(|s| next_run(s, t));
        }
    }
    (items, partial)
}

/// The string field `key` of `value`.
fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
#[path = "agenda_tests.rs"]
mod tests;
