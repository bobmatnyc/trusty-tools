//! `owner_event_reschedule` tests (#12453): one start and end change of one
//! owner event, only with the owner's yes, never reaching another person.
//!
//! Why: every refusal is fail-closed; each test checks the recording fake saw
//! no write (or exactly the expected one), so a branch that fell open would
//! show a call. The gate is the real `propose` / `permission` on a temporary
//! home; the yes is reached through `crate::ask::owner_turns::test_support`.
//! Synthetic `example.com` names only.
//! Test: this module IS the test.

use std::sync::Mutex;

use crate::ask::approval::store_path;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, alpha_row, alpha_source};
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{in_turn, plain_thread_id};
use crate::assistants::AssistantInstanceId;

use super::*;

const OWNER_CAL: &str = "owner-cal@example.com";
const EVENT: &str = "evtowner001";
const ASK: &str = "Resolve the clash on Monday";
const NEW_START: &str = "2026-12-07T17:00:00Z";
const NEW_END: &str = "2026-12-07T18:00:00Z";

/// One call the fake received.
#[derive(Debug, Clone, PartialEq)]
struct Call {
    op: &'static str,
    account: String,
    calendar_id: String,
    fields: Value,
}

/// An owner calendar holding one event, recording every call. An update
/// stores the new times unless `ignore_writes` is set, then answers
/// `fail_write` when set (a change that landed with its answer lost).
#[derive(Default)]
struct OwnerCalendar {
    calls: Mutex<Vec<Call>>,
    event: Mutex<Value>,
    ignore_writes: bool,
    fail_write: Option<BackendError>,
}

impl OwnerCalendar {
    fn holding(event: Value) -> Self {
        Self {
            event: Mutex::new(event),
            ..Self::default()
        }
    }

    fn record(&self, op: &'static str, account: &str, calendar: &str, fields: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(Call {
                op,
                account: account.to_string(),
                calendar_id: calendar.to_string(),
                fields,
            });
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn writes(&self) -> Vec<Call> {
        self.calls().into_iter().filter(|c| c.op != "get").collect()
    }

    fn event(&self) -> Value {
        self.event.lock().map(|e| e.clone()).unwrap_or_default()
    }

    fn set(&self, key: &str, value: Value) {
        if let Ok(mut event) = self.event.lock() {
            event[key] = value;
        }
    }
}

#[async_trait]
impl CalendarBackend for OwnerCalendar {
    async fn list_events(
        &self,
        account: &str,
        calendar_id: &str,
        _time_min: &str,
        _time_max: &str,
    ) -> Result<Value, BackendError> {
        self.record("list", account, calendar_id, Value::Null);
        Ok(json!({"timeZone": "UTC", "items": []}))
    }

    async fn get_event(&self, account: &str, cal: &str, _id: &str) -> Result<Value, BackendError> {
        self.record("get", account, cal, Value::Null);
        Ok(self.event())
    }

    async fn create_event(
        &self,
        account: &str,
        cal: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, cal, f);
        Err(BackendError::Unexpected)
    }

    async fn update_event(
        &self,
        account: &str,
        cal: &str,
        _event_id: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("update", account, cal, f.clone());
        if !self.ignore_writes {
            self.set("start", json!({"dateTime": f["start_time"]}));
            self.set("end", json!({"dateTime": f["end_time"]}));
        }
        if let Some(e) = &self.fail_write {
            return Err(e.clone());
        }
        Ok(self.event())
    }

    async fn delete_event(&self, account: &str, cal: &str, _id: &str) -> Result<(), BackendError> {
        self.record("delete", account, cal, Value::Null);
        Err(BackendError::Unexpected)
    }
}

/// A timed single event the owner calendar organizes, with no guests.
fn owner_event() -> Value {
    json!({"id": EVENT, "status": "confirmed", "summary": "Synthetic review",
           "organizer": {"email": OWNER_CAL, "self": true},
           "start": {"dateTime": "2026-12-07T15:00:00Z", "timeZone": "UTC"},
           "end": {"dateTime": "2026-12-07T16:00:00Z", "timeZone": "UTC"}})
}

fn owner_config() -> String {
    alpha_row(&format!("owner_calendar = \"{OWNER_CAL}\"\n"))
}

struct Rig {
    _accounts: tempfile::TempDir,
    _gate: tempfile::TempDir,
    home: std::path::PathBuf,
    tool: OwnerEventTool,
}

fn rig_with(config: &str, fake: Arc<OwnerCalendar>) -> Rig {
    let (dir, source) = alpha_source(config, Ok(true));
    let gate = tempfile::tempdir().expect("tempdir");
    let home = gate.path().join("alpha");
    let scope = GateScope {
        home: home.clone(),
        instance: "alpha".into(),
        fallback_thread: thread(),
    };
    Rig {
        _accounts: dir,
        _gate: gate,
        home,
        tool: OwnerEventTool::new(source, fake, scope),
    }
}

fn rig(fake: Arc<OwnerCalendar>) -> Rig {
    rig_with(&owner_config(), fake)
}

/// The plain-ask thread of instance `alpha`.
fn thread() -> String {
    plain_thread_id(&AssistantInstanceId::new("alpha").expect("id"), None)
}

fn move_args() -> Value {
    json!({"event_id": EVENT, "start": "2026-12-07T12:00:00-05:00", "end": NEW_END})
}

fn with_id(mut args: Value, id: &str) -> Value {
    args["approval_id"] = json!(id);
    args
}

/// Run `args` in the engine turn whose current owner message is `text`
/// (`None`: every owner message is already stored).
async fn say(tool: &OwnerEventTool, text: Option<&str>, args: Value) -> ToolResult {
    in_turn(engine_turn(&thread(), text), tool.execute(args)).await
}

/// The draft turn: propose, then log the turn; the answer.
async fn draft(rig: &Rig, args: Value) -> Value {
    let answer = ok_json(&say(&rig.tool, Some(ASK), args).await);
    assert_eq!(answer["status"], "permission_needed", "{answer}");
    log_owner_turn(&rig.home, None, ASK, "Reply yes to move it.");
    answer
}

fn id_of(answer: &Value) -> String {
    answer["approval_id"].as_str().expect("id").to_string()
}

fn error_text(result: &ToolResult) -> String {
    assert!(result.is_error(), "expected an error, got {result:?}");
    result.content().to_string()
}

fn ok_json(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "expected a result, got {result:?}");
    serde_json::from_str(result.content()).expect("json result")
}

/// 1, fail-closed: any key but `event_id`, `start`, `end` and `approval_id`,
/// and any malformed value, is refused before the account, the gate or Google.
#[tokio::test]
async fn the_request_shape_admits_only_a_start_and_end_change() {
    let fake = Arc::new(OwnerCalendar::holding(owner_event()));
    let rig = rig(fake.clone());
    let plus = |key: &str, value: Value| {
        let mut args = move_args();
        args[key] = value;
        args
    };
    let cases = [
        plus("action", json!("delete")),
        plus("summary", json!("New title")),
        plus("description", json!("New text")),
        plus("attendees", json!(["guest@example.com"])),
        plus("response", json!("accepted")),
        plus("calendar_id", json!(OWNER_CAL)),
        plus("account", json!("owner@example.com")),
        plus("start", json!("2026-12-07 12:00")),
        plus("start", json!("2026-12-07T12:00:00.5Z")),
        plus("end", json!("2026-12-07T16:59:59Z")),
        plus("event_id", json!("evt/../x")),
        plus("approval_id", json!("wa 1")),
        json!({"start": NEW_START, "end": NEW_END}),
    ];
    for args in cases {
        let text = error_text(&say(&rig.tool, Some(ASK), args.clone()).await);
        assert!(text.contains("not changed"), "{args} -> {text}");
    }
    assert!(parse_request(&move_args()).is_ok());
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!store_path(&rig.home).exists());
}

/// 5(a), fail-closed: a guest or another organizer is refused with the cause,
/// before the proposal and again at the yes when a guest was added since.
#[tokio::test]
async fn an_event_with_another_person_is_refused_and_not_changed() {
    let guest = json!([{"email": OWNER_CAL, "self": true}, {"email": "guest@example.com"}]);
    let organizer = json!({"email": "other@example.com", "self": false});
    for (key, value) in [("attendees", guest.clone()), ("organizer", organizer)] {
        let fake = Arc::new(OwnerCalendar::holding(owner_event()));
        fake.set(key, value);
        let rig = rig(fake.clone());
        let text = error_text(&say(&rig.tool, Some(ASK), move_args()).await);
        assert!(text.contains("another person on it"), "{key}: {text}");
        assert!(fake.writes().is_empty(), "{key}: {:?}", fake.writes());
        assert!(!store_path(&rig.home).exists(), "{key}");
    }
    let fake = Arc::new(OwnerCalendar::holding(owner_event()));
    let rig = rig(fake.clone());
    let id = id_of(&draft(&rig, move_args()).await);
    fake.set("attendees", guest);
    let text = error_text(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert!(text.contains("an attendee other than the owner"), "{text}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

/// 5(b), fail-closed: an all-day event is refused; nothing is written.
#[tokio::test]
async fn an_all_day_event_is_refused_and_not_changed() {
    let fake = Arc::new(OwnerCalendar::holding(owner_event()));
    fake.set("start", json!({"date": "2026-12-07"}));
    fake.set("end", json!({"date": "2026-12-08"}));
    let rig = rig(fake.clone());
    let text = error_text(&say(&rig.tool, Some(ASK), move_args()).await);
    assert!(text.contains("all-day"), "{text}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert!(!store_path(&rig.home).exists());
}

/// 5(c), fail-closed: a series and an instance of one are refused.
#[tokio::test]
async fn a_recurring_event_is_refused_and_not_changed() {
    for (key, value) in [
        ("recurrence", json!(["RRULE:FREQ=WEEKLY"])),
        ("recurringEventId", json!("seriesowner001")),
    ] {
        let fake = Arc::new(OwnerCalendar::holding(owner_event()));
        fake.set(key, value);
        let rig = rig(fake.clone());
        let text = error_text(&say(&rig.tool, Some(ASK), move_args()).await);
        assert!(text.contains("recurring"), "{key}: {text}");
        assert!(fake.writes().is_empty(), "{key}: {:?}", fake.writes());
        assert!(!store_path(&rig.home).exists(), "{key}");
    }
}

/// 5(d), fail-closed: with no yes as the latest owner turn — none yet,
/// another message, or a call outside any ask turn — nothing is written.
#[tokio::test]
async fn a_reschedule_without_the_owners_yes_is_refused_and_not_changed() {
    let fake = Arc::new(OwnerCalendar::holding(owner_event()));
    let rig = rig(fake.clone());
    let id = id_of(&draft(&rig, move_args()).await);
    let cases = [
        (
            say(&rig.tool, None, with_id(move_args(), &id)).await,
            "has not replied `yes`",
        ),
        (
            say(&rig.tool, Some("later"), with_id(move_args(), &id)).await,
            "not a single yes",
        ),
        (
            rig.tool.execute(with_id(move_args(), &id)).await,
            "not part of an ask turn",
        ),
    ];
    for (result, cause) in cases {
        let text = error_text(&result);
        assert!(
            text.contains("permission refused") && text.contains(cause),
            "{text}"
        );
    }
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(fake.event(), owner_event());
}

/// 5(e), fail-closed: no owner calendar, a malformed one, one equal to the
/// own calendar, or no binding at all refuses before any read or write.
#[tokio::test]
async fn a_missing_or_invalid_owner_calendar_refuses_before_any_call() {
    let missing = alpha_row("");
    let malformed = alpha_row("owner_calendar = \"cal#x@example.com\"\n");
    let same = alpha_row("calendar = \"Cal@example.com\"\nowner_calendar = \"cal@EXAMPLE.com\"\n");
    let cases = [
        (missing.as_str(), "no owner calendar is bound"),
        (malformed.as_str(), "not a calendar id"),
        (same.as_str(), "must differ"),
        ("id = \"alpha\"\n", "no gworkspace account bound"),
    ];
    for (config, cause) in cases {
        let fake = Arc::new(OwnerCalendar::holding(owner_event()));
        let rig = rig_with(config, fake.clone());
        let text = error_text(&say(&rig.tool, Some(ASK), move_args()).await);
        assert!(text.contains(cause), "{config}: {text}");
        assert!(fake.calls().is_empty(), "{config}: {:?}", fake.calls());
        assert!(!store_path(&rig.home).exists(), "{config}");
    }
}

/// 2, 3, 4: the proposal names calendar, title, current and new times; the
/// yes moves the event once on the owner calendar as the bound account, with
/// exactly the asked times, and reports the stored ones; the id is used once.
#[tokio::test]
async fn the_owners_yes_moves_the_event_once_and_reads_it_back() {
    let fake = Arc::new(OwnerCalendar::holding(owner_event()));
    let rig = rig(fake.clone());
    let answer = draft(&rig, move_args()).await;
    let display = answer["owner_display"].as_str().expect("display");
    for part in [
        OWNER_CAL,
        "Synthetic review",
        "now: 2026-12-07T15:00:00Z to 2026-12-07T16:00:00Z",
        "new: 2026-12-07T17:00:00Z to 2026-12-07T18:00:00Z",
    ] {
        assert!(display.contains(part), "{display}");
    }
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    let id = id_of(&answer);
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert_eq!(done["status"], "rescheduled_verified", "{done}");
    assert_eq!(done["verified"], true);
    assert_eq!(
        (done["stored_start"].clone(), done["stored_end"].clone()),
        (json!(NEW_START), json!(NEW_END))
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(
        (
            writes[0].op,
            writes[0].account.as_str(),
            writes[0].calendar_id.as_str()
        ),
        ("update", ALPHA_ACCOUNT, OWNER_CAL)
    );
    // #12453: `send_updates` becomes `sendUpdates=none` in trusty-gworkspace.
    assert_eq!(
        writes[0].fields,
        json!({"start_time": NEW_START, "end_time": NEW_END, "send_updates": "none"})
    );
    let again = error_text(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert!(again.contains("already used"), "{again}");
    assert_eq!(fake.writes().len(), 1);
}

/// 4, fail-closed: a read-back whose stored times differ from the asked ones
/// is a mismatch reporting the stored times, never verified.
#[tokio::test]
async fn a_read_back_that_differs_is_reported_as_a_mismatch() {
    let fake = Arc::new(OwnerCalendar {
        ignore_writes: true,
        ..OwnerCalendar::holding(owner_event())
    });
    let rig = rig(fake.clone());
    let id = id_of(&draft(&rig, move_args()).await);
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert_eq!(done["status"], "rescheduled_mismatch", "{done}");
    assert_eq!(done["verified"], false);
    assert_eq!(done["stored_start"], "2026-12-07T15:00:00Z");
    assert_eq!(done["asked_start"], NEW_START);
    assert_eq!(fake.writes().len(), 1);
}

/// 4, #12453: a change call that fails without proving nothing was applied
/// is read back once and reported as possibly changed with the stored times,
/// never "not changed"; Google's own refusal stays "not changed" with no
/// read-back.
#[tokio::test]
async fn a_failed_change_call_is_read_back_and_reported_as_possibly_changed() {
    let fake = Arc::new(OwnerCalendar {
        fail_write: Some(BackendError::Request),
        ..OwnerCalendar::holding(owner_event())
    });
    let rig = rig(fake.clone());
    let id = id_of(&draft(&rig, move_args()).await);
    let done = ok_json(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert_eq!(
        (
            done["status"].clone(),
            done["written"].clone(),
            done["verified"].clone()
        ),
        (json!("maybe_written"), json!("unknown"), json!(false)),
        "{done}"
    );
    assert_eq!(
        (done["stored_start"].clone(), done["stored_end"].clone()),
        (json!(NEW_START), json!(NEW_END))
    );
    assert_eq!(done["stored_times_are_asked"], true, "{done}");
    let note = done["note"].as_str().expect("note");
    assert!(note.contains("MAY have been written"), "{done}");
    assert!(note.contains("request failed"), "{done}");
    assert!(!note.contains("not changed"), "{done}");
    let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
    assert_eq!(ops, ["get", "get", "update", "get"]);

    let fake = Arc::new(OwnerCalendar {
        fail_write: Some(BackendError::Rejected(403)),
        ignore_writes: true,
        ..OwnerCalendar::holding(owner_event())
    });
    // #12453: the local `rig` above shadows the builder fn; name it by path.
    let rig = self::rig(fake.clone());
    let id = id_of(&draft(&rig, move_args()).await);
    let text = error_text(&say(&rig.tool, Some("yes"), with_id(move_args(), &id)).await);
    assert!(
        text.contains("not changed") && text.contains("HTTP 403"),
        "{text}"
    );
    let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
    assert_eq!(ops, ["get", "get", "update"]);
}
