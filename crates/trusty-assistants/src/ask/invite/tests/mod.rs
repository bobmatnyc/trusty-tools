//! Tests of the invite tools (#12974). Fixture-only.
//!
//! Why: every outcome is checked against a recording fake of Gmail and
//! Calendar, so a branch that fell open shows a call or a stored event. The
//! gate is the real `propose` / `permission` on a temporary home. Synthetic
//! `example.com` names and made-up ids only.
//! What: [`FakeWorkspace`] and the invite fixtures; the tests live in the
//! submodules.
//! Test: this module IS the test surface.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use super::InviteBackend;
use crate::ask::gw_backend::BackendError;

// #12974: the gated private copy, its retry and its read-back.
mod copy_tests;
// #12974: iCalendar parsing and the tie rule.
mod ics_tests;
// #12974: the find tool and the per-calendar check.
mod invite_tests;

/// The invite's synthetic UID.
pub(super) const UID: &str = "synthetic-review-7f3a@example.com";
/// The owner calendar of the fixtures.
pub(super) const OWNER_CAL: &str = "owner-cal@example.com";
/// The own calendar (the `[gworkspace]` default).
pub(super) const OWN_CAL: &str = "primary";
/// The join link the fixtures carry.
pub(super) const JOIN: &str = "https://meet.google.com/abc-defg-hij";

/// One call the fake received.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Call {
    pub op: &'static str,
    pub account: String,
    pub target: String,
    pub detail: Value,
}

/// Gmail and Calendar in memory, recording every call.
///
/// `lose_create_answer`: a create stores the event, then answers an error
/// (the answer was lost). `drop_create`: a create stores nothing and answers
/// `create_error`. `fail_reads_after_create`: that many `get_event` calls
/// after a create fail. A create whose id is already on the calendar is
/// refused, as Google's 409 reaches the tool (`BackendError::Request`).
#[derive(Default)]
pub(super) struct FakeWorkspace {
    pub calls: Mutex<Vec<Call>>,
    pub messages: Mutex<Vec<(String, Value)>>,
    pub attachments: Mutex<HashMap<String, String>>,
    pub events: Mutex<HashMap<String, Vec<Value>>>,
    pub failing_calendar: Option<String>,
    pub failing_message: Option<String>,
    pub lose_create_answer: bool,
    pub drop_create: bool,
    pub create_error: Option<BackendError>,
    pub fail_reads_after_create: Mutex<usize>,
    pub reads_to_fail: usize,
    /// A field overwritten on every stored copy (a calendar that changes it).
    pub tamper: Option<(&'static str, Value)>,
}

impl FakeWorkspace {
    fn record(&self, op: &'static str, account: &str, target: &str, detail: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(Call {
                op,
                account: account.to_string(),
                target: target.to_string(),
                detail,
            });
        }
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// Every create call, landed or not.
    pub(super) fn creates(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.op == "create")
            .collect()
    }

    /// The events stored on `calendar`.
    pub(super) fn stored(&self, calendar: &str) -> Vec<Value> {
        self.events
            .lock()
            .map(|e| e.get(calendar).cloned().unwrap_or_default())
            .unwrap_or_default()
    }

    /// Put `event` on `calendar`.
    pub(super) fn hold(&self, calendar: &str, event: Value) {
        if let Ok(mut events) = self.events.lock() {
            events.entry(calendar.to_string()).or_default().push(event);
        }
    }

    /// Add a Gmail message `id`, received at `ms`, whose calendar part is
    /// `ics` both inline and as an `invite.ics` attachment.
    pub(super) fn mail(&self, id: &str, ms: i64, ics: &str) {
        let data = URL_SAFE_NO_PAD.encode(ics);
        let attachment = format!("att-{id}");
        let message = json!({
            "id": id, "internalDate": ms.to_string(),
            "payload": {"mimeType": "multipart/mixed", "parts": [
                {"mimeType": "text/plain", "body": {"data": URL_SAFE_NO_PAD.encode("Invitation")}},
                {"mimeType": "text/calendar; charset=UTF-8; method=REQUEST",
                 "body": {"data": data}},
                {"mimeType": "application/ics", "filename": "invite.ics",
                 "body": {"attachmentId": attachment, "size": 900}},
            ]},
        });
        if let Ok(mut messages) = self.messages.lock() {
            messages.push((id.to_string(), message));
        }
        if let Ok(mut attachments) = self.attachments.lock() {
            attachments.insert(attachment, data);
        }
    }

    /// [`Self::mail`], with a `From` header of `from`.
    pub(super) fn mail_from(&self, id: &str, ms: i64, ics: &str, from: &str) {
        self.mail(id, ms, ics);
        if let Ok(mut messages) = self.messages.lock()
            && let Some((_, message)) = messages.iter_mut().find(|(m, _)| m == id)
        {
            message["payload"]["headers"] = json!([{"name": "From", "value": from}]);
        }
    }
}

#[async_trait]
impl InviteBackend for FakeWorkspace {
    async fn search_messages(
        &self,
        account: &str,
        query: &str,
        max: u32,
    ) -> Result<Vec<String>, BackendError> {
        self.record("search", account, query, json!(max));
        let messages = self.messages.lock().map_err(|_| BackendError::Unexpected)?;
        Ok(messages.iter().map(|(id, _)| id.clone()).collect())
    }

    async fn message(&self, account: &str, message_id: &str) -> Result<Value, BackendError> {
        self.record("message", account, message_id, Value::Null);
        if self.failing_message.as_deref() == Some(message_id) {
            return Err(BackendError::Request);
        }
        let messages = self.messages.lock().map_err(|_| BackendError::Unexpected)?;
        messages
            .iter()
            .find(|(id, _)| id == message_id)
            .map(|(_, m)| m.clone())
            .ok_or(BackendError::Rejected(404))
    }

    async fn attachment(
        &self,
        account: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<String, BackendError> {
        self.record("attachment", account, message_id, json!(attachment_id));
        let attachments = self
            .attachments
            .lock()
            .map_err(|_| BackendError::Unexpected)?;
        attachments
            .get(attachment_id)
            .cloned()
            .ok_or(BackendError::Rejected(404))
    }

    async fn events_by_uid(
        &self,
        account: &str,
        calendar_id: &str,
        uid: &str,
    ) -> Result<Vec<Value>, BackendError> {
        self.record("by_uid", account, calendar_id, json!(uid));
        if self.failing_calendar.as_deref() == Some(calendar_id) {
            return Err(BackendError::Rejected(403));
        }
        Ok(self
            .stored(calendar_id)
            .into_iter()
            .filter(|e| e["iCalUID"] == uid)
            .collect())
    }

    async fn get_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<Value, BackendError> {
        self.record("get", account, calendar_id, json!(event_id));
        if let Ok(mut left) = self.fail_reads_after_create.lock()
            && *left > 0
        {
            *left -= 1;
            return Err(BackendError::Request);
        }
        if self.failing_calendar.as_deref() == Some(calendar_id) {
            return Err(BackendError::Rejected(403));
        }
        self.stored(calendar_id)
            .into_iter()
            .find(|e| e["id"] == event_id)
            .ok_or(BackendError::Rejected(404))
    }

    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, calendar_id, fields.clone());
        if let Ok(mut left) = self.fail_reads_after_create.lock() {
            *left = self.reads_to_fail;
        }
        let mut event = fields["event"].clone();
        let id = event["id"].as_str().unwrap_or("").to_string();
        if self
            .stored(calendar_id)
            .iter()
            .any(|e| e["id"] == id.as_str())
        {
            return Err(BackendError::Request);
        }
        if self.drop_create {
            return Err(self.create_error.clone().unwrap_or(BackendError::Request));
        }
        event["status"] = json!("confirmed");
        event["iCalUID"] = json!(format!("{id}@google.example.com"));
        event["htmlLink"] = json!(format!("https://calendar.example.com/event?eid={id}"));
        if let Some((key, value)) = &self.tamper {
            event[*key] = value.clone();
        }
        self.hold(calendar_id, event.clone());
        if self.lose_create_answer {
            return Err(BackendError::Request);
        }
        Ok(event)
    }
}

/// One invite VEVENT of [`UID`] in `America/New_York`, with `extra` lines
/// before `END:VEVENT`.
pub(super) fn ics(method: &str, sequence: i64, start: &str, end: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nPRODID:-//Example//Synthetic//EN\r\nVERSION:2.0\r\n\
         METHOD:{method}\r\nBEGIN:VEVENT\r\nUID:{UID}\r\nSEQUENCE:{sequence}\r\n\
         DTSTAMP:202612{day:02}T120000Z\r\n\
         DTSTART;TZID=America/New_York:{start}\r\nDTEND;TZID=America/New_York:{end}\r\n\
         SUMMARY:Synthetic design review\r\n\
         ORGANIZER;CN=\"Org, Example\":mailto:organizer@example.com\r\n\
         ATTENDEE;CN=Owner;PARTSTAT=NEEDS-ACTION:mailto:owner@example.com\r\n\
         X-GOOGLE-CONFERENCE:{JOIN}\r\n{extra}\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n",
        day = sequence + 1,
    )
}

/// The first invite: SEQUENCE 0, 10 December 10:00-11:00 New York.
pub(super) fn first_invite() -> String {
    ics("REQUEST", 0, "20261210T100000", "20261210T110000", "")
}

/// The reschedule: SEQUENCE 1, 11 December 14:00-15:00 New York.
pub(super) fn reschedule() -> String {
    ics("REQUEST", 1, "20261211T140000", "20261211T150000", "")
}

/// A forged version of [`UID`]: SEQUENCE 99, another organizer, another
/// time and a zoom.us link.
pub(super) fn forged() -> String {
    ics("REQUEST", 99, "20261212T090000", "20261212T100000", "")
        .replace("organizer@example.com", "intruder@example.com")
        .replace(JOIN, "https://example.zoom.us/j/1")
}

/// A fake holding the first invite (m-first) and its reschedule (m-second).
pub(super) fn rescheduled_mailbox() -> FakeWorkspace {
    let fake = FakeWorkspace::default();
    fake.mail("m-second", 1_765_400_000_000, &reschedule());
    fake.mail("m-first", 1_765_300_000_000, &first_invite());
    fake
}

/// An organizer's event of [`UID`] as a calendar stores it.
pub(super) fn calendar_event(id: &str, status: &str) -> Value {
    json!({"id": id, "iCalUID": UID, "status": status, "summary": "Synthetic design review",
           "start": {"dateTime": "2026-12-11T14:00:00-05:00"},
           "htmlLink": format!("https://calendar.example.com/event?eid={id}")})
}
