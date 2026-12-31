//! The present title of an event or task that a proposed write names by its id.
//!
//! Why: the owner approves an event or a task he knows by its title, and the
//! title is read by code, stored with the action and covered by the approval.
//! No network, prompt or Keychain is reached: the Google backends are the
//! recording fakes, the inner write is a counting fake, the gate is `TestGate`.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::ToolRegistry;

use super::approved_write_tests::{CountingWrite, FakeRunner};
use super::{bound_to, instance};
use crate::ask::approval::prompt::{LIMIT, named_line};
use crate::ask::archive_eligibility::{FactsCheck, no_code_facts};
use crate::ask::calendar::CALENDAR_TOOL_NAME;
use crate::ask::gw_backend::tests::{FixedProbe, RecordingCalendar, RecordingTasks};
use crate::ask::gw_backend::{AccountSource, BackendError, CalendarBackend};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::approved_write::named_item::{
    EventKind, ItemReader, NamedItem, READ_LIMIT, sealed_text,
};
use crate::ask::tools::approved_write::store::{ActionRecord, fold, store_path};
use crate::ask::tools::approved_write::{
    ActionError, ActionStep, StoredAction, approve_action_step, wrap_with_items,
};
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;
use crate::handoff::approval_gate::PresenceGate;
use crate::handoff::ledger::LockedJsonl;
use crate::handoff::tests::TestGate;

const THREAD: &str = "ta-ask:izzie";
const ACCOUNT: &str = "acct-a";
const UNREAD_EVENT: &str =
    r#"Delete event or series id "evt001" (its title, time and guests could not be read)"#;

/// An instance whose own `config.toml` binds `account`, with `rows` as its
/// `[write_classes]`.
fn home_bound(tmp: &tempfile::TempDir, account: &str, rows: &str) -> AssistantHome {
    let home = instance(tmp);
    let seeded = std::fs::read_to_string(home.config_path()).expect("config.toml");
    let table = format!("[gworkspace]\naccount = \"{account}\"\n\n[write_classes]\n{rows}\n");
    std::fs::write(home.config_path(), format!("{seeded}\n{table}")).expect("write config.toml");
    home
}

/// The two wrapped Google tools of `home`, over two recording backends.
struct Desk {
    calendar: Arc<RecordingCalendar>,
    tasks: Arc<RecordingTasks>,
    registry: ToolRegistry,
    /// The calls that reached a tool without an approval.
    ran: Arc<Mutex<Vec<Value>>>,
}

/// A reader of `home`'s bound account over `calendar` and `tasks`.
fn reader(
    home: &AssistantHome,
    calendar: Arc<dyn CalendarBackend>,
    tasks: Arc<RecordingTasks>,
) -> ItemReader {
    let binding = ConfigAccountBinding::with_probe(home, Arc::new(FixedProbe(Ok(true))));
    ItemReader::new(AccountSource::new(binding), calendar, tasks)
}

impl Desk {
    /// `event` answers each event read, `list` each task listing.
    fn new(
        home: &AssistantHome,
        event: Result<Value, BackendError>,
        list: Result<Value, BackendError>,
    ) -> Self {
        let calendar = Arc::new(RecordingCalendar {
            get: Some(event),
            ..RecordingCalendar::default()
        });
        let tasks = Arc::new(RecordingTasks {
            list: Some(list),
            ..RecordingTasks::default()
        });
        let ran = Arc::new(Mutex::new(Vec::new()));
        let mut registry = ToolRegistry::new();
        for name in [CALENDAR_TOOL_NAME, TASKS_TOOL_NAME] {
            registry.register(Arc::new(CountingWrite {
                name,
                calls: Arc::clone(&ran),
            }));
        }
        let read_from: Arc<dyn CalendarBackend> = calendar.clone();
        let items = Arc::new(reader(home, read_from, Arc::clone(&tasks)));
        let registry = wrap_with_items(
            registry,
            home,
            "ta-ask:test",
            bound_to(ACCOUNT),
            no_code_facts(),
            Some(items),
        );
        Self {
            calendar,
            tasks,
            registry,
            ran,
        }
    }

    /// The pending answer to `args` of `tool`, called in an owner turn.
    async fn propose(&self, tool: &str, args: &Value) -> Value {
        let call = self.registry.dispatch(tool, args.clone());
        let out = in_turn(engine_turn(THREAD, None), call).await;
        assert!(!out.is_error(), "{}", out.content());
        let answer: Value = serde_json::from_str(out.content()).expect("pending json");
        assert_eq!(answer["status"], "pending_approval", "{answer}");
        assert!(self.ran.lock().expect("ran").is_empty());
        answer
    }

    /// Each backend call so far, as operation and account.
    fn reads(&self) -> Vec<(&'static str, String)> {
        let events = self.calendar.calls().into_iter().map(|c| (c.op, c.account));
        let tasks = self.tasks.calls().into_iter().map(|c| (c.op, c.account));
        events.chain(tasks).collect()
    }
}

/// The id of a pending answer.
fn id_of(answer: &Value) -> String {
    answer["id"].as_str().expect("id").to_string()
}

/// The stored action `id` of `home`.
fn stored(home: &AssistantHome, id: &str) -> StoredAction {
    let log = LockedJsonl::<ActionRecord>::open_blocking(&store_path(home)).expect("open store");
    fold(log.records()).remove(id).expect("stored action")
}

/// Approve `id`: the line of the dialog, and the arguments that ran.
async fn approve(home: &AssistantHome, id: &str) -> (String, Vec<Value>) {
    let (gate, runner) = (TestGate::granted(), FakeRunner::ok());
    approve_action_step(home, id, true, &gate.gate(), &runner)
        .await
        .expect("approve");
    let asked = gate.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let lead = format!("approve request `{id}`: ");
    let line = asked[0].strip_prefix(&lead).expect("the dialog's lead");
    (line.to_string(), runner.seen())
}

/// Event `evt001` on 2026-10-01 with `title` and `guests`, as Google sends it.
fn event(title: Option<&str>, guests: &[&str]) -> Value {
    let mut attendees = vec![json!({"email": "own@example.com", "self": true})];
    attendees.extend(guests.iter().map(|who| json!({"email": who})));
    let mut event = json!({
        "id": "evt001", "status": "confirmed", "attendees": attendees,
        "start": {"dateTime": "2026-10-01T10:00:00+02:00"},
        "end": {"dateTime": "2026-10-01T10:30:00+02:00"},
    });
    if let Some(title) = title {
        event["summary"] = json!(title);
    }
    event
}

/// A listing with another task and task `t1` named `title`.
fn listing(title: &str) -> Value {
    json!({"items": [{"id": "t0", "title": "Other"}, {"id": "t1", "title": title}]})
}

fn delete_event() -> Value {
    json!({"action": "delete", "event_id": "evt001"})
}

fn delete_task() -> Value {
    json!({"action": "delete", "task_id": "t1"})
}

/// A change with a guest and no title; `moved` gives it a new time.
fn change_event(moved: bool) -> Value {
    let mut args =
        json!({"action": "update", "event_id": "evt001", "attendees": ["guest1@example.com"]});
    if moved {
        args["start"] = json!("2026-10-02T10:00:00+02:00");
        args["end"] = json!("2026-10-02T10:30:00+02:00");
    }
    args
}

/// A delete shows the title, time and guests read as the bound account, with
/// one read and no write, and runs exactly the proposed arguments. Hidden
/// characters and quotes of a title show as codes; the id shows only when
/// there is no title.
#[tokio::test]
async fn a_deletion_shows_what_was_read() {
    let two = ["guest1@example.com", "guest2@example.com"];
    let cases = [
        (
            event(Some("Team sync"), &two),
            r#"Delete event "Team sync", 2026-10-01 10:00 to 10:30 (+02:00); guests guest1@example.com, guest2@example.com"#,
        ),
        (
            event(Some("Hi\u{202e} \"x\"\nend"), &[]),
            r#"Delete event "Hi\u{202e} \u{22}x\u{22}\u{a}end", 2026-10-01 10:00 to 10:30 (+02:00); guests none"#,
        ),
        (
            event(None, &[]),
            r#"Delete event id "evt001", 2026-10-01 10:00 to 10:30 (+02:00); guests none; no title"#,
        ),
    ];
    for (event, want) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home_bound(&tmp, ACCOUNT, "");
        let desk = Desk::new(&home, Ok(event), Ok(listing("Buy milk")));
        let answer = desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await;
        let (line, ran) = approve(&home, &id_of(&answer)).await;
        assert_eq!(line, want);
        assert_eq!(ran, [delete_event()]);
        assert_eq!(desk.reads(), [("get", ACCOUNT.to_string())]);
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let desk = Desk::new(&home, Ok(event(None, &[])), Ok(listing("Buy milk")));
    let answer = desk.propose(TASKS_TOOL_NAME, &delete_task()).await;
    let (line, ran) = approve(&home, &id_of(&answer)).await;
    assert_eq!(line, r#"Delete a task: title "Buy milk""#);
    assert_eq!(ran, [delete_task()]);
    assert_eq!(desk.reads(), [("list", ACCOUNT.to_string())]);
}

/// A change with no new title shows the present title and time and runs
/// exactly the proposed arguments.
#[tokio::test]
async fn an_untitled_change_shows_the_present_title_and_time() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let now = event(Some("Team sync"), &["guest2@example.com"]);
    let desk = Desk::new(&home, Ok(now), Ok(listing("Buy milk")));
    let cases = [
        (
            false,
            r#"Change event "Team sync" of 2026-10-01 10:00 to 10:30 (+02:00); guests guest1@example.com"#,
        ),
        (
            true,
            r#"Change event "Team sync" to 2026-10-02 10:00 to 10:30 (+02:00), was 2026-10-01 10:00; guests guest1@example.com"#,
        ),
    ];
    for (moved, want) in cases {
        let args = change_event(moved);
        let answer = desk.propose(CALENDAR_TOOL_NAME, &args).await;
        let (line, ran) = approve(&home, &id_of(&answer)).await;
        assert_eq!(line, want);
        assert_eq!(ran, [args]);
    }
    let read = ("get", ACCOUNT.to_string());
    assert_eq!(desk.reads(), [read.clone(), read]);
}

/// A new title shows after the present one, a failed read says so, and in a
/// full line the present title gives way before the new one. Each line says
/// "time unchanged", or "moved to" before a new time.
#[tokio::test]
async fn a_new_title_shows_beside_the_present_one() {
    let single = || event(Some("Standup"), &[]);
    let mut gone = single();
    gone["status"] = json!("cancelled");
    let (old, new) = ("o".repeat(300), "n".repeat(300));
    let cases = [
        (single(), false, "Daily sync"),
        (single(), true, "Daily"),
        (series(Some("Standup"), &[]), false, "Daily sync"),
        (series(Some("Standup"), &[]), true, "Daily"),
        (gone.clone(), false, "Daily sync"),
        (gone.clone(), true, "Daily"),
        (series(Some(&old), &[]), false, new.as_str()),
        (series(Some(&old), &[]), true, new.as_str()),
        (event(Some(&old), &[]), true, new.as_str()),
    ];
    let wants = [
        r#"event "Standup" to "Daily sync", time unchanged; guests guest1@example.com"#,
        r#"event "Standup" to "Daily", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests guest1@example.com; 1 more field"#,
        r#"the whole series "Standup" to "Daily sync", time unchanged, since 2024-01-08 10:00; guests guest1@example.com"#,
        r#"the whole series to "Daily", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests guest1@example.c…; 2 more fields"#,
        r#"event or series (title unread) to "Daily sync", time unchanged; guests guest1@example.com; 1 more field"#,
        r#"event or series (title unread) to "Daily", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests gue…; 1 more field"#,
        r#"the whole series "oooooooo…" to "nnnnnnnnnnnnnnnnn…" (+283 characters), time unchanged; guests guest1@example.com"#,
        r#"the whole series to "nnnnnnnnn…", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests guest1@exam…; 2 more fields"#,
        r#"event to "nnnnnnnnnnnnnn…", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests guest1@example.com; 2 more fields"#,
    ];
    let want = r#"Change event or series id "ev…", moved to 2026-10-02 10:00 to 10:30 (+02:00); guests guest1@example.c…; title unreadable"#;
    assert_eq!(shown(gone, change_event(true)).await.0, want);
    for ((held, moved, title), want) in cases.into_iter().zip(wants) {
        let mut args = change_event(moved);
        args["summary"] = json!(title);
        assert_eq!(shown(held, args).await.0, format!("Change {want}"));
    }
}

/// A refused read, an answer that is not the item, a cancelled event and
/// another bound account all leave the action proposable; the dialog and the
/// answer say that the title could not be read and give no reason.
#[tokio::test]
async fn a_failed_read_is_said_without_its_reason() {
    let refused = || Err(BackendError::Rejected(403));
    let reason = BackendError::Rejected(403).to_string();
    let mut other = event(Some("Team sync"), &[]);
    other["id"] = json!("evt002");
    let mut cancelled = event(Some("Team sync"), &[]);
    cancelled["status"] = json!("cancelled");
    let held = || Ok(event(Some("Team sync"), &[]));
    let changed = r#"Change event or series id "evt001", time unchanged; guests guest1@example.com; title could not be read"#;
    let (event_tool, task_tool) = (CALENDAR_TOOL_NAME, TASKS_TOOL_NAME);
    let no_task = "Delete a task: task_id t1; title could not be read";
    let empty = || Ok(json!({"items": []}));
    let cases = [
        (
            ACCOUNT,
            event_tool,
            delete_event(),
            refused(),
            empty(),
            UNREAD_EVENT,
        ),
        (
            ACCOUNT,
            event_tool,
            delete_event(),
            Ok(other),
            empty(),
            UNREAD_EVENT,
        ),
        (
            ACCOUNT,
            event_tool,
            delete_event(),
            Ok(cancelled),
            empty(),
            UNREAD_EVENT,
        ),
        (
            "acct-b",
            event_tool,
            delete_event(),
            held(),
            empty(),
            UNREAD_EVENT,
        ),
        (
            ACCOUNT,
            event_tool,
            change_event(false),
            refused(),
            empty(),
            changed,
        ),
        (
            ACCOUNT,
            task_tool,
            delete_task(),
            held(),
            refused(),
            no_task,
        ),
        (ACCOUNT, task_tool, delete_task(), held(), empty(), no_task),
    ];
    for (account, tool, args, event, list, want) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home_bound(&tmp, account, "");
        let desk = Desk::new(&home, event, list);
        let answer = desk.propose(tool, &args).await;
        let note = json!({"title": null, "note": "its title could not be read"});
        assert_eq!(answer["item"], note, "{answer}");
        assert!(!answer.to_string().contains(&reason), "{answer}");
        assert!(!answer.to_string().contains("Team sync"), "{answer}");
        assert_eq!(desk.reads().is_empty(), account != ACCOUNT);
        let (line, ran) = approve(&home, &id_of(&answer)).await;
        assert_eq!(line, want);
        assert_eq!(ran, [args]);
    }
}

/// A calendar that never answers a read of an event.
struct SilentCalendar;

#[async_trait]
impl CalendarBackend for SilentCalendar {
    async fn list_events(&self, _: &str, _: &str, _: &str, _: &str) -> Result<Value, BackendError> {
        Err(BackendError::Request)
    }

    async fn get_event(&self, _: &str, _: &str, _: &str) -> Result<Value, BackendError> {
        std::future::pending().await
    }

    async fn create_event(&self, _: &str, _: &str, _: Value) -> Result<Value, BackendError> {
        Err(BackendError::Request)
    }

    async fn update_event(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Value,
    ) -> Result<Value, BackendError> {
        Err(BackendError::Request)
    }

    async fn delete_event(&self, _: &str, _: &str, _: &str) -> Result<(), BackendError> {
        Err(BackendError::Request)
    }
}

/// A read that never ends is a failed read at [`READ_LIMIT`].
#[tokio::test(start_paused = true)]
async fn a_slow_read_ends_at_the_limit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let items = reader(&home, Arc::new(SilentCalendar), Arc::default());
    let args = delete_event();
    let start = tokio::time::Instant::now();
    let read = items.read(CALENDAR_TOOL_NAME, &args, Some(ACCOUNT));
    // A bound of its own, so a read without a limit fails here and not never.
    let read = tokio::time::timeout(READ_LIMIT * 4, read).await;
    let check = read.expect("the read ends").expect("a check");
    let waited = start.elapsed();
    let bounds = READ_LIMIT..READ_LIMIT * 2;
    assert!(bounds.contains(&waited), "{waited:?}");
    let item = check.item.expect("an item");
    assert!(item.failed && item.title.is_none(), "{item:?}");
    let line = named_line(CALENDAR_TOOL_NAME, &args, Some(&item));
    assert_eq!(line.as_deref(), Ok(UNREAD_EVENT));
}

/// A stored line without an item still reads, says that no title is recorded,
/// and seals the same text as before.
#[tokio::test]
async fn an_old_stored_line_says_that_no_title_is_recorded() {
    let cases = [
        (
            CALENDAR_TOOL_NAME,
            delete_event(),
            r#"Delete calendar event id "evt001" (its title, time and guests are not recorded)"#,
        ),
        (
            TASKS_TOOL_NAME,
            delete_task(),
            "Delete a task: task_id t1; title not recorded",
        ),
    ];
    for (tool, args, want) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home_bound(&tmp, ACCOUNT, "");
        let desk = Desk::new(&home, Ok(event(None, &[])), Ok(listing("Buy milk")));
        let id = id_of(&desk.propose(tool, &args).await);
        let path = store_path(&home);
        let raw = std::fs::read_to_string(&path).expect("store");
        let mut line: Value = serde_json::from_str(raw.trim()).expect("one line");
        let fields = line.as_object_mut().expect("an object");
        assert!(fields.remove("facts_check").is_some(), "{raw}");
        std::fs::write(&path, format!("{line}\n")).expect("rewrite");

        let action = stored(&home, &id);
        assert_eq!(action.facts_check, None);
        let sealed = format!("tool: {tool}\nargs_sha256: {}", action.args_sha256);
        assert_eq!(sealed_text(&action), sealed);
        assert_eq!(approve(&home, &id).await.0, want);
    }
}

/// A title changed in the store after the proposal is refused before any
/// prompt, and nothing runs.
#[tokio::test]
async fn a_changed_title_is_refused_before_the_prompt() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let held = event(Some("Team sync"), &[]);
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let id = id_of(&desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await);
    let path = store_path(&home);
    let raw = std::fs::read_to_string(&path).expect("store");
    std::fs::write(&path, raw.replace("Team sync", "Lunch")).expect("rewrite");
    let (gate, runner) = (TestGate::granted(), FakeRunner::ok());
    let out = approve_action_step(&home, &id, true, &gate.gate(), &runner).await;
    assert!(
        matches!(out, Err(ActionError::NotApproved { .. })),
        "{out:?}"
    );
    assert!(gate.asked().is_empty() && runner.seen().is_empty());
}

/// The sealed text changes with the stored title, so a title rewritten with
/// its hash while the prompt shows is refused and nothing runs.
#[tokio::test]
async fn the_approval_covers_the_stored_title() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let held = event(Some("Team sync"), &[]);
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let id = id_of(&desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await);

    let action = stored(&home, &id);
    let mut other = action.clone();
    let check: &mut FactsCheck = other.facts_check.as_mut().expect("a check");
    let item: &mut NamedItem = check.item.as_mut().expect("an item");
    let old_hash = item.sha256.clone();
    item.title = Some("Lunch".to_string());
    item.sha256 = item.digest(&action.args_sha256);
    let new_hash = item.sha256.clone();
    assert_eq!(other.args_sha256, action.args_sha256);
    assert_ne!(sealed_text(&other), sealed_text(&action));

    let path = store_path(&home);
    // The prompt's `show` step is the moment the owner looks at the screen.
    let rewrite = move |_: &str| {
        let raw = std::fs::read_to_string(&path).expect("store");
        let raw = raw
            .replace("Team sync", "Lunch")
            .replace(&old_hash, &new_hash);
        std::fs::write(&path, raw).expect("rewrite");
    };
    let test_gate = TestGate::granted();
    let env = |_: &str| -> Option<std::ffi::OsString> { None };
    let clock = || -> i64 { 1_800_000_000 };
    let gate = PresenceGate {
        presence: &test_gate.presence,
        owner: &*test_gate.owner,
        keys: &test_gate.keys,
        nonces: &*test_gate.nonces,
        env: &env,
        clock: &clock,
        show: &rewrite,
    };
    let runner = FakeRunner::ok();
    let out = approve_action_step(&home, &id, true, &gate, &runner).await;
    assert!(
        matches!(out, Err(ActionError::ArgsChanged { .. })),
        "{out:?}"
    );
    assert_eq!(stored(&home, &id), other, "the rewrite took place");
    assert!(runner.seen().is_empty());
}

/// The review prints the title, time and guests; the pending answer gives the
/// title and time, and no guest.
#[tokio::test]
async fn the_review_and_the_answer_show_the_title() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let held = event(Some("Team sync"), &["guest1@example.com"]);
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let answer = desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await;
    let item = json!({"title": "Team sync", "time": "2026-10-01 10:00 to 10:30 (+02:00)"});
    assert_eq!(answer["item"], item, "{answer}");
    assert!(!answer.to_string().contains("guest1"), "{answer}");
    let (gate, runner) = (TestGate::granted(), FakeRunner::ok());
    let step = approve_action_step(&home, &id_of(&answer), false, &gate.gate(), &runner).await;
    let Ok(ActionStep::Review(text)) = step else {
        panic!("expected a review, got {step:?}");
    };
    let want = "title: \"Team sync\"\ntime when proposed: 2026-10-01 10:00 to 10:30 (+02:00)\n\
                guest: guest1@example.com\n";
    assert!(text.contains(want), "{text}");
}

/// While the assistant's own listing is not free to it, the pending answer
/// gives nothing of the read; the dialog still shows the title.
#[tokio::test]
async fn the_answer_tells_no_more_than_a_listing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "\"own_calendar.list\" = \"approve\"");
    let held = event(Some("Team sync"), &[]);
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let answer = desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await;
    assert!(answer.get("item").is_none(), "{answer}");
    assert!(!answer.to_string().contains("Team sync"), "{answer}");
    let (line, _) = approve(&home, &id_of(&answer)).await;
    assert!(line.starts_with(r#"Delete event "Team sync", "#), "{line}");
}

/// The same proposal made again returns the waiting action with the title
/// read first.
#[tokio::test]
async fn a_repeated_proposal_keeps_the_item_read_first() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let mut ids = Vec::new();
    for title in ["Team sync", "Lunch"] {
        let held = event(Some(title), &[]);
        let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
        let answer = desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await;
        assert_eq!(answer["item"]["title"], "Team sync", "{answer}");
        ids.push(id_of(&answer));
    }
    assert_eq!(ids[0], ids[1]);
}

/// Event `evt001` as a weekly series since 2024-01-08.
fn series(title: Option<&str>, guests: &[&str]) -> Value {
    let mut series = event(title, guests);
    series["recurrence"] = json!(["RRULE:FREQ=WEEKLY"]);
    series["start"] = json!({"dateTime": "2024-01-08T10:00:00+01:00"});
    series["end"] = json!({"dateTime": "2024-01-08T10:15:00+01:00"});
    series
}

/// Event `evt001` as one date of a series.
fn one_date(title: &str, guests: &[&str]) -> Value {
    let mut date = event(Some(title), guests);
    date["recurringEventId"] = json!("evt000");
    date
}

/// The dialog's line and the pending answer for `args` while `held` is what
/// the calendar answers; the run gets exactly `args`.
async fn shown(held: Value, args: Value) -> (String, Value) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let answer = desk.propose(CALENDAR_TOOL_NAME, &args).await;
    let (line, ran) = approve(&home, &id_of(&answer)).await;
    assert_eq!(ran, [args]);
    (line, answer)
}

/// The delete and the change of a series say "the whole series" directly after
/// the action and since when it runs, in the dialog, the answer and the review.
#[tokio::test]
async fn a_series_is_named_as_the_whole_series() {
    let guests = ["guest1@example.com"];
    let mut days = series(Some("Standup"), &[]);
    days["start"] = json!({"date": "2024-01-08"});
    days["end"] = json!({"date": "2024-01-09"});
    let cases = [
        (
            series(Some("Standup"), &guests),
            delete_event(),
            r#"Delete the whole series "Standup", since 2024-01-08 10:00; guests guest1@example.com"#,
        ),
        (
            series(None, &[]),
            delete_event(),
            r#"Delete the whole series id "evt001", since 2024-01-08 10:00; guests none; no title"#,
        ),
        (
            days,
            delete_event(),
            r#"Delete the whole series "Standup", since 2024-01-08; guests none"#,
        ),
        (
            series(Some("Standup"), &[]),
            change_event(false),
            r#"Change the whole series "Standup", since 2024-01-08 10:00; guests guest1@example.com"#,
        ),
        (
            series(Some("Standup"), &[]),
            change_event(true),
            r#"Change the whole series "Standup" to 2026-10-02 10:00 to 10:30 (+02:00), was 2024-01-08 10:00; guests guest1@example.com"#,
        ),
    ];
    for (held, args, want) in cases {
        let (line, answer) = shown(held, args).await;
        assert_eq!(line, want);
        assert_eq!(answer["item"]["applies_to"], "the whole series", "{answer}");
        let time = answer["item"]["time"].as_str().expect("a time");
        assert!(time.starts_with("since 2024-01-08"), "{answer}");
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home_bound(&tmp, ACCOUNT, "");
    let held = series(Some("Standup"), &[]);
    let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
    let id = id_of(&desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await);
    let (gate, runner) = (TestGate::granted(), FakeRunner::ok());
    let step = approve_action_step(&home, &id, false, &gate.gate(), &runner).await;
    let Ok(ActionStep::Review(text)) = step else {
        panic!("expected a review, got {step:?}");
    };
    let want = "applies to: the whole series\ntitle: \"Standup\"\n\
                time when proposed: since 2024-01-08 10:00\n";
    assert!(text.contains(want), "{text}");
}

/// One date of a series says so when the line has room; else its own date is
/// enough. A single event has no mark.
#[tokio::test]
async fn one_date_of_a_series_is_named_when_there_is_room() {
    let two = ["guest1@example.com", "guest2@example.com"];
    let cases = [
        (
            one_date("Standup", &two[..1]),
            delete_event(),
            r#"Delete one date of the series "Standup", 2026-10-01 10:00 to 10:30 (+02:00); guests guest1@example.com"#,
        ),
        (
            one_date("Standup", &two),
            delete_event(),
            r#"Delete event "Standup", 2026-10-01 10:00 to 10:30 (+02:00); guests guest1@example.com, guest2@example.com"#,
        ),
        (
            one_date("Standup", &[]),
            change_event(false),
            r#"Change one date of the series "Standup" of 2026-10-01 10:00 to 10:30 (+02:00); guests guest1@example.com"#,
        ),
    ];
    for (held, args, want) in cases {
        let (line, answer) = shown(held, args).await;
        assert_eq!(line, want);
        let mark = &answer["item"]["applies_to"];
        assert_eq!(mark, "one date of the series", "{answer}");
    }
    let (_, answer) = shown(event(Some("Standup"), &[]), delete_event()).await;
    assert_eq!(answer["item"].get("applies_to"), None, "{answer}");
}

/// The hash and the sealed text change with the series mark, so a stored line
/// with another mark, or with the mark removed, is refused before any prompt.
/// A line stored without a mark still reads and says that it is not known.
#[tokio::test]
async fn the_hash_covers_the_series_mark() {
    for change in [r#""kind":"single""#, r#""kind":null"#] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home_bound(&tmp, ACCOUNT, "");
        let held = series(Some("Standup"), &[]);
        let desk = Desk::new(&home, Ok(held), Ok(listing("Buy milk")));
        let id = id_of(&desk.propose(CALENDAR_TOOL_NAME, &delete_event()).await);
        let before = sealed_text(&stored(&home, &id));
        let path = store_path(&home);
        let raw = std::fs::read_to_string(&path).expect("store");
        let changed = raw.replace(r#""kind":"series""#, change);
        assert_ne!(changed, raw);
        std::fs::write(&path, changed).expect("rewrite");
        assert_ne!(sealed_text(&stored(&home, &id)), before);
        let (gate, runner) = (TestGate::granted(), FakeRunner::ok());
        let out = approve_action_step(&home, &id, true, &gate.gate(), &runner).await;
        assert!(
            matches!(out, Err(ActionError::NotApproved { .. })),
            "{out:?}"
        );
        assert!(gate.asked().is_empty() && runner.seen().is_empty());
    }

    let unmarked = json!({
        "failed": false, "title": "Standup", "sha256": "",
        "start": "2026-10-01T10:00:00+02:00", "end": "2026-10-01T10:30:00+02:00",
    });
    let item: NamedItem = serde_json::from_value(unmarked).expect("an older item");
    assert_eq!(item.kind, None);
    let line = named_line(CALENDAR_TOOL_NAME, &delete_event(), Some(&item));
    let want =
        r#"Delete event or series "Standup", 2026-10-01 10:00 to 10:30 (+02:00); guests none"#;
    assert_eq!(line.as_deref(), Ok(want));
}

/// An all-day event read from the calendar shows its dates.
#[tokio::test]
async fn an_all_day_event_shows_its_dates() {
    let mut held = event(Some("Offsite"), &[]);
    held["start"] = json!({"date": "2026-10-01"});
    held["end"] = json!({"date": "2026-10-02"});
    let (line, _) = shown(held, delete_event()).await;
    let want = r#"Delete event "Offsite", all day from 2026-10-01 until 2026-10-02; guests none"#;
    assert_eq!(line, want);
}

/// A task that was read and has no title says so; the read did not fail.
#[tokio::test]
async fn a_task_without_a_title_says_so() {
    for title in ["", "  "] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home_bound(&tmp, ACCOUNT, "");
        let desk = Desk::new(&home, Ok(event(None, &[])), Ok(listing(title)));
        let answer = desk.propose(TASKS_TOOL_NAME, &delete_task()).await;
        assert_eq!(answer["item"], json!({"title": null}), "{answer}");
        let (line, ran) = approve(&home, &id_of(&answer)).await;
        assert_eq!(line, "Delete a task: task_id t1; no title");
        assert_eq!(ran, [delete_task()]);
    }
}

/// Every line with a read or an unread title keeps the limit, shows a guest,
/// says when the title could not be read, and names a series as one. With a
/// new title or a failed read it says if the time changes.
#[test]
fn a_line_with_a_read_title_fits_and_shows_a_guest() {
    let long = "t".repeat(300);
    let titles = [None, Some("Sync"), Some(long.as_str())];
    let kinds = [
        (None, "event or series"),
        (Some(EventKind::Single), "event"),
        (Some(EventKind::OneDate), "event"),
        (Some(EventKind::Series), "the whole series"),
    ];
    let times = [(false, ""), (true, "00"), (true, "05")];
    for (title, count, pad, (kind, what)) in titles
        .into_iter()
        .flat_map(|t| [1, 2, 12, 50].map(|n| (t, n)))
        .flat_map(|(t, n)| [0, 40].map(|pad| (t, n, pad)))
        .flat_map(|(t, n, pad)| kinds.map(|kind| (t, n, pad, kind)))
    {
        let filler = "x".repeat(pad);
        let guest = |n: usize| format!("guest{n}{filler}@example.com");
        let guests: Vec<String> = (1..=count).map(guest).collect();
        let read = NamedItem {
            title: title.map(str::to_string),
            kind,
            start: Some("2026-10-01T10:00:00+02:00".to_string()),
            end: Some("2026-10-01T10:30:00+02:00".to_string()),
            guests: guests.clone(),
            ..NamedItem::default()
        };
        let unread = NamedItem {
            failed: true,
            ..NamedItem::default()
        };
        let mut calls = vec![(delete_event(), &read)];
        for ((moved, second), new) in times.iter().flat_map(|t| titles.map(|new| (*t, new))) {
            let mut args = change_event(moved);
            args["attendees"] = json!(guests);
            if moved {
                args["start"] = json!(format!("2026-10-02T10:00:{second}+02:00"));
            }
            if let Some(new) = new {
                args["summary"] = json!(new);
            }
            calls.push((args.clone(), &read));
            calls.push((args, &unread));
        }
        for (args, item) in calls {
            let line = named_line(CALENDAR_TOOL_NAME, &args, Some(item)).expect("a line");
            assert!(line.chars().count() <= LIMIT, "{line}");
            assert!(line.contains("; guests g"), "{line}");
            let what = if item.failed { "event or series" } else { what };
            let plain = line.replacen("one date of the series", "event", 1);
            // Both verbs, "Delete" and "Change", have six letters.
            assert!(plain[7..].starts_with(what), "{line}");
            if args["action"] == "update" && (item.failed || args.get("summary").is_some()) {
                let words = [", moved to 2026-10-02 10:00", ", time unchanged"];
                let moved = args.get("start").is_some();
                let says = words.map(|words| line.contains(words));
                assert_eq!(says, [moved, !moved], "{line}");
            }
            let said = ["title could not be read", "title unread"];
            let said = said.iter().any(|note| line.contains(note));
            assert_eq!(said, item.failed, "{line}");
        }
    }
}
