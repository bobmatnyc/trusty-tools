//! `owner_event_reschedule`: move one existing event on the OWNER's calendar
//! to a new start and end, as a conflict resolution, only with the owner's
//! yes for that one change (#12453).
//!
//! Why: the owner's goal — "the assistant changes the owner's events only
//! after an explicit yes in the thread". Reads need no approval; a write
//! outside the assistant's own calendar needs permission for that one action.
//! What: [`OwnerEventTool`] takes exactly `event_id`, `start`, `end` and, on
//! the second call, `approval_id` ([`parse_request`]). There is no action
//! argument, so the one write it can make is a start and end patch of one
//! event: no create, delete, response, attendee, title or description change.
//! The account and the calendar come only from the bound `[gworkspace]` table
//! (`owner_calendar`), with no fallback. Each call reads the event and refuses
//! one with another person on it, an all-day one or a recurring one
//! ([`check_event`]); then it proposes, or with the owner's yes as the latest
//! owner turn it writes through `crate::ask::approval` and reads the event
//! back ([`verdict`]).
//! Unwired: no `register_*` function exists, and no tool list, CLI command,
//! daemon or console route names [`OWNER_EVENT_TOOL_NAME`]; wiring waits for
//! an owner ruling on the scope.
//! Test: `crate::ask::owner_event::tests` — the whole module.

// #12453: unwired until the owner names the scope

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Timelike, Utc};
use serde_json::{Map, Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::approval::{ApprovalCtx, ApprovalError, AskTurn, PendingAction, permission, propose};
use super::calendar::STEERING_KEYS;
use super::gw_backend::{
    AccountSource, BackendError, CalendarBackend, account_refusal, backend_refusal,
};
use super::workspace_edit::{GateScope, write_not_applied};

/// The tool's name, for the day it is wired.
pub const OWNER_EVENT_TOOL_NAME: &str = "owner_event_reschedule";

/// Gate kind of a reschedule. Fixed; never taken from the model.
pub const KIND_OWNER_EVENT_RESCHEDULE: &str = "owner_event.reschedule";

/// The only argument keys the tool reads; any other key is refused.
const ARG_KEYS: &[&str] = &["event_id", "start", "end", "approval_id"];

/// One validated request: move `event_id` to `start`..`end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reschedule {
    pub event_id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub approval_id: Option<String>,
}

/// The event as read before the change: its title and current times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentEvent {
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// Why a reschedule was refused before any write.
///
/// Why: #12453 — each refusal names its cause, and none sends a write.
/// What: every variant means nothing was changed.
/// Test: `an_event_with_another_person_is_refused_and_not_changed`,
/// `an_all_day_event_is_refused_and_not_changed`,
/// `a_recurring_event_is_refused_and_not_changed`,
/// `a_missing_or_invalid_owner_calendar_refuses_before_any_call`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OwnerEventRefusal {
    /// The `[gworkspace]` table names no owner calendar.
    #[error(
        "no owner calendar is bound: `[gworkspace] owner_calendar` is not set in this \
         assistant's config.toml"
    )]
    NoOwnerCalendar,
    /// Someone other than the owner is on the event.
    #[error("the event has another person on it ({who}), so a change could notify them")]
    OtherPerson { who: &'static str },
    /// The event is all-day.
    #[error("the event is all-day; only a timed event is moved")]
    AllDay,
    /// The event is a series or an instance of one.
    #[error(
        "the event is recurring (a series or an instance of one); only a single event is moved"
    )]
    Recurring,
    /// Google gave no start or end time this tool can read.
    #[error("Google gave no start and end time for the event")]
    NoTimes,
}

/// An id of 1..=`max` characters of `[A-Za-z0-9_-]`, so it cannot add a path.
fn is_token(id: &str, max: usize) -> bool {
    (1..=max).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// A required RFC 3339 time with an offset, whole seconds, as UTC.
fn time(args: &Value, key: &str) -> Result<DateTime<Utc>, String> {
    let raw = text(args, key).ok_or_else(|| format!("`{key}` is required"))?;
    let at = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| format!("`{key}` is not an RFC 3339 time with an offset"))?;
    if at.nanosecond() != 0 {
        return Err(format!("`{key}` must be whole seconds"));
    }
    Ok(at.with_timezone(&Utc))
}

/// A time as the tool writes and shows it: RFC 3339, UTC, whole seconds.
fn rfc(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Validate `args` into one request, before any account, gate or backend call.
///
/// Why: #12453 — the request shape itself must make a create, delete,
/// response, attendee, title or description change impossible.
/// What: refuses any `STEERING_KEYS` key, then any key outside `event_id`,
/// `start`, `end` and `approval_id`; `event_id` is 1..=1024 of
/// `[A-Za-z0-9_-]`; `start` and `end` are RFC 3339 with an offset, whole
/// seconds, `end` after `start`.
/// Test: `the_request_shape_admits_only_a_start_and_end_change`.
pub fn parse_request(args: &Value) -> Result<Reschedule, String> {
    if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
        return Err(format!(
            "`{key}` is not an argument: the account and the owner calendar come only \
             from this assistant's binding"
        ));
    }
    let map = args.as_object().ok_or("arguments must be an object")?;
    if let Some(key) = map.keys().find(|k| !ARG_KEYS.contains(&k.as_str())) {
        return Err(format!(
            "`{key}` is not an argument: this tool only moves one event's start and end"
        ));
    }
    let event_id = text(args, "event_id").ok_or("`event_id` is required")?;
    if !is_token(event_id, 1024) {
        return Err("`event_id` is not an event id".into());
    }
    let start = time(args, "start")?;
    let end = time(args, "end")?;
    if end <= start {
        return Err("`end` must be after `start`".into());
    }
    let approval_id = match map.get("approval_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if is_token(id, 64) => Some(id.clone()),
        Some(_) => return Err("`approval_id` is not an approval id".into()),
    };
    Ok(Reschedule {
        event_id: event_id.to_string(),
        start,
        end,
        approval_id,
    })
}

/// Whether `person` (an organizer or attendee) is the owner calendar: Google
/// marks the calendar the event was read from `self`; else its email.
fn is_owner(person: &Value, owner_calendar: &str) -> bool {
    person.get("self").and_then(Value::as_bool) == Some(true)
        || person
            .get("email")
            .and_then(Value::as_str)
            .is_some_and(|e| e.trim().eq_ignore_ascii_case(owner_calendar.trim()))
}

/// Who besides the owner is on `event`, when anyone is (or cannot be told).
fn other_person(event: &Value, owner_calendar: &str) -> Option<&'static str> {
    match event.get("organizer") {
        Some(organizer) if organizer.is_object() => {
            if !is_owner(organizer, owner_calendar) {
                return Some("organized by someone else");
            }
        }
        _ => return Some("Google gave no organizer"),
    }
    match event.get("attendees") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) => list
            .iter()
            .any(|a| !is_owner(a, owner_calendar))
            .then_some("an attendee other than the owner"),
        Some(_) => Some("an attendee list Google gave in another shape"),
    }
}

/// The `dateTime` of `event[key]`, as UTC.
fn event_time(event: &Value, key: &str) -> Option<DateTime<Utc>> {
    let raw = event.get(key)?.get("dateTime")?.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Whether `event`, read from `owner_calendar`, may be moved.
///
/// Why: #12453 — a change must reach no other person, and a series or an
/// all-day event is outside the one operation.
/// What: refuses a recurring event (`recurringEventId` or `recurrence`), an
/// all-day one (a `date` start or end), one with an organizer or attendee
/// other than the owner (or no organizer), and one without both times.
/// Test: `an_event_with_another_person_is_refused_and_not_changed`,
/// `an_all_day_event_is_refused_and_not_changed`,
/// `a_recurring_event_is_refused_and_not_changed`.
pub fn check_event(event: &Value, owner_calendar: &str) -> Result<CurrentEvent, OwnerEventRefusal> {
    let present = |key: &str| event.get(key).is_some_and(|v| !v.is_null());
    if present("recurringEventId") || present("recurrence") {
        return Err(OwnerEventRefusal::Recurring);
    }
    let dated = |key: &str| event.get(key).and_then(|s| s.get("date")).is_some();
    if dated("start") || dated("end") {
        return Err(OwnerEventRefusal::AllDay);
    }
    if let Some(who) = other_person(event, owner_calendar) {
        return Err(OwnerEventRefusal::OtherPerson { who });
    }
    let (Some(start), Some(end)) = (event_time(event, "start"), event_time(event, "end")) else {
        return Err(OwnerEventRefusal::NoTimes);
    };
    let title = text(event, "summary").unwrap_or("(no title)").to_string();
    Ok(CurrentEvent { title, start, end })
}

/// One checked change: who, where, which event, from what, to what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub account: String,
    pub calendar: String,
    pub event_id: String,
    pub current: CurrentEvent,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Change {
    /// The canonical payload the gate hashes. It holds the current times and
    /// title too, so an event changed since the proposal no longer matches.
    pub fn payload(&self) -> Value {
        json!({
            "action": "reschedule_owner_event", "account": self.account,
            "calendar_id": self.calendar, "event_id": self.event_id,
            "title": self.current.title,
            "current_start": rfc(self.current.start), "current_end": rfc(self.current.end),
            "start": rfc(self.start), "end": rfc(self.end),
        })
    }

    /// The owner-facing proposal: calendar, title, current and new times.
    /// Test: `the_owners_yes_moves_the_event_once_and_reads_it_back`.
    pub fn owner_display(&self) -> String {
        format!(
            "move one event on the owner's calendar\naccount: {}\ncalendar: {}\n\
             event: {}\nevent id: {}\nnow: {} to {}\nnew: {} to {}\n",
            self.account,
            self.calendar,
            self.current.title,
            self.event_id,
            rfc(self.current.start),
            rfc(self.current.end),
            rfc(self.start),
            rfc(self.end),
        )
    }
}

/// A refusal: nothing was changed.
fn refuse(cause: &str) -> ToolResult {
    ToolResult::err(format!("{OWNER_EVENT_TOOL_NAME}: not changed: {cause}"))
}

/// A permission consumed, and no change made.
fn used_not_changed(cause: &str) -> ToolResult {
    refuse(&format!(
        "{cause}; the permission was used; a new permission is needed"
    ))
}

/// The answer to a call with no approval id.
fn proposed(
    gate: Result<Result<PendingAction, ApprovalError>, tokio::task::JoinError>,
    display: String,
) -> ToolResult {
    match gate {
        Ok(Ok(pending)) => ToolResult::ok(
            json!({
                "status": "permission_needed", "written": false,
                "approval_id": pending.id, "kind": KIND_OWNER_EVENT_RESCHEDULE,
                "owner_display": display,
                "note": "Nothing was changed. Show owner_display and ask the owner to reply \
                         yes; then call again with the same arguments plus this approval_id.",
            })
            .to_string(),
        ),
        Ok(Err(e)) => refuse(&format!(
            "the permission request could not be recorded: {e}"
        )),
        Err(_) => refuse("the permission request did not complete"),
    }
}

/// The keys every answer after a write call carries.
fn answer_base(change: &Change, approval_id: &str) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("approval_id".into(), json!(approval_id));
    out.insert("calendar".into(), json!(change.calendar));
    out.insert("event_id".into(), json!(change.event_id));
    out.insert("asked_start".into(), json!(rfc(change.start)));
    out.insert("asked_end".into(), json!(rfc(change.end)));
    out
}

/// Put the stored start and end of `event` into `out`; whether they are the
/// asked instants.
fn put_stored(out: &mut Map<String, Value>, change: &Change, event: &Value) -> bool {
    let raw = |key: &str| event.get(key).and_then(|s| s.get("dateTime")).cloned();
    out.insert("stored_start".into(), raw("start").unwrap_or(Value::Null));
    out.insert("stored_end".into(), raw("end").unwrap_or(Value::Null));
    let stored = (event_time(event, "start"), event_time(event, "end"));
    stored == (Some(change.start), Some(change.end))
}

/// The answer after a change call that failed without proving nothing was
/// applied, from the read-back `back`.
///
/// Why: #12453 — the PATCH may have reached Google and been applied, so
/// "not changed" would be false.
/// What: `maybe_written` with the stored times Google gave, or
/// `state_unknown` naming both failures when the read-back failed too.
/// `written` is `"unknown"` and `verified` is false in both.
/// Test: `a_failed_change_call_is_read_back_and_reported_as_possibly_changed`.
pub fn maybe_written(
    change: &Change,
    approval_id: &str,
    cause: &BackendError,
    back: Result<Value, BackendError>,
) -> ToolResult {
    let mut out = answer_base(change, approval_id);
    out.insert("written".into(), json!("unknown"));
    let (status, note) = match &back {
        Ok(event) => {
            let asked = put_stored(&mut out, change, event);
            out.insert("stored_times_are_asked".into(), json!(asked));
            let note = format!(
                "The change request failed ({cause}), but it may have reached Google, so the \
                 change MAY have been written. stored_start and stored_end are the times \
                 Google holds now. It is NOT verified. Do not repeat it; tell the owner the \
                 stored times."
            );
            ("maybe_written", note)
        }
        Err(e) => {
            let note = format!(
                "The change request failed ({cause}) and reading the event back failed \
                 ({e}), so whether the event moved is unknown. Do not repeat it; tell the \
                 owner to check the event."
            );
            ("state_unknown", note)
        }
    };
    out.insert("status".into(), json!(status));
    out.insert("verified".into(), json!(false));
    out.insert("note".into(), json!(note));
    ToolResult::ok(Value::Object(out).to_string())
}

/// The answer after a permitted write, from the read-back `back`.
///
/// Why: #12453 — the change is reported with the times Google STORED, and a
/// stored time other than the one asked is never success.
/// What: `rescheduled_verified` only when the stored start and end are the
/// asked instants; `rescheduled_mismatch` otherwise; `written_unverified`
/// when the read-back failed. Each reports the stored times Google gave.
/// Test: `the_owners_yes_moves_the_event_once_and_reads_it_back`,
/// `a_read_back_that_differs_is_reported_as_a_mismatch`.
pub fn verdict(
    change: &Change,
    approval_id: &str,
    back: Result<Value, BackendError>,
) -> ToolResult {
    let mut out = answer_base(change, approval_id);
    out.insert("written".into(), json!(true));
    let (status, note) = match &back {
        Err(e) => (
            "written_unverified",
            format!(
                "The change was sent, but reading the event back failed ({e}), so it is NOT \
                 verified. Do not repeat it; tell the owner to check the event."
            ),
        ),
        Ok(event) => {
            if put_stored(&mut out, change, event) {
                ("rescheduled_verified", "Moved and read back.".to_string())
            } else {
                (
                    "rescheduled_mismatch",
                    "Google accepted the change, but the stored start and end differ from \
                     the ones asked. It is NOT verified. Do not repeat it; tell the owner \
                     the stored times."
                        .to_string(),
                )
            }
        }
    };
    out.insert("status".into(), json!(status));
    out.insert("verified".into(), json!(status == "rescheduled_verified"));
    out.insert("note".into(), json!(note));
    ToolResult::ok(Value::Object(out).to_string())
}

/// The owner-event reschedule tool. Test: `crate::ask::owner_event::tests`.
pub struct OwnerEventTool {
    source: AccountSource,
    backend: Arc<dyn CalendarBackend>,
    scope: GateScope,
}

impl OwnerEventTool {
    /// A tool over an account source, a backend and a gate scope; touches nothing.
    pub fn new(source: AccountSource, backend: Arc<dyn CalendarBackend>, scope: GateScope) -> Self {
        Self {
            source,
            backend,
            scope,
        }
    }

    /// The account, the owner calendar and the checked event, or the refusal.
    async fn checked(&self, request: &Reschedule) -> Result<Change, ToolResult> {
        let account = self
            .source
            .resolve()
            .await
            .map_err(|e| account_refusal(OWNER_EVENT_TOOL_NAME, &e))?;
        let Some(calendar) = account.owner_calendar().map(str::to_string) else {
            return Err(refuse(&OwnerEventRefusal::NoOwnerCalendar.to_string()));
        };
        let event = self
            .backend
            .get_event(&account.identity, &calendar, &request.event_id)
            .await
            .map_err(|e| backend_refusal(OWNER_EVENT_TOOL_NAME, &e))?;
        let current = check_event(&event, &calendar).map_err(|r| refuse(&r.to_string()))?;
        Ok(Change {
            account: account.identity,
            calendar,
            event_id: request.event_id.clone(),
            current,
            start: request.start,
            end: request.end,
        })
    }

    /// The permitted write, then the read-back.
    ///
    /// What: a write error that proves nothing was applied
    /// ([`write_not_applied`]) is "not changed"; any other write error is
    /// read back once ([`maybe_written`]); a written change is [`verdict`].
    /// Test: `the_owners_yes_moves_the_event_once_and_reads_it_back`,
    /// `a_failed_change_call_is_read_back_and_reported_as_possibly_changed`.
    async fn apply(&self, change: &Change, approval_id: &str) -> ToolResult {
        // #12453: only start and end are ever sent, with no notice to anyone.
        let fields = json!({"start_time": rfc(change.start), "end_time": rfc(change.end),
                            "send_updates": "none"});
        let backend = self.backend.as_ref();
        let sent = backend
            .update_event(&change.account, &change.calendar, &change.event_id, fields)
            .await;
        if let Err(e) = &sent
            && write_not_applied(e)
        {
            return used_not_changed(&e.to_string());
        }
        let back = backend
            .get_event(&change.account, &change.calendar, &change.event_id)
            .await;
        match sent {
            Ok(_) => verdict(change, approval_id, back),
            // #12453: a failed call that may have landed is read back.
            Err(e) => maybe_written(change, approval_id, &e, back),
        }
    }
}

#[async_trait]
impl ToolExecutor for OwnerEventTool {
    fn name(&self) -> &str {
        OWNER_EVENT_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": OWNER_EVENT_TOOL_NAME,
                "description": "Move one existing event on the owner's calendar to a new \
                    start and end, to resolve a conflict. Nothing else: no create, delete, \
                    reply, guest, title or description change. Refused for an event with \
                    another person on it, an all-day event or a recurring one. Call once \
                    without approval_id (nothing is changed; you get the text the owner \
                    approves), then, after the owner replies yes, again with the SAME \
                    arguments plus approval_id. The result reports the stored times.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "event_id": {"type": "string", "description": "The event's id."},
                        "start": {"type": "string",
                            "description": "New start, RFC 3339 with an offset."},
                        "end": {"type": "string",
                            "description": "New end, RFC 3339 with an offset."},
                        "approval_id": {"type": "string",
                            "description": "Second call only: the approval_id returned."}
                    },
                    "required": ["event_id", "start", "end"]
                }
            }
        })
    }

    /// Why: #12453 — every change of an owner event passes the owner's yes.
    /// What: reads the ask turn on the calling task before any blocking hop,
    /// validates, resolves the binding, reads and checks the event, then
    /// proposes (no id) or asks `permission` with the same payload and, only
    /// on `Ok`, writes start and end and reads the event back.
    /// Test: `the_owners_yes_moves_the_event_once_and_reads_it_back`,
    /// `a_reschedule_without_the_owners_yes_is_refused_and_not_changed`.
    async fn execute(&self, args: Value) -> ToolResult {
        // #12453: the task-local turn is read before the blocking hop.
        let turn = AskTurn::current_or(self.scope.fallback_thread.clone());
        let request = match parse_request(&args) {
            Ok(request) => request,
            Err(cause) => return refuse(&cause),
        };
        let change = match self.checked(&request).await {
            Ok(change) => change,
            Err(refusal) => return refusal,
        };
        let payload = change.payload();
        let ctx = ApprovalCtx {
            home: self.scope.home.clone(),
            instance: self.scope.instance.clone(),
            turn,
            account: change.account.clone(),
        };
        let kind = KIND_OWNER_EVENT_RESCHEDULE;
        let Some(id) = request.approval_id else {
            let gate = tokio::task::spawn_blocking(move || propose(&ctx, kind, &payload)).await;
            return proposed(gate, change.owner_display());
        };
        let gate_id = id.clone();
        let gate =
            tokio::task::spawn_blocking(move || permission(&ctx, kind, &gate_id, &payload)).await;
        match gate {
            Ok(Ok(approved)) if approved.account == change.account && approved.kind == kind => {
                self.apply(&change, &id).await
            }
            Ok(Ok(_)) => used_not_changed("the permission does not match this account and action"),
            Ok(Err(refused)) => refuse(&format!("permission refused: {refused}")),
            Err(_) => refuse("the permission check did not complete"),
        }
    }
}

#[cfg(test)]
#[path = "owner_event_tests.rs"]
mod tests;
