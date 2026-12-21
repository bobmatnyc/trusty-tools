//! The answer to a Google Calendar create: refused, or not known (#13784).
//!
//! Why: a create that Google refused must not hold the calendar as unknown,
//! and one that may have been stored must never read as refused.
//! What: [`create_on`] sends one create and reads its answer with
//! [`created`]; [`send_create`] is the bare call, shared with the invite
//! backend.
//! Test: `super::tests::only_a_listed_status_is_a_refused_create`,
//! `crate::ask::calendar::create_tests::a_refused_create_does_not_hold_the_calendar`.

use serde_json::Value;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::services::calendar::manage_events;

use super::{BackendError, accepted, event_args};

/// The create statuses that prove Google stored no event (#13784).
///
/// Why: a create answered with one of these is "not written" and holds
/// nothing; any other failed create may be on the calendar.
/// What: each is Google's answer instead of carrying the request out. 400:
/// the request is invalid. 401: the caller is not signed in. 403: it may not
/// write here, or is over a usage limit. 404: no such calendar for it. 429:
/// over the rate limit. Not listed, so unknown: 409 (the id we chose already
/// exists, which may be our own event), 408 and every 5xx (the work may have
/// been done before the answer failed), and any status not named here.
/// Test: `crate::ask::calendar::create_tests::a_refused_create_does_not_hold_the_calendar`.
const CREATE_REFUSALS: &[u16] = &[400, 401, 403, 404, 429];

/// The status of a failed call, from trusty-gworkspace's error text.
///
/// Why: `BaseClient` gives a status other than 403 and 404 only as the text
/// `google api error <status>: <body>`.
/// What: reads the number right after that exact start, never the body. Any
/// other text is `None`, so a changed text reads as unknown, not as refused.
/// Test: `super::tests::only_a_listed_status_is_a_refused_create`.
fn failed_status(error: &anyhow::Error) -> Option<u16> {
    let text = error.to_string();
    let rest = text.strip_prefix("google api error ")?;
    rest.split([' ', ':']).next()?.parse().ok()
}

/// The result of a create's `answer`: [`BackendError::Rejected`] only for a
/// status of [`CREATE_REFUSALS`]. Test: `super::tests::only_a_listed_status_is_a_refused_create`.
pub(super) fn created(answer: anyhow::Result<Value>) -> Result<Value, BackendError> {
    let refusal = |status: &u16| CREATE_REFUSALS.contains(status);
    match answer.map(accepted) {
        Ok(Err(BackendError::Rejected(status))) if !refusal(&status) => {
            Err(BackendError::Unexpected)
        }
        Ok(result) => result,
        Err(e) => Err(failed_status(&e)
            .filter(refusal)
            .map_or(BackendError::Request, BackendError::Rejected)),
    }
}

/// Send one create over `client`; the answer as trusty-gworkspace gives it.
/// #13784: crate-visible for the invite backend, which reads it its own way.
pub(crate) async fn send_create(
    client: &BaseClient,
    account: &str,
    calendar_id: &str,
    fields: Value,
) -> anyhow::Result<Value> {
    let args = event_args("create", account, calendar_id, fields);
    manage_events(client, args).await
}

/// [`super::LiveCalendar`]'s create over `client` (the test seam, #13784).
/// Test: `crate::ask::calendar::create_tests::a_refused_create_does_not_hold_the_calendar`.
pub(super) async fn create_on(
    client: &BaseClient,
    account: &str,
    calendar_id: &str,
    fields: Value,
) -> Result<Value, BackendError> {
    created(send_create(client, account, calendar_id, fields).await)
}
