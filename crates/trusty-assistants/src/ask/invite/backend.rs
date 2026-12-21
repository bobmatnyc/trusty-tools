//! The Gmail and Calendar seam of the invite tools (#12974).
//!
//! Why: the invite tools read the bound account's Gmail, look an invite up by
//! its iCalendar UID on each readable calendar, and create one private copy.
//! Tests swap in a fake; the live side reuses trusty-gworkspace's calls and
//! [`LiveCalendar`] for the event get.
//! What: [`InviteBackend`] names the account and the calendar on every call.
//! [`LiveInvite`] refuses an empty account before any request and reads a
//! 403/404 returned as data as an error ([`accepted`]).
//! Test: `crate::ask::invite::tests::invite_tests` (fake);
//! `the_uid_lookup_url_is_encoded_and_asks_for_cancelled_events_too`.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_gworkspace::api::constants::CALENDAR_API_BASE;
use trusty_gworkspace::api::services::gmail::messages::{
    download_gmail_attachment, get_gmail_message_content, search_gmail_messages,
};

use crate::ask::gw_backend::{
    BackendError, CalendarBackend, LiveCalendar, accepted, encode_component, require_account,
    send_create, user_client,
};

/// Gmail and Calendar, as the invite tools need them.
///
/// What: `search_messages` returns message ids, newest first as Gmail orders
/// them; `message` returns Gmail's `format=full` message; `attachment`
/// returns the attachment's base64url `data`; `events_by_uid` returns every
/// event of one calendar with that iCalendar UID, cancelled ones included.
#[async_trait]
pub trait InviteBackend: Send + Sync {
    /// Message ids matching a Gmail query, at most `max`.
    async fn search_messages(
        &self,
        account: &str,
        query: &str,
        max: u32,
    ) -> Result<Vec<String>, BackendError>;

    /// One message, `format=full`.
    async fn message(&self, account: &str, message_id: &str) -> Result<Value, BackendError>;

    /// One attachment's base64url data.
    async fn attachment(
        &self,
        account: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<String, BackendError>;

    /// The events of one calendar with iCalendar UID `uid`.
    async fn events_by_uid(
        &self,
        account: &str,
        calendar_id: &str,
        uid: &str,
    ) -> Result<Vec<Value>, BackendError>;

    /// One event as stored; a missing one is `Rejected(404)`.
    async fn get_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<Value, BackendError>;

    /// Create one event from `fields` (the `manage_events` create shape).
    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError>;
}

/// The events-list URL that finds one UID on one calendar.
///
/// Why: #12974 — a rescheduled meeting can sit at any time, so the check is
/// by UID, not by range; a cancelled event must be seen to be reported.
/// What: `iCalUID` and the calendar id percent-encoded, `showDeleted=true`,
/// `maxResults=50`.
/// Test: `the_uid_lookup_url_is_encoded_and_asks_for_cancelled_events_too`.
pub fn events_by_uid_url(calendar_id: &str, uid: &str) -> String {
    format!(
        "{CALENDAR_API_BASE}/calendars/{}/events?iCalUID={}&showDeleted=true&maxResults=50",
        encode_component(calendar_id),
        encode_component(uid),
    )
}

/// The live backend over this host's user token store.
/// Test: integration only (network); the URL is pinned by
/// `the_uid_lookup_url_is_encoded_and_asks_for_cancelled_events_too`.
pub struct LiveInvite;

#[async_trait]
impl InviteBackend for LiveInvite {
    async fn search_messages(
        &self,
        account: &str,
        query: &str,
        max: u32,
    ) -> Result<Vec<String>, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = json!({"account": account, "query": query, "max_results": max});
        let body = search_gmail_messages(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        let body = accepted(body)?;
        // Gmail omits `messages` when nothing matches.
        let Some(list) = body.get("messages") else {
            return Ok(Vec::new());
        };
        let list = list.as_array().ok_or(BackendError::Unexpected)?;
        Ok(list
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect())
    }

    async fn message(&self, account: &str, message_id: &str) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = json!({"account": account, "message_id": message_id});
        let body = get_gmail_message_content(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn attachment(
        &self,
        account: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<String, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        // #12974: no `save_path`, so nothing is written to disk.
        let args = json!({"account": account, "message_id": message_id,
                          "attachment_id": attachment_id, "return_content": true});
        let body = download_gmail_attachment(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        let body = accepted(body)?;
        body.get("data")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(BackendError::Unexpected)
    }

    async fn events_by_uid(
        &self,
        account: &str,
        calendar_id: &str,
        uid: &str,
    ) -> Result<Vec<Value>, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let body = client
            .get(&events_by_uid_url(calendar_id, uid), Some(account))
            .await
            .map_err(|_| BackendError::Request)?;
        let body = accepted(body)?;
        match body.get("items") {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(_) => Err(BackendError::Unexpected),
        }
    }

    async fn get_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<Value, BackendError> {
        LiveCalendar.get_event(account, calendar_id, event_id).await
    }

    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        // #13784: not `LiveCalendar`'s create, whose refusal statuses are for
        // `own_calendar`; here every status but 403 and 404 stays `Request`.
        let body = send_create(&client, account, calendar_id, fields)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }
}
