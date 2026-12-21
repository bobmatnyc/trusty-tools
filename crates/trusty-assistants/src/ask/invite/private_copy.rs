//! The private copy itself: its event body, its gate payload, and the check
//! of a read-back against it (#12974).
//!
//! Why: the copy tool proposes, writes and verifies one value; keeping it in
//! one type keeps the proposal, the write and the read-back check in step.
//! What: [`PrivateCopy::from_version`] builds it from the organizer's latest
//! version; [`PrivateCopy::fields`] is the create request (no attendees,
//! private, `send_updates: none`); [`PrivateCopy::differences`] compares a
//! read-back with it.
//! Test: `crate::ask::invite::tests::copy_tests`.

use chrono::DateTime;
use serde_json::{Value, json};

use super::copy_event_id;
use super::find::InviteGroup;
use super::versions::Version;

/// One checked private copy: where it goes and what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct PrivateCopy {
    pub account: String,
    pub calendar: String,
    pub event_id: String,
    pub uid: String,
    pub sequence: i64,
    pub source_message_id: String,
    pub title: String,
    /// Google's `start` / `end` objects.
    pub start: Value,
    pub end: Value,
    pub time_zone: String,
    pub join_link: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
}

/// The `dateTime` or `date` of a Google time object, for display.
fn when(time: &Value) -> String {
    time.get("dateTime")
        .or_else(|| time.get("date"))
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
}

impl PrivateCopy {
    /// The copy of `version`, the latest of `group`, for `calendar`.
    ///
    /// What: refuses a series (`RRULE`), a version with no start or end, and a
    /// time whose zone is not known; the caller handles a cancelled version.
    /// Test: `the_private_copy_has_no_guests_is_private_and_notifies_nobody`.
    pub fn from_version(
        account: &str,
        calendar: &str,
        group: &InviteGroup,
        version: &Version,
    ) -> Result<Self, String> {
        let event = &version.event;
        if event.series {
            return Err("the invite is a recurring series; this tool copies one meeting".into());
        }
        let (Some(start), Some(end)) = (&event.start, &event.end) else {
            return Err("the invite gives no start and end time".into());
        };
        let (Some(start_at), Some(end_at)) = (start.google(), end.google()) else {
            return Err("the invite's time zone is unknown; ask the owner for it".into());
        };
        let time_zone = start.zone_name().unwrap_or_else(|| "all-day".to_string());
        Ok(Self {
            account: account.to_string(),
            calendar: calendar.to_string(),
            event_id: copy_event_id(&group.uid, group.recurrence_id.as_deref()),
            uid: group.uid.clone(),
            sequence: event.sequence,
            source_message_id: version.message_id.clone(),
            title: event.summary.clone().unwrap_or_else(|| "(no title)".into()),
            start: start_at,
            end: end_at,
            time_zone,
            join_link: event.join_link.clone(),
            location: event.location.clone(),
            organizer: event.organizer.clone(),
        })
    }

    /// The event body: no `attendees` key, `visibility: private`, the fixed id.
    pub fn event(&self) -> Value {
        let mut lines = vec![
            "Private copy of a meeting invite, added by the assistant. It has no guests \
             and nobody was notified."
                .to_string(),
        ];
        if let Some(link) = &self.join_link {
            lines.push(format!("Join: {link}"));
        }
        if let Some(organizer) = &self.organizer {
            lines.push(format!("Organizer: {organizer}"));
        }
        lines.push(format!(
            "Source: Gmail message {}, UID {}, SEQUENCE {}.",
            self.source_message_id, self.uid, self.sequence
        ));
        let mut event = json!({
            "id": self.event_id, "summary": self.title,
            "start": self.start, "end": self.end,
            "visibility": "private", "description": lines.join("\n"),
        });
        if let Some(place) = self.location.as_ref().or(self.join_link.as_ref()) {
            event["location"] = json!(place);
        }
        event
    }

    /// The `create_event` fields: the body, and Google told to notify nobody.
    pub fn fields(&self) -> Value {
        json!({"event": self.event(), "send_updates": "none"})
    }

    /// The canonical payload the gate hashes.
    pub fn payload(&self) -> Value {
        json!({
            "action": "add_private_copy", "account": self.account,
            "calendar_id": self.calendar, "event_id": self.event_id,
            "title": self.title, "start": when(&self.start), "end": when(&self.end),
            "time_zone": self.time_zone, "join_link": self.join_link,
            "location": self.location, "visibility": "private",
            "attendees": "none", "notify": "nobody",
            "source_message_id": self.source_message_id, "uid": self.uid,
            "sequence": self.sequence,
        })
    }

    /// The owner-facing proposal.
    /// Test: `the_owners_yes_creates_one_copy_and_a_replay_writes_nothing`.
    pub fn owner_display(&self) -> String {
        format!(
            "add a private copy of a meeting to the owner's calendar\naccount: {}\n\
             calendar: {}\ntitle: {}\nstart: {}\nend: {}\ntime zone: {}\njoin link: {}\n\
             guests: none; nobody is notified; visibility: private\n\
             source: Gmail message {}, UID {}, SEQUENCE {}\n",
            self.account,
            self.calendar,
            self.title,
            when(&self.start),
            when(&self.end),
            self.time_zone,
            self.join_link.as_deref().unwrap_or("none"),
            self.source_message_id,
            self.uid,
            self.sequence,
        )
    }

    /// Why `event`, as read back, is not this copy; empty when it is.
    /// Test: `a_read_back_that_differs_is_never_reported_as_created`.
    pub fn differences(&self, event: &Value) -> Vec<&'static str> {
        let text = |key: &str| event.get(key).and_then(Value::as_str);
        let mut out = Vec::new();
        if text("id") != Some(self.event_id.as_str()) {
            out.push("id");
        }
        if text("status") == Some("cancelled") {
            out.push("cancelled");
        }
        if text("visibility") != Some("private") {
            out.push("visibility");
        }
        match event.get("attendees") {
            None | Some(Value::Null) => {}
            Some(Value::Array(list)) if list.is_empty() => {}
            Some(_) => out.push("attendees"),
        }
        if !same_time(&self.start, event.get("start")) {
            out.push("start");
        }
        if !same_time(&self.end, event.get("end")) {
            out.push("end");
        }
        out
    }
}

/// Whether Google's stored time `got` is the instant (or date) `want`.
/// #13784: shared with the own-calendar create's read-back.
pub(crate) fn same_time(want: &Value, got: Option<&Value>) -> bool {
    let Some(got) = got else {
        return false;
    };
    if let Some(date) = want.get("date") {
        return got.get("date") == Some(date);
    }
    let instant = |v: &Value| {
        v.get("dateTime")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    matches!((instant(want), instant(got)), (Some(a), Some(b)) if a == b)
}
