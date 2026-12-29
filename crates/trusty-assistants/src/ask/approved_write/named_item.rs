//! The title of the event or task that a proposed write names only by its id.
//!
//! Why: the owner knows an event or a task by its title, not by its id.
//! What: when the delete of an event or a task, or the change of an event,
//! is proposed, [`ItemReader`] reads the item as the bound
//! account and the [`NamedItem`] is stored with the action. The approval
//! covers it (`sealed_text`); the dialog (`request_line`), the review
//! (`review_lines`) and the pending answer (`proposal_item`) show it. A
//! read that fails or takes longer than `READ_LIMIT` is stored as failed.
//! The facts are for display only: the run gets the stored arguments.
//! Test: `crate::ask::tests::approval_item_tests` — the whole module.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::classes::{WriteClass, class_now_for};
use super::store::StoredAction;
use crate::ask::approval::payload_hash;
use crate::ask::approval::prompt::{codes, named_line, series_start, span};
use crate::ask::archive_eligibility::FactsCheck;
use crate::ask::calendar::{self, CALENDAR_TOOL_NAME, CalendarRequest};
use crate::ask::gw_backend::{
    AccountSource, CalendarBackend, LiveCalendar, LiveTasks, TasksBackend,
};
use crate::ask::tasks::{self, TASKS_TOOL_NAME, TasksRequest};
use crate::ask::tools::gmail_archive;
use crate::assistants::AssistantHome;

/// The longest a proposal waits for the read of its item.
pub(crate) const READ_LIMIT: Duration = Duration::from_secs(5);

/// What an event id names: a write on a series touches every date of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// One event that does not repeat.
    Single,
    /// A series as a whole; its time is that of its first date.
    Series,
    /// One date of a series.
    OneDate,
}

/// What code read of the item when the action was proposed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NamedItem {
    /// The read failed; the other facts are empty.
    #[serde(default)]
    pub failed: bool,
    /// Its title; `None` when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Which kind of event it is; `None` for a task, and for an event stored
    /// without it: then it is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<EventKind>,
    /// The start and end of an event, as Google sent them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// The guests of an event to delete, without the account itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guests: Vec<String>,
    /// `digest` when the action was proposed.
    pub sha256: String,
}

impl NamedItem {
    /// The hash of these facts and of the arguments they were read for.
    /// A kind that is not known adds nothing, so a line without one still reads.
    /// Test: `crate::ask::tests::approval_item_tests::the_hash_covers_the_series_mark`.
    pub(crate) fn digest(&self, args_sha256: &str) -> String {
        let mut facts = json!({
            "args_sha256": args_sha256, "failed": self.failed, "title": self.title,
            "start": self.start, "end": self.end, "guests": self.guests,
        });
        if let Some(kind) = self.kind {
            facts["kind"] = json!(kind);
        }
        payload_hash(&facts)
    }

    /// What the action is on, in words; `None` for a single event and a task.
    fn applies_to(&self) -> Option<&'static str> {
        match self.kind {
            Some(EventKind::Series) => Some("the whole series"),
            Some(EventKind::OneDate) => Some("one date of the series"),
            Some(EventKind::Single) => None,
            // Only an event has a time.
            None => self
                .start
                .as_ref()
                .map(|_| "one event or a whole series, not known which"),
        }
    }
}

/// The item a call names only by its id.
enum Wanted {
    /// An event, and whether its guests are recorded too.
    Event {
        id: String,
        guests: bool,
    },
    Task {
        id: String,
    },
}

/// The item `args` name by id, for a delete or for the change of an event;
/// `None` for any other call.
fn wanted(tool: &str, args: &Value) -> Option<Wanted> {
    if tool == TASKS_TOOL_NAME {
        return match tasks::parse_request(args).ok()? {
            TasksRequest::Delete { task_id } => Some(Wanted::Task { id: task_id }),
            _ => None,
        };
    }
    if tool != CALENDAR_TOOL_NAME {
        return None;
    }
    match calendar::parse_request(args).ok()? {
        CalendarRequest::Delete { event_id } => Some(Wanted::Event {
            id: event_id,
            guests: true,
        }),
        CalendarRequest::Update { event_id, .. } => Some(Wanted::Event {
            id: event_id,
            guests: false,
        }),
        _ => None,
    }
}

/// Reads items as the assistant's own bound account. Never writes.
pub struct ItemReader {
    source: AccountSource,
    calendar: Arc<dyn CalendarBackend>,
    tasks: Arc<dyn TasksBackend>,
}

impl ItemReader {
    /// A reader over an account source and the two backends.
    pub fn new(
        source: AccountSource,
        calendar: Arc<dyn CalendarBackend>,
        tasks: Arc<dyn TasksBackend>,
    ) -> Self {
        Self {
            source,
            calendar,
            tasks,
        }
    }

    /// The live reader for `home`, over the clients its own tools use.
    pub fn live(home: &AssistantHome) -> Self {
        let source = AccountSource::for_home(home);
        Self::new(source, Arc::new(LiveCalendar), Arc::new(LiveTasks))
    }

    /// The facts to store with a call of `tool` proposed as `account`; `None`
    /// when the call names no item by its id alone.
    ///
    /// What: one read, at most `READ_LIMIT` long. Any failure is stored as
    /// `failed` and its text is dropped.
    /// Test: `crate::ask::tests::approval_item_tests::a_failed_read_is_said_without_its_reason`,
    /// `crate::ask::tests::approval_item_tests::a_slow_read_ends_at_the_limit`.
    pub async fn read(
        &self,
        tool: &str,
        args: &Value,
        account: Option<&str>,
    ) -> Option<FactsCheck> {
        let wanted = wanted(tool, args)?;
        let found = tokio::time::timeout(READ_LIMIT, self.look_up(&wanted, account)).await;
        let mut item = found.ok().flatten().unwrap_or_else(|| NamedItem {
            failed: true,
            ..NamedItem::default()
        });
        item.sha256 = item.digest(&payload_hash(args));
        Some(FactsCheck {
            account: account.unwrap_or_default().to_string(),
            digests: BTreeMap::new(),
            shown: BTreeMap::new(),
            item: Some(item),
        })
    }

    /// One read of the item; `None` when it fails, when the bound account is
    /// not `account`, or when the answer is not that item with its time.
    async fn look_up(&self, wanted: &Wanted, account: Option<&str>) -> Option<NamedItem> {
        let bound = self.source.resolve().await.ok()?;
        let who = bound.identity.as_str();
        if account != Some(who) {
            return None;
        }
        match wanted {
            Wanted::Event { id, guests } => {
                let calendar = bound.own_calendar();
                let event = self.calendar.get_event(who, calendar, id).await.ok()?;
                // A cancelled event is in no listing, so it is not shown.
                if event["id"] != id.as_str() || event["status"] == "cancelled" {
                    return None;
                }
                event_facts(&event, *guests)
            }
            Wanted::Task { id } => {
                let list = bound.own_task_list();
                let body = self.tasks.list_tasks(who, list).await.ok()?;
                let mut tasks = body["items"].as_array()?.iter();
                let task = tasks.find(|task| task["id"] == id.as_str())?;
                Some(NamedItem {
                    title: text(&task["title"]),
                    ..NamedItem::default()
                })
            }
        }
    }
}

/// `value` when it is a string that is not blank.
fn text(value: &Value) -> Option<String> {
    let text = value.as_str().filter(|text| !text.trim().is_empty())?;
    Some(text.to_string())
}

/// Whether `event` is a series, one date of one, or a single event.
///
/// What: Google sends `recurrence` on a series only and `recurringEventId` on
/// one of its dates only; a `recurrence` of any shape but an empty one counts.
/// Test: `crate::ask::tests::approval_item_tests::a_series_is_named_as_the_whole_series`,
/// `crate::ask::tests::approval_item_tests::one_date_of_a_series_is_named_when_there_is_room`.
fn kind_of(event: &Value) -> EventKind {
    let repeats = match &event["recurrence"] {
        Value::Null => false,
        Value::Array(rules) => !rules.is_empty(),
        _ => true,
    };
    if repeats {
        EventKind::Series
    } else if text(&event["recurringEventId"]).is_some() {
        EventKind::OneDate
    } else {
        EventKind::Single
    }
}

/// The title, kind and time of `event`, and its `guests` when asked; `None`
/// when its time cannot be shown.
/// Test: `crate::ask::tests::approval_item_tests::an_all_day_event_shows_its_dates`.
fn event_facts(event: &Value, guests: bool) -> Option<NamedItem> {
    let at = |key: &str| text(&event[key]["dateTime"]).or_else(|| text(&event[key]["date"]));
    let (start, end) = (at("start")?, at("end")?);
    span(&start, &end).ok()?;
    let invited = event["attendees"].as_array().into_iter().flatten();
    // A guest without an address still counts.
    let address = |guest: &Value| text(&guest["email"]).unwrap_or_else(|| "no address".into());
    Some(NamedItem {
        title: text(&event["summary"]),
        kind: Some(kind_of(event)),
        start: Some(start),
        end: Some(end),
        guests: invited
            .filter(|guest| guests && guest["self"] != true)
            .map(address)
            .collect(),
        ..NamedItem::default()
    })
}

/// The item stored with `action`; `Err` when its facts are not the ones read
/// for these arguments.
fn stored_item(action: &StoredAction) -> Result<Option<&NamedItem>, String> {
    let item = action.facts_check.as_ref().and_then(|c| c.item.as_ref());
    if item.is_some_and(|item| item.sha256 != item.digest(&action.args_sha256)) {
        return Err("the stored facts do not match the action".into());
    }
    Ok(item)
}

/// The presence dialog's line for `action`, or why its facts cannot be shown.
/// Test: `crate::ask::tests::approval_item_tests::a_changed_title_is_refused_before_the_prompt`.
pub(super) fn request_line(action: &StoredAction) -> Result<String, String> {
    named_line(&action.tool, &action.args, stored_item(action)?)
}

/// The text the proof seals: the tool, the hash of the exact arguments and,
/// when an item is stored, the hash of its facts.
/// Test: `crate::ask::tests::approval_item_tests::the_approval_covers_the_stored_title`.
pub(crate) fn sealed_text(action: &StoredAction) -> String {
    let mut text = format!("tool: {}\nargs_sha256: {}", action.tool, action.args_sha256);
    let item = action.facts_check.as_ref().and_then(|c| c.item.as_ref());
    if let Some(item) = item {
        text.push_str(&format!(
            "\nitem_sha256: {}",
            item.digest(&action.args_sha256)
        ));
    }
    text
}

/// The facts the review of `action` prints after its arguments: the messages
/// of an archive, or the item read at the proposal; empty for any other.
/// Test: `crate::ask::tests::approval_item_tests::the_review_and_the_answer_show_the_title`.
pub(super) fn review_lines(action: &StoredAction) -> String {
    let item = match stored_item(action) {
        Ok(None) => return gmail_archive::review_lines(action),
        Ok(Some(item)) => item,
        Err(why) => return format!("{why}\n"),
    };
    if item.failed {
        return "its title could not be read\n".to_string();
    }
    let mut out = String::new();
    if let Some(what) = item.applies_to() {
        out.push_str(&format!("applies to: {what}\n"));
    }
    match item.title.as_deref().map(codes) {
        Some(title) => out.push_str(&format!("title: \"{title}\"\n")),
        None => out.push_str("title: none\n"),
    }
    if let Some(time) = item_time(item) {
        out.push_str(&format!("time when proposed: {time}\n"));
    }
    for guest in &item.guests {
        out.push_str(&format!("guest: {}\n", codes(guest)));
    }
    out
}

/// The time of an event as it was read, for a series since when it runs;
/// `None` for a task.
fn item_time(item: &NamedItem) -> Option<String> {
    if item.kind == Some(EventKind::Series) {
        return series_start(item)
            .ok()
            .map(|start| format!("since {start}"));
    }
    span(item.start.as_deref()?, item.end.as_deref()?).ok()
}

/// The `item` of the pending answer: the title and time read for `action`,
/// and whether it is on a series or one date of it.
///
/// What: no guests, and nothing at all while the assistant's own listing is
/// not free to it.
/// Test: `crate::ask::tests::approval_item_tests::the_review_and_the_answer_show_the_title`,
/// `crate::ask::tests::approval_item_tests::the_answer_tells_no_more_than_a_listing`.
pub(super) fn proposal_item(home: &AssistantHome, action: &StoredAction) -> Option<Value> {
    let item = stored_item(action).ok()??;
    if class_now_for(home, &action.tool, &json!({"action": "list"})) != WriteClass::Free {
        return None;
    }
    if item.failed {
        return Some(json!({"title": null, "note": "its title could not be read"}));
    }
    let title = item.title.as_deref().map(codes);
    let mut out = json!({"title": title});
    if let Some(what) = item.applies_to() {
        out["applies_to"] = json!(what);
    }
    if let Some(time) = item_time(item) {
        out["time"] = json!(time);
    }
    Some(out)
}
