//! Shared pieces of the Google Workspace ask tools (#12453).
//!
//! Why: every Google tool an assistant runs must act as the assistant's ONE
//! bound account and nothing else, and must never fall through to
//! trusty-gworkspace's `GWORKSPACE_ACCOUNT` or default-profile lookup. One
//! place owns that rule, so a new tool cannot get it wrong.
//! What: [`AccountSource`] resolves the bound gworkspace account fresh on each
//! call through [`forced_account`] over the assistant's `config.toml`
//! ([`ConfigAccountBinding`], `[gworkspace]` table). [`CalendarBackend`]
//! is the seam over Google Calendar; every method takes the account and the
//! calendar id explicitly, and [`LiveCalendar`] passes both to
//! `trusty_gworkspace` on every request. [`TasksBackend`] and [`LiveTasks`] do
//! the same for Google Tasks with the account and the task list id.
//! [`BackendError`] carries fixed text only: no token, no credential
//! reference, no Google response body.
//! Pattern for a new tool: hold an `AccountSource` and an `Arc<dyn …Backend>`,
//! resolve the account first, validate every argument, then call the backend
//! with `account.identity`. Tests swap in a recording fake.
//! Test: `crate::ask::gw_backend::tests` (fakes + helpers),
//! `crate::ask::calendar::tests`, `crate::ask::conflicts::tests`,
//! `crate::ask::tasks::tests`.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::ToolResult;
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::constants::CALENDAR_API_BASE;
use trusty_gworkspace::api::services::calendar::manage_events;
use trusty_gworkspace::api::services::tasks::{complete_task as complete_one, manage_tasks};

use super::bound_account::{AccountError, forced_account};
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;

// #13784: which create answers prove that nothing was stored.
#[path = "gw_backend/create_answer.rs"]
mod create_answer;

use create_answer::create_on;
pub(crate) use create_answer::send_create;

/// The accounts-table provider id of a Google Workspace account.
pub const GWORKSPACE_PROVIDER: &str = "gworkspace";

/// Pages of events read before a listing is refused as too large.
const MAX_LIST_PAGES: usize = 8;

/// Pages of 100 tasks read before a task listing is refused as too large.
const MAX_TASK_PAGES: usize = 8;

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
    // #12453: the texts name Google, not one service: the task tool shares them.
    /// The request failed: network, authorization or a server error.
    #[error("the Google request failed")]
    Request,
    /// Google answered with a refusal status.
    #[error("Google refused the request (HTTP {0})")]
    Rejected(u16),
    /// Google answered with a shape this tool does not understand.
    #[error("Google answered with an unexpected response")]
    Unexpected,
    /// A listing spans more events than the tool reads.
    #[error("too many events in this range; ask for a shorter range")]
    TooManyEvents,
    /// The task list holds more tasks than the tool reads.
    #[error("too many tasks on the task list to read at once")]
    TooManyTasks,
    /// #12453: the event is organized by someone else, so it is not the
    /// assistant's own event and this tool does not change it.
    #[error(
        "the event is organized by someone else; this tool changes or removes only \
         events this assistant's account organizes"
    )]
    NotOwnEvent,
    /// #12453: Google gave no organizer for the event; nothing is changed.
    #[error("Google gave no organizer for the event, so it is not changed")]
    NoOrganizer,
}

/// Whether the bound account organizes `event`, as read from its own calendar.
///
/// Why: #12453 — an event is the assistant's own only when its account
/// organizes it; an invitation on the own calendar is someone else's event.
/// What: Google's `organizer.self` is `true`. Missing or malformed organizer
/// data is `NoOrganizer`, `false` is `NotOwnEvent`: fail closed. `self` is
/// relative to the calendar the event was read from, so only a read of the
/// own calendar can prove an event own.
/// Test: `organizer_self_alone_makes_an_event_own`.
pub fn own_event(event: &Value) -> Result<(), BackendError> {
    let organizer_self = event
        .get("organizer")
        .and_then(Value::as_object)
        .and_then(|organizer| organizer.get("self"));
    match organizer_self {
        Some(Value::Bool(true)) => Ok(()),
        Some(Value::Bool(false)) => Err(BackendError::NotOwnEvent),
        // #12453: Google omits `self` when false; an organizer without it is not own.
        None if event.get("organizer").and_then(Value::as_object).is_some() => {
            Err(BackendError::NotOwnEvent)
        }
        _ => Err(BackendError::NoOrganizer),
    }
}

/// The bound gworkspace account a tool acts as, with its checked ids.
///
/// What: `identity` is the connector profile from `[gworkspace] account`;
/// the ids come from the same table, defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundAccount {
    /// The connector profile name every backend call passes as `account`.
    pub identity: String,
    /// The own calendar id the calendar tools read and write.
    pub calendar: String,
    /// The one owner calendar the conflict tool reads, when set.
    pub owner_calendar: Option<String>,
    /// The own task list id.
    pub task_list: String,
}

impl BoundAccount {
    /// The calendar this account's tools write to.
    pub fn own_calendar(&self) -> &str {
        &self.calendar
    }

    /// The one owner calendar the conflict tool may read, when set.
    pub fn owner_calendar(&self) -> Option<&str> {
        self.owner_calendar.as_deref()
    }

    /// The task list this account's task tool reads and writes.
    pub fn own_task_list(&self) -> &str {
        &self.task_list
    }
}

/// The assistant whose bound account a tool acts as.
///
/// Why: the account comes from the assistant's own `config.toml` and from no
/// tool argument; it is re-read on each call, so an owner edit takes effect
/// at once and a removed binding stops the tool.
/// What: the identity comes only through [`forced_account`] over a
/// [`ConfigAccountBinding`], the crate's one account lookup (#12453); the
/// ids come from the same `[gworkspace]` table and refuse when malformed.
/// Test: `crate::ask::calendar::tests::an_unbound_or_signed_out_account_refuses_before_any_call`.
pub struct AccountSource {
    binding: ConfigAccountBinding,
}

impl AccountSource {
    /// The live source for `home`: its `config.toml` and this host's store.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::new(ConfigAccountBinding::for_home(home))
    }

    /// A source over an explicit binding (the test seam).
    pub fn new(binding: ConfigAccountBinding) -> Self {
        Self { binding }
    }

    /// THE bound gworkspace account, or the reason there is none.
    pub async fn resolve(&self) -> Result<BoundAccount, AccountError> {
        let identity =
            forced_account(&self.binding, self.binding.assistant(), GWORKSPACE_PROVIDER)?;
        let settings = self.binding.settings()?;
        Ok(BoundAccount {
            identity,
            calendar: settings.calendar,
            owner_calendar: settings.owner_calendar,
            task_list: settings.task_list,
        })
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
/// "accessRole": <the account's role on the calendar or null>,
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

    /// #12453: one event, as stored on one calendar; read before a change.
    async fn get_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<Value, BackendError>;

    /// Create an event from `fields` (the `manage_events` create shape).
    /// #13784: `Rejected` only when the status proves nothing was stored.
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
/// #12974: crate-visible so the invite backend shares the store rule.
pub(crate) fn user_client() -> Result<BaseClient, BackendError> {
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

/// `value`, or the refusal it carries. #12974: shared with the invite backend.
pub(crate) fn accepted(value: Value) -> Result<Value, BackendError> {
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

/// The events-list URL for one page of one calendar's range.
///
/// Why: `manage_events` list sets neither `singleEvents` nor encoding, so the
/// URL is built here (#12453); a pure function so its shape is tested.
/// What: every component percent-encoded; `singleEvents=true` so a recurring
/// event's instances are listed, `orderBy=startTime`, `maxResults=250`, and
/// `pageToken` only when `page` is given.
/// Test: `the_events_list_url_is_encoded_and_carries_only_its_keys`.
pub fn events_list_url(
    calendar_id: &str,
    time_min: &str,
    time_max: &str,
    page: Option<&str>,
) -> String {
    let mut url = format!(
        "{CALENDAR_API_BASE}/calendars/{}/events?timeMin={}&timeMax={}\
         &singleEvents=true&orderBy=startTime&maxResults=250",
        encode_component(calendar_id),
        encode_component(time_min),
        encode_component(time_max),
    );
    if let Some(token) = page {
        url.push_str("&pageToken=");
        url.push_str(&encode_component(token));
    }
    url
}

/// The URL of one event on one calendar, both components encoded.
/// Test: `the_events_list_url_is_encoded_and_carries_only_its_keys`.
pub fn event_url(calendar_id: &str, event_id: &str) -> String {
    format!(
        "{CALENDAR_API_BASE}/calendars/{}/events/{}",
        encode_component(calendar_id),
        encode_component(event_id),
    )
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
        let mut items = Vec::new();
        let mut time_zone = Value::Null;
        let mut access_role = Value::Null;
        let mut page: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let url = events_list_url(calendar_id, time_min, time_max, page.as_deref());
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
            // #13784: proves that the account can read this calendar's events.
            if let Some(role) = body.get("accessRole") {
                access_role = role.clone();
            }
            match body.get("nextPageToken").and_then(Value::as_str) {
                Some(token) => page = Some(token.to_string()),
                None => {
                    return Ok(json!({"timeZone": time_zone, "accessRole": access_role,
                                     "items": items}));
                }
            }
        }
        Err(BackendError::TooManyEvents)
    }

    async fn get_event(
        &self,
        account: &str,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let body = client
            .get(&event_url(calendar_id, event_id), Some(account))
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn create_event(
        &self,
        account: &str,
        calendar_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        create_on(&client, account, calendar_id, fields).await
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

/// Google Tasks, as the task tool needs it. Account and task list explicit.
///
/// Why: the seam the tests replace, so they can assert which account and
/// which task list every call named (#12453 B, C, F).
/// What: `list_tasks` returns `{"items": [<task>...]}` with every page read,
/// completed and hidden tasks included. The write methods return the task
/// Google stored; `fields` holds flat `title`, `notes`, `due` only.
#[async_trait]
pub trait TasksBackend: Send + Sync {
    /// Every task on one task list.
    async fn list_tasks(&self, account: &str, task_list: &str) -> Result<Value, BackendError>;

    /// Create a task from `fields`.
    async fn create_task(
        &self,
        account: &str,
        task_list: &str,
        fields: Value,
    ) -> Result<Value, BackendError>;

    /// Patch one task with `fields`.
    async fn update_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError>;

    /// Mark one task completed.
    async fn complete_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
    ) -> Result<Value, BackendError>;

    /// Delete one task.
    async fn delete_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
    ) -> Result<(), BackendError>;
}

/// The live tasks backend: trusty-gworkspace's tasks code, on the user store.
///
/// Why: same store rule as [`LiveCalendar`]. trusty-gworkspace puts the list
/// and task ids into the URL path unencoded, so the tool admits only
/// `[A-Za-z0-9_-]` task ids and the `[gworkspace]` table only such list ids.
/// Test: integration only (network); its refusals are pinned through
/// [`rejected_status`], [`require_account`] and [`task_page`].
pub struct LiveTasks;

/// The `manage_tasks` / `complete_task` argument object: `fields` plus the
/// keys this module alone sets, which win over anything in `fields`.
/// Test: `task_arguments_always_carry_the_bound_account_and_list`.
pub fn task_args(
    action: &str,
    account: &str,
    task_list: &str,
    task_id: Option<&str>,
    fields: Value,
) -> Value {
    let mut args = match fields {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    args.insert("action".into(), json!(action));
    args.insert("account".into(), json!(account));
    args.insert("tasklist_id".into(), json!(task_list));
    if let Some(id) = task_id {
        args.insert("task_id".into(), json!(id));
    } else {
        args.remove("task_id");
    }
    Value::Object(args)
}

/// One page of a task listing: its tasks and the next page token.
///
/// Why: Google omits `items` on an empty list; anything else without an
/// `items` array is not a listing and must not read as "no tasks".
/// Test: `a_task_page_without_items_is_empty_only_for_a_task_listing`.
pub fn task_page(body: &Value) -> Result<(Vec<Value>, Option<String>), BackendError> {
    let items = match body.get("items") {
        Some(Value::Array(items)) => items.clone(),
        None if body.get("kind").and_then(Value::as_str) == Some("tasks#tasks") => Vec::new(),
        _ => return Err(BackendError::Unexpected),
    };
    let next = body
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    Ok((items, next))
}

#[async_trait]
impl TasksBackend for LiveTasks {
    async fn list_tasks(&self, account: &str, task_list: &str) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let mut items = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..MAX_TASK_PAGES {
            // #12453: `page_token` is percent-encoded by `manage_tasks`.
            let mut fields = json!({"max_results": 100, "show_hidden": true});
            if let Some(token) = &page {
                fields["page_token"] = json!(token);
            }
            let args = task_args("list", account, task_list, None, fields);
            let body = manage_tasks(&client, args)
                .await
                .map_err(|_| BackendError::Request)?;
            let (batch, next) = task_page(&accepted(body)?)?;
            items.extend(batch);
            match next {
                Some(token) => page = Some(token),
                None => return Ok(json!({"items": items})),
            }
        }
        Err(BackendError::TooManyTasks)
    }

    async fn create_task(
        &self,
        account: &str,
        task_list: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = task_args("create", account, task_list, None, fields);
        let body = manage_tasks(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn update_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
        fields: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = task_args("update", account, task_list, Some(task_id), fields);
        let body = manage_tasks(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn complete_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = task_args("complete", account, task_list, Some(task_id), json!({}));
        let body = complete_one(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn delete_task(
        &self,
        account: &str,
        task_list: &str,
        task_id: &str,
    ) -> Result<(), BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = task_args("delete", account, task_list, Some(task_id), json!({}));
        let body = manage_tasks(&client, args)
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
