//! Shared pieces of the Google Workspace ask tools (#12453).
//!
//! Why: every Google tool an assistant runs must act as the assistant's ONE
//! bound account and nothing else, and must never fall through to
//! trusty-gworkspace's `GWORKSPACE_ACCOUNT` or default-profile lookup. One
//! place owns that rule, so a new tool cannot get it wrong.
//! What: [`AccountSource`] resolves the bound gworkspace account fresh on each
//! call through [`crate::channels::accounts::bound_account`]. [`CalendarBackend`]
//! is the seam over Google Calendar; every method takes the account and the
//! calendar id explicitly, and [`LiveCalendar`] passes both to
//! `trusty_gworkspace` on every request. [`BackendError`] carries fixed text
//! only: no token, no credential reference, no Google response body.
//! Pattern for a new tool: hold an `AccountSource` and an `Arc<dyn …Backend>`,
//! resolve the account first, validate every argument, then call the backend
//! with `account.identity`. Tests swap in a recording fake.
//! Test: `crate::ask::gw_backend::tests` (fake + helpers),
//! `crate::ask::calendar::tests`, `crate::ask::conflicts::tests`.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::ToolResult;
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::constants::CALENDAR_API_BASE;
use trusty_gworkspace::api::services::calendar::manage_events;

use crate::assistants::AssistantHome;
use crate::channels::accounts::{
    AccountEntry, AccountError, HostProbe, SignInProbe, bound_account,
};

/// The accounts-table provider id of a Google Workspace account.
pub const GWORKSPACE_PROVIDER: &str = "gworkspace";

/// Pages of events read before a listing is refused as too large.
const MAX_LIST_PAGES: usize = 8;

/// Why a Google call did not complete. Fixed text only (#12453 H).
///
/// Test: `a_rejected_response_is_an_error_never_a_result`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// A call reached the backend with no account; refused before any request.
    #[error("no bound account was given; nothing was sent")]
    NoAccount,
    /// The Google client could not be built on this host.
    #[error("the Google client could not start on this host")]
    Client,
    /// The request failed: network, authorization or a server error.
    #[error("the Google Calendar request failed")]
    Request,
    /// Google answered with a refusal status.
    #[error("Google Calendar refused the request (HTTP {0})")]
    Rejected(u16),
    /// Google answered with a shape this tool does not understand.
    #[error("Google Calendar answered with an unexpected response")]
    Unexpected,
    /// A listing spans more events than the tool reads.
    #[error("too many events in this range; ask for a shorter range")]
    TooManyEvents,
}

/// The assistant whose bound account a tool acts as.
///
/// Why: the account comes from the assistant's own channels file and from no
/// tool argument; it is re-read on each call, so an owner edit takes effect
/// at once and a removed binding stops the tool.
/// Test: `crate::ask::calendar::tests::an_unbound_or_signed_out_account_refuses_before_any_call`.
pub struct AccountSource {
    dirs: Vec<PathBuf>,
    assistant: String,
    probe: Arc<dyn SignInProbe>,
}

impl AccountSource {
    /// The live source for `home`: this host's agent dirs and stores.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::new(
            crate::agents::agents_dir_candidates(),
            home.id().as_str(),
            Arc::new(HostProbe),
        )
    }

    /// A source over explicit dirs and probe (the test seam).
    pub fn new(dirs: Vec<PathBuf>, assistant: &str, probe: Arc<dyn SignInProbe>) -> Self {
        Self {
            dirs,
            assistant: assistant.to_string(),
            probe,
        }
    }

    /// THE bound gworkspace account, or the reason there is none.
    pub async fn resolve(&self) -> Result<AccountEntry, AccountError> {
        bound_account(
            &self.dirs,
            &self.assistant,
            GWORKSPACE_PROVIDER,
            self.probe.as_ref(),
        )
        .await
    }
}

/// The tool error for an account that cannot be used. Names the cause only.
pub fn account_refusal(tool: &str, error: &AccountError) -> ToolResult {
    ToolResult::err(format!(
        "{tool}: no usable Google account for this assistant: {error}"
    ))
}

/// The tool error for a failed Google call. Fixed text only.
pub fn backend_refusal(tool: &str, error: &BackendError) -> ToolResult {
    ToolResult::err(format!("{tool}: {error}"))
}

/// Google Calendar, as the ask tools need it. Account and calendar explicit.
///
/// Why: the seam the tests replace, so they can assert which account and
/// which calendar every call named (#12453 B, C, G).
/// What: `list_events` returns `{"timeZone": <calendar zone or null>,
/// "items": [<event>...]}` with recurring events expanded; times are RFC 3339
/// UTC. The write methods return the event Google stored.
#[async_trait]
pub trait CalendarBackend: Send + Sync {
    /// Events between `time_min` and `time_max` on one calendar.
    async fn list_events(
        &self,
        account: &str,
        calendar_id: &str,
        time_min: &str,
        time_max: &str,
    ) -> Result<Value, BackendError>;

    /// Create an event from `fields` (the `manage_events` create shape).
    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError>;

    /// Patch one event with `fields` (the `manage_events` update shape).
    async fn update_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError>;

    /// Delete one event.
    async fn delete_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<(), BackendError>;
}

/// The live backend: trusty-gworkspace's calendar code, on the user store.
///
/// Why: `BaseClient::new` would also read a `./.gworkspace-mcp` store in the
/// working directory and let it win; the account probe reads the user store,
/// so requests use the same one.
/// Test: integration only (network); its refusals are pinned through
/// [`rejected_status`] and [`require_account`].
pub struct LiveCalendar;

/// Build a client over the user token store, or fail. Never a default path.
fn user_client() -> Result<BaseClient, BackendError> {
    let home = dirs::home_dir().ok_or(BackendError::Client)?;
    let store = home.join(".gworkspace-mcp").join("tokens.json");
    BaseClient::with_storage(TokenStorage::with_path(store)).map_err(|_| BackendError::Client)
}

/// Refuse an empty account before any request.
///
/// Why: trusty-gworkspace reads an empty `account` as "none given" and falls
/// back to `GWORKSPACE_ACCOUNT` or the default profile (#12453 B).
/// Test: `an_empty_account_is_refused_before_any_request`.
pub fn require_account(account: &str) -> Result<&str, BackendError> {
    if account.trim().is_empty() {
        return Err(BackendError::NoAccount);
    }
    Ok(account)
}

/// The status of a refusal trusty-gworkspace returned as data.
///
/// Why: `BaseClient` answers a 403 or 404 with `Ok({"error", "status"})`;
/// read as success, a refused write would report as done.
/// Test: `a_rejected_response_is_an_error_never_a_result`.
pub fn rejected_status(value: &Value) -> Option<u16> {
    let object = value.as_object()?;
    object.get("error")?;
    let status = object.get("status").and_then(Value::as_u64).unwrap_or(0);
    Some(u16::try_from(status).unwrap_or(0))
}

/// `value`, or the refusal it carries.
fn accepted(value: Value) -> Result<Value, BackendError> {
    match rejected_status(&value) {
        Some(status) => Err(BackendError::Rejected(status)),
        None => Ok(value),
    }
}

/// Percent-encode one URL query or path component (RFC 3986 unreserved kept).
///
/// Test: `components_are_percent_encoded`.
pub fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The `manage_events` argument object: `fields` plus the three keys this
/// module alone sets. Test: `write_arguments_always_carry_the_bound_account`.
pub fn event_args(action: &str, account: &str, calendar_id: &str, fields: Value) -> Value {
    let mut args = match fields {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    args.insert("action".into(), json!(action));
    args.insert("account".into(), json!(account));
    args.insert("calendar_id".into(), json!(calendar_id));
    Value::Object(args)
}

#[async_trait]
impl CalendarBackend for LiveCalendar {
    async fn list_events(
        &self,
        account: &str,
        calendar_id: &str,
        time_min: &str,
        time_max: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        // #12453: built here, encoded, with `singleEvents` so a recurring
        // event's instances are listed; `manage_events` list sets neither.
        let base = format!(
            "{CALENDAR_API_BASE}/calendars/{}/events?timeMin={}&timeMax={}\
             &singleEvents=true&orderBy=startTime&maxResults=250",
            encode_component(calendar_id),
            encode_component(time_min),
            encode_component(time_max),
        );
        let mut items = Vec::new();
        let mut time_zone = Value::Null;
        let mut page: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let url = match &page {
                Some(token) => format!("{base}&pageToken={}", encode_component(token)),
                None => base.clone(),
            };
            let body = client
                .get(&url, Some(account))
                .await
                .map_err(|_| BackendError::Request)?;
            let body = accepted(body)?;
            let Some(batch) = body.get("items").and_then(Value::as_array) else {
                return Err(BackendError::Unexpected);
            };
            items.extend(batch.iter().cloned());
            if let Some(zone) = body.get("timeZone") {
                time_zone = zone.clone();
            }
            match body.get("nextPageToken").and_then(Value::as_str) {
                Some(token) => page = Some(token.to_string()),
                None => return Ok(json!({"timeZone": time_zone, "items": items})),
            }
        }
        Err(BackendError::TooManyEvents)
    }

    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = event_args("create", account, calendar_id, fields);
        let body = manage_events(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn update_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let mut args = event_args("update", account, calendar_id, fields);
        if let Some(map) = args.as_object_mut() {
            map.insert("event_id".into(), json!(event_id));
        }
        let body = manage_events(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn delete_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<(), BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let mut args = event_args("delete", account, calendar_id, json!({}));
        if let Some(map) = args.as_object_mut() {
            map.insert("event_id".into(), json!(event_id));
        }
        let body = manage_events(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        let body = accepted(body)?;
        match body.get("deleted").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            _ => Err(BackendError::Unexpected),
        }
    }
}

#[cfg(test)]
#[path = "gw_backend_tests.rs"]
pub(crate) mod tests;
