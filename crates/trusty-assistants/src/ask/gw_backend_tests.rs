//! The recording calendar and tasks fakes, the assistant-home fixture, and the
//! shared helpers' tests (#12453).
//!
//! Why: the calendar, conflict and task tool tests assert which account and
//! which calendar or task list every backend call named, so the fakes record
//! both, and nothing
//! here reaches a network or a real token store. All names are synthetic.
//! Test: this module IS the test.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use trusty_gworkspace::api::auth::{OAuthToken, StoredToken, TokenMetadata};

use super::create_answer::created;
use super::*;
use crate::channels::accounts::{SignInCheck, SignInProbe};

/// One call the fake received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    pub op: &'static str,
    pub account: String,
    pub calendar_id: String,
    pub event_id: Option<String>,
    pub fields: Value,
}

/// A calendar backend that records every call and answers from fixtures.
#[derive(Default)]
pub(crate) struct RecordingCalendar {
    // #12453: visible so sibling tests can write `..RecordingCalendar::default()`
    // (E0451 otherwise); read it through `calls()`.
    pub(crate) calls: Mutex<Vec<Call>>,
    /// Listing answers by calendar id; an absent id answers no events.
    pub lists: HashMap<String, Result<Value, BackendError>>,
    /// The answer to every create and update; `None` echoes an event.
    pub write: Option<Result<Value, BackendError>>,
    /// The answer to every delete.
    pub delete: Option<BackendError>,
    /// #12453: the answer to every event read; `None` is an event the bound
    /// account organizes. #13784: a read of an id an earlier create carried
    /// answers that event, or 404 when `write` is set (nothing was stored).
    pub get: Option<Result<Value, BackendError>>,
}

/// An event as Google returns it to its organizer's calendar.
pub(crate) fn organized_event(id: &str, organizer_self: bool) -> Value {
    json!({"id": id, "status": "confirmed",
           "organizer": {"email": "organizer@example.com", "self": organizer_self}})
}

/// The event Google stores for the `create_event` fields `f` (#13784).
pub(crate) fn stored_event(f: &Value) -> Value {
    let id = f["event"]["id"].as_str().unwrap_or("evt-google-chose");
    json!({"id": id, "status": "confirmed", "summary": f["event"]["summary"],
           "start": {"dateTime": f["start_time"]}, "end": {"dateTime": f["end_time"]},
           "htmlLink": format!("https://calendar.example.com/event?eid={id}"),
           "organizer": {"email": "organizer@example.com", "self": true}})
}

/// #13784: what a [`StoringCalendar`] does wrong, set and changed by a test.
#[derive(Debug, Clone, Default)]
pub(crate) struct Faults {
    /// A create stores the event, then its answer is lost.
    pub lose_answer: bool,
    /// A create stores nothing and answers this.
    pub refuse_create: Option<BackendError>,
    /// A create stores nothing and never answers.
    pub hang_create: bool,
    /// Every event read answers this.
    pub fail_reads: Option<BackendError>,
    /// A field overwritten on an event as it is stored.
    pub tamper: Option<(&'static str, Value)>,
    /// Every call of this account answers 404: it cannot see the calendar.
    pub no_access: Option<&'static str>,
    /// Event reads answer 404 and a listing is empty: free/busy access only.
    pub free_busy: bool,
    /// A create answers 404 and its account has no access from then on.
    pub revoke_on_create: bool,
    /// This many event reads answer 404 before the event shows.
    pub blind_reads: usize,
}

/// A calendar that keeps what it is sent, so a lost answer can be told from a
/// lost request (#13784). A create whose id it already holds is refused, as
/// Google's 409 reaches the tool ([`BackendError::Request`]).
#[derive(Default)]
pub(crate) struct StoringCalendar {
    calls: Mutex<Vec<Call>>,
    events: Mutex<Vec<(String, Value)>>,
    faults: Mutex<Faults>,
}

impl StoringCalendar {
    /// Change what goes wrong from now on.
    pub(crate) fn fail(&self, faults: Faults) {
        *self.faults.lock().expect("faults") = faults;
    }

    fn faults(&self) -> Faults {
        self.faults.lock().expect("faults").clone()
    }

    /// Every event stored, on any calendar.
    pub(crate) fn stored(&self) -> Vec<Value> {
        let events = self.events.lock().expect("events");
        events.iter().map(|(_, event)| event.clone()).collect()
    }

    /// Put `event` on `calendar`, as a late landing does.
    pub(crate) fn land(&self, calendar: &str, event: Value) {
        let mut events = self.events.lock().expect("events");
        events.push((calendar.to_string(), event));
    }

    /// The fields of every create sent, landed or not.
    pub(crate) fn creates(&self) -> Vec<Value> {
        self.of("create").into_iter().map(|c| c.fields).collect()
    }

    /// Every call of `op`.
    pub(crate) fn of(&self, op: &str) -> Vec<Call> {
        let calls = self.calls.lock().expect("calls");
        calls.iter().filter(|c| c.op == op).cloned().collect()
    }

    fn record(&self, op: &'static str, account: &str, cal: &str, id: Option<&str>, f: Value) {
        self.calls.lock().expect("calls").push(Call {
            op,
            account: account.to_string(),
            calendar_id: cal.to_string(),
            event_id: id.map(str::to_string),
            fields: f,
        });
    }

    fn find(&self, calendar: &str, id: &str) -> Option<Value> {
        let events = self.events.lock().expect("events");
        let held = events.iter().find(|(c, e)| c == calendar && e["id"] == id);
        held.map(|(_, event)| event.clone())
    }

    /// What Google lists: cancelled events and those outside the range not.
    fn listed(&self, calendar: &str, min: &str, max: &str) -> Vec<Value> {
        let at = |raw: Option<&str>| raw.and_then(|r| chrono::DateTime::parse_from_rfc3339(r).ok());
        let events = self.events.lock().expect("events");
        let held = events.iter().filter(|(c, e)| {
            c == calendar
                && e["status"] != "cancelled"
                && at(e["start"]["dateTime"].as_str()) < at(Some(max))
                && at(e["end"]["dateTime"].as_str()) > at(Some(min))
        });
        held.map(|(_, event)| event.clone()).collect()
    }

    /// Whether this event read is one of the first `blind_reads`.
    fn blind(&self) -> bool {
        let mut faults = self.faults.lock().expect("faults");
        let blind = faults.blind_reads > 0;
        faults.blind_reads = faults.blind_reads.saturating_sub(1);
        blind
    }
}

#[async_trait]
impl CalendarBackend for StoringCalendar {
    async fn list_events(
        &self,
        account: &str,
        cal: &str,
        min: &str,
        max: &str,
    ) -> Result<Value, BackendError> {
        self.record("list", account, cal, None, json!({}));
        let faults = self.faults();
        if faults.no_access == Some(account) {
            return Err(BackendError::Rejected(404));
        }
        if let Some(e) = faults.fail_reads {
            return Err(e);
        }
        if faults.free_busy {
            return Ok(json!({"timeZone": "UTC", "accessRole": "freeBusyReader", "items": []}));
        }
        let items = self.listed(cal, min, max);
        Ok(json!({"timeZone": "UTC", "accessRole": "writer", "items": items}))
    }

    async fn get_event(&self, account: &str, cal: &str, id: &str) -> Result<Value, BackendError> {
        self.record("get", account, cal, Some(id), json!({}));
        let faults = self.faults();
        if faults.no_access == Some(account) || faults.free_busy || self.blind() {
            return Err(BackendError::Rejected(404));
        }
        match faults.fail_reads {
            Some(e) => Err(e),
            None => self.find(cal, id).ok_or(BackendError::Rejected(404)),
        }
    }

    async fn create_event(
        &self,
        account: &str,
        cal: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, cal, None, f.clone());
        let faults = self.faults();
        if faults.hang_create {
            std::future::pending::<()>().await;
        }
        if faults.revoke_on_create {
            self.faults.lock().expect("faults").no_access = Some(ALPHA_ACCOUNT);
        }
        if faults.revoke_on_create || faults.no_access == Some(account) {
            return Err(BackendError::Rejected(404));
        }
        if let Some(e) = faults.refuse_create {
            return Err(e);
        }
        let mut event = stored_event(&f);
        let id = event["id"].as_str().unwrap_or_default().to_string();
        if self.find(cal, &id).is_some() {
            return Err(BackendError::Request);
        }
        if let Some((key, value)) = faults.tamper {
            event[key] = value;
        }
        self.land(cal, event.clone());
        if faults.lose_answer {
            return Err(BackendError::Request);
        }
        Ok(event)
    }

    async fn update_event(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Value,
    ) -> Result<Value, BackendError> {
        Err(BackendError::Unexpected)
    }

    async fn delete_event(&self, _: &str, _: &str, _: &str) -> Result<(), BackendError> {
        Err(BackendError::Unexpected)
    }
}

/// A calendar whose creates go through the real Google client to a loopback
/// stub (#13784); one the stub accepts is stored, and reads go to the store.
pub(crate) struct LoopbackCalendar {
    store: Arc<StoringCalendar>,
    client: BaseClient,
    /// Creates the stub received.
    pub hits: Arc<AtomicUsize>,
    _tokens: tempfile::TempDir,
}

impl LoopbackCalendar {
    /// The `n`th create is answered with the `n`th status and body; the last
    /// answer repeats.
    pub(crate) async fn answering(
        store: Arc<StoringCalendar>,
        answers: Vec<(u16, &'static str)>,
    ) -> Self {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let app = axum::Router::new().fallback(move || {
            let n = seen.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
            let (status, body) = answers[n];
            let status = axum::http::StatusCode::from_u16(status).expect("status");
            async move { (status, body) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });

        let now = chrono::Utc::now();
        let token = StoredToken {
            version: 1,
            metadata: TokenMetadata {
                service_name: ALPHA_ACCOUNT.into(),
                provider: "google".into(),
                created_at: now,
                last_refreshed: None,
                email: None,
                is_default: false,
            },
            token: OAuthToken {
                access_token: "synthetic".into(),
                refresh_token: None,
                expires_at: now + chrono::Duration::hours(1),
                scopes: Vec::new(),
                token_type: "Bearer".into(),
            },
        };
        let tokens = tempfile::tempdir().expect("tempdir");
        let storage = TokenStorage::with_path(tokens.path().join("tokens.json"));
        storage
            .save(&HashMap::from([(ALPHA_ACCOUNT.to_string(), token)]))
            .expect("token");
        let client = BaseClient::with_storage(storage)
            .and_then(|client| client.with_loopback_root(&format!("http://{addr}")))
            .expect("client");
        Self {
            store,
            client,
            hits,
            _tokens: tokens,
        }
    }
}

#[async_trait]
impl CalendarBackend for LoopbackCalendar {
    async fn list_events(
        &self,
        account: &str,
        cal: &str,
        min: &str,
        max: &str,
    ) -> Result<Value, BackendError> {
        self.store.list_events(account, cal, min, max).await
    }

    async fn get_event(&self, account: &str, cal: &str, id: &str) -> Result<Value, BackendError> {
        self.store.get_event(account, cal, id).await
    }

    async fn create_event(
        &self,
        account: &str,
        cal: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        create_on(&self.client, account, cal, f.clone()).await?;
        self.store.create_event(account, cal, f).await
    }

    async fn update_event(
        &self,
        account: &str,
        cal: &str,
        id: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.store.update_event(account, cal, id, f).await
    }

    async fn delete_event(&self, account: &str, cal: &str, id: &str) -> Result<(), BackendError> {
        self.store.delete_event(account, cal, id).await
    }
}

impl RecordingCalendar {
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, op: &'static str, account: &str, calendar: &str, id: Option<&str>, f: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(Call {
                op,
                account: account.to_string(),
                calendar_id: calendar.to_string(),
                event_id: id.map(str::to_string),
                fields: f,
            });
        }
    }

    fn written(&self) -> Result<Value, BackendError> {
        match &self.write {
            Some(answer) => answer.clone(),
            None => Ok(json!({"id": "evt001", "status": "confirmed", "summary": "Synthetic"})),
        }
    }
}

#[async_trait]
impl CalendarBackend for RecordingCalendar {
    async fn list_events(
        &self,
        account: &str,
        calendar_id: &str,
        time_min: &str,
        time_max: &str,
    ) -> Result<Value, BackendError> {
        let range = json!({"time_min": time_min, "time_max": time_max});
        self.record("list", account, calendar_id, None, range);
        match self.lists.get(calendar_id) {
            Some(answer) => answer.clone(),
            None => Ok(json!({"timeZone": "UTC", "items": []})),
        }
    }

    async fn get_event(&self, account: &str, cal: &str, id: &str) -> Result<Value, BackendError> {
        self.record("get", account, cal, Some(id), json!({}));
        let sent = self.calls().into_iter().find(|c| {
            c.op == "create" && c.fields["event"]["id"] == id // #13784
        });
        if let Some(create) = sent {
            return match &self.write {
                None => Ok(stored_event(&create.fields)),
                Some(_) => Err(BackendError::Rejected(404)),
            };
        }
        match &self.get {
            Some(answer) => answer.clone(),
            None => Ok(organized_event(id, true)),
        }
    }

    async fn create_event(
        &self,
        account: &str,
        cal: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, cal, None, f);
        self.written()
    }

    async fn update_event(
        &self,
        account: &str,
        cal: &str,
        event_id: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("update", account, cal, Some(event_id), f);
        self.written()
    }

    async fn delete_event(&self, account: &str, cal: &str, id: &str) -> Result<(), BackendError> {
        self.record("delete", account, cal, Some(id), json!({}));
        match &self.delete {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

/// One call the tasks fake received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TaskCall {
    pub op: &'static str,
    pub account: String,
    pub task_list: String,
    pub task_id: Option<String>,
    pub fields: Value,
}

/// A tasks backend that records every call and answers from fixtures.
#[derive(Default)]
pub(crate) struct RecordingTasks {
    // #12453: visible for `..RecordingTasks::default()`; read it through `calls()`.
    pub(crate) calls: Mutex<Vec<TaskCall>>,
    /// The answer to every listing; `None` answers no tasks.
    pub list: Option<Result<Value, BackendError>>,
    /// The answer to every create, update and complete; `None` echoes a task.
    pub write: Option<Result<Value, BackendError>>,
    /// The answer to every delete.
    pub delete: Option<BackendError>,
}

impl RecordingTasks {
    pub(crate) fn calls(&self) -> Vec<TaskCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, op: &'static str, account: &str, list: &str, id: Option<&str>, f: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(TaskCall {
                op,
                account: account.to_string(),
                task_list: list.to_string(),
                task_id: id.map(str::to_string),
                fields: f,
            });
        }
    }

    fn written(&self) -> Result<Value, BackendError> {
        match &self.write {
            Some(answer) => answer.clone(),
            None => Ok(json!({"id": "task001", "title": "Synthetic", "status": "needsAction"})),
        }
    }
}

#[async_trait]
impl TasksBackend for RecordingTasks {
    async fn list_tasks(&self, account: &str, list: &str) -> Result<Value, BackendError> {
        self.record("list", account, list, None, json!({}));
        match &self.list {
            Some(answer) => answer.clone(),
            None => Ok(json!({"items": []})),
        }
    }

    async fn create_task(
        &self,
        account: &str,
        list: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, list, None, f);
        self.written()
    }

    async fn update_task(
        &self,
        account: &str,
        list: &str,
        task_id: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("update", account, list, Some(task_id), f);
        self.written()
    }

    async fn complete_task(
        &self,
        account: &str,
        list: &str,
        id: &str,
    ) -> Result<Value, BackendError> {
        self.record("complete", account, list, Some(id), json!({}));
        self.written()
    }

    async fn delete_task(&self, account: &str, list: &str, id: &str) -> Result<(), BackendError> {
        self.record("delete", account, list, Some(id), json!({}));
        match &self.delete {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

/// A probe with one fixed answer.
pub(crate) struct FixedProbe(pub Result<bool, &'static str>);

impl SignInProbe for FixedProbe {
    fn signed_in(&self, _check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        self.0
    }
}

/// The home of assistant `alpha` under `root`, with `config` as its
/// `config.toml`.
pub(crate) fn alpha_home(root: &std::path::Path, config: &str) -> AssistantHome {
    let id = crate::assistants::AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root, id);
    std::fs::create_dir_all(home.path()).expect("home dir");
    std::fs::write(home.config_path(), config).expect("config.toml");
    home
}

/// One assistant `alpha` whose `config.toml` is `config`.
pub(crate) fn alpha_source(
    config: &str,
    probe: Result<bool, &'static str>,
) -> (tempfile::TempDir, AccountSource) {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = alpha_home(dir.path(), config);
    let binding = ConfigAccountBinding::with_probe(&home, Arc::new(FixedProbe(probe)));
    (dir, AccountSource::new(binding))
}

/// The connector profile the tool tests bind.
pub(crate) const ALPHA_ACCOUNT: &str = "alpha-cal";

/// A `config.toml` binding [`ALPHA_ACCOUNT`], plus `extra` lines of the
/// `[gworkspace]` table.
pub(crate) fn alpha_row(extra: &str) -> String {
    format!("id = \"alpha\"\n\n[gworkspace]\naccount = \"{ALPHA_ACCOUNT}\"\n{extra}")
}

/// #12453 B: an empty account never reaches trusty-gworkspace.
#[test]
fn an_empty_account_is_refused_before_any_request() {
    assert_eq!(require_account(""), Err(BackendError::NoAccount));
    assert_eq!(require_account("  "), Err(BackendError::NoAccount));
    assert_eq!(require_account(ALPHA_ACCOUNT), Ok(ALPHA_ACCOUNT));
}

/// #12453 D, fail-closed: a 403/404 returned as data is a refusal.
#[test]
fn a_rejected_response_is_an_error_never_a_result() {
    let refused = json!({"error": "synthetic body", "status": 404});
    assert_eq!(rejected_status(&refused), Some(404));
    assert_eq!(accepted(refused), Err(BackendError::Rejected(404)));
    assert_eq!(rejected_status(&json!({"id": "evt001"})), None);
    let text = BackendError::Rejected(403).to_string();
    assert!(!text.contains("synthetic body"), "{text}");
}

/// #13784: a create is refused only by a status read from the start of the
/// client's own error text, or given as data; a status quoted in a body, a
/// refusal without a status and any other error are not.
#[test]
fn only_a_listed_status_is_a_refused_create() {
    let failed = |text: &str| created(Err(anyhow::anyhow!("{text}")));
    for status in [400, 401, 429] {
        let text = format!("google api error {status} Synthetic: body");
        assert_eq!(failed(&text), Err(BackendError::Rejected(status)));
    }
    for text in [
        "google api error 409 Conflict: google api error 400 Bad Request: x",
        "google api error 503 Service Unavailable: 400",
        "google api error : 400",
        "parse response JSON: google api error 400 Bad Request: x",
        "error sending request",
    ] {
        assert_eq!(failed(text), Err(BackendError::Request), "{text}");
    }
    let refused = |status: u16| created(Ok(json!({"error": "x", "status": status})));
    assert_eq!(refused(403), Err(BackendError::Rejected(403)));
    assert_eq!(refused(409), Err(BackendError::Unexpected));
    let bare = created(Ok(json!({"error": "x"})));
    assert_eq!(bare, Err(BackendError::Unexpected));
    let event = json!({"id": "evt001"});
    assert_eq!(created(Ok(event.clone())), Ok(event));
}

/// #12453 B: the three keys the backend sets win over anything in `fields`.
#[test]
fn write_arguments_always_carry_the_bound_account() {
    let stray = json!({"account": "other", "calendar_id": "other-cal", "summary": "S"});
    let args = event_args("create", ALPHA_ACCOUNT, "primary", stray);
    assert_eq!(args["account"], ALPHA_ACCOUNT);
    assert_eq!(args["calendar_id"], "primary");
    assert_eq!(args["action"], "create");
    assert_eq!(args["summary"], "S");
}

/// Query and path components cannot add a parameter or a path segment.
#[test]
fn components_are_percent_encoded() {
    assert_eq!(
        encode_component("2026-12-06T05:00:00+00:00"),
        "2026-12-06T05%3A00%3A00%2B00%3A00"
    );
    assert_eq!(encode_component("a/b&c=d"), "a%2Fb%26c%3Dd");
    assert_eq!(encode_component("cal@example.com"), "cal%40example.com");
}

/// #12453 B, C: the account, list and task id the backend sets win over
/// anything in `fields`; a call with no task id carries none.
#[test]
fn task_arguments_always_carry_the_bound_account_and_list() {
    let stray = json!({"account": "other", "tasklist_id": "other-list",
                       "task_id": "other-task", "title": "T"});
    let args = task_args(
        "update",
        ALPHA_ACCOUNT,
        "@default",
        Some("task001"),
        stray.clone(),
    );
    assert_eq!(args["account"], ALPHA_ACCOUNT);
    assert_eq!(args["tasklist_id"], "@default");
    assert_eq!(args["task_id"], "task001");
    assert_eq!(args["action"], "update");
    assert_eq!(args["title"], "T");
    let args = task_args("create", ALPHA_ACCOUNT, "@default", None, stray);
    assert!(args.get("task_id").is_none(), "{args}");
}

/// #12453 E, fail-closed: only a task listing may lack `items`; any other
/// body is an error, never an empty list.
#[test]
fn a_task_page_without_items_is_empty_only_for_a_task_listing() {
    let page = json!({"kind": "tasks#tasks", "items": [{"id": "task001"}],
                      "nextPageToken": "page-2"});
    let (items, next) = task_page(&page).expect("a page");
    assert_eq!(items.len(), 1);
    assert_eq!(next.as_deref(), Some("page-2"));
    let (items, next) = task_page(&json!({"kind": "tasks#tasks"})).expect("empty list");
    assert!(items.is_empty() && next.is_none());
    for body in [
        json!({}),
        json!(null),
        json!({"kind": "tasks#task"}),
        json!({"items": {}}),
    ] {
        assert_eq!(task_page(&body), Err(BackendError::Unexpected), "{body}");
    }
}

/// #12453, fail-closed: only `organizer.self == true` is own; another
/// organizer is not, and missing or malformed organizer data is not either.
#[test]
fn organizer_self_alone_makes_an_event_own() {
    assert_eq!(own_event(&organized_event("evt001", true)), Ok(()));
    let cases = [
        (organized_event("evt001", false), BackendError::NotOwnEvent),
        (
            json!({"id": "evt001", "organizer": {"email": "someone@example.com"}}),
            BackendError::NotOwnEvent,
        ),
        (json!({"id": "evt001"}), BackendError::NoOrganizer),
        (
            json!({"id": "evt001", "organizer": "organizer@example.com"}),
            BackendError::NoOrganizer,
        ),
        (
            json!({"id": "evt001", "organizer": {"self": "true"}}),
            BackendError::NoOrganizer,
        ),
        (json!(null), BackendError::NoOrganizer),
    ];
    for (event, want) in cases {
        assert_eq!(own_event(&event), Err(want), "{event}");
    }
}

/// #12453: the events-list URL encodes every component, carries
/// `singleEvents=true`, and holds no query key beyond its own.
#[test]
fn the_events_list_url_is_encoded_and_carries_only_its_keys() {
    let url = events_list_url(
        "cal@example.com",
        "2026-12-07T00:00:00+01:00",
        "2026-12-08T00:00:00+01:00",
        None,
    );
    let (path, query) = url.split_once('?').expect("a query");
    assert_eq!(
        path,
        format!("{CALENDAR_API_BASE}/calendars/cal%40example.com/events")
    );
    let pairs: Vec<&str> = query.split('&').collect();
    assert_eq!(
        pairs,
        [
            "timeMin=2026-12-07T00%3A00%3A00%2B01%3A00",
            "timeMax=2026-12-08T00%3A00%3A00%2B01%3A00",
            "singleEvents=true",
            "orderBy=startTime",
            "maxResults=250",
        ]
    );
    let paged = events_list_url("primary", "a", "b", Some("tok/en=1&x"));
    let (_, query) = paged.split_once('?').expect("a query");
    let pairs: Vec<&str> = query.split('&').collect();
    assert_eq!(pairs.len(), 6, "{paged}");
    assert_eq!(pairs[5], "pageToken=tok%2Fen%3D1%26x");
    assert_eq!(
        event_url("cal@example.com", "evt001"),
        format!("{CALENDAR_API_BASE}/calendars/cal%40example.com/events/evt001")
    );
}
