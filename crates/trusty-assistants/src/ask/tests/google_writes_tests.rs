//! The Google writes behind the approved-write wrapper (#13317).
//!
//! Why: every Google write runs free, waits for `ta approve`, or is refused
//! by a class that follows the call's arguments, and only as the instance's
//! own bound account. No Google call, Keychain or prompt is reached: the
//! inner writes are counting fakes, the create backend is a recording fake,
//! the gate is the handoff tests' `TestGate` and the run goes through a
//! recording runner. Synthetic names and addresses only.
//! Fail-open check: each refusal test asserts the fake saw no call and the
//! pending store was not written, so a branch that fell through to the inner
//! tool, or to a proposal, fails the test.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::approved_write_tests::{CountingWrite, FakeRunner};
use super::{bound_to, instance, tool_names, unbound};
use crate::ask::AskOrigin;
use crate::ask::about_me::AboutTurn;
use crate::ask::approval::payload_hash;
use crate::ask::bound_account::forced_account;
use crate::ask::calendar::create::{CreateGate, is_unknown};
use crate::ask::calendar::{CALENDAR_TOOL_NAME, CalendarTool};
use crate::ask::gw_backend::tests::{
    ALPHA_ACCOUNT, Faults, FixedProbe, StoringCalendar, alpha_home, alpha_row, alpha_source,
};
use crate::ask::gw_backend::{AccountSource, BackendError, GWORKSPACE_PROVIDER};
use crate::ask::gw_scope::SharedBinding;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tool_fence::{fenced, is_fenced};
use crate::ask::tools::approved_write::google::{
    DEFAULT_CLASSES, GOOGLE_WRITE_TOOLS, default_class,
};
use crate::ask::tools::approved_write::store::{
    ActionRecord, ActionState, PENDING_ACTION_RECORD_VERSION, fold, store_path,
};
use crate::ask::tools::approved_write::{
    ActionError, ActionOutcome, ActionRunner, ActionStep, StoredAction, WriteClass, WriteClasses,
    approve_action_step, is_gated_write, wrap,
};
use crate::ask::tools::build_registry_bound;
use crate::ask::tools::google_create::{
    CreateBackend, DRIVE_CREATE_TOOL_NAME, DraftFields, DriveCreateTool, GMAIL_DRAFT_TOOL_NAME,
    GmailDraftTool, NewFile,
};
use crate::ask::workspace_edit::WORKSPACE_EDIT_TOOL_NAME;
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;
use crate::handoff::ledger::LockedJsonl;
use crate::handoff::tests::TestGate;
use crate::untrusted::TOOL_RESULT_FENCE;

/// The plain-ask thread of the test instance `izzie`.
const THREAD: &str = "ta-ask:izzie";

/// The tools [`wrapped`] holds as counting fakes.
const FAKED: &[&str] = &[
    TASKS_TOOL_NAME,
    CALENDAR_TOOL_NAME,
    GMAIL_DRAFT_TOOL_NAME,
    DRIVE_CREATE_TOOL_NAME,
    WORKSPACE_EDIT_TOOL_NAME,
];

/// The shared call record of every fake in [`wrapped`]: `(tool, args)`.
type Calls = Arc<Mutex<Vec<Value>>>;

/// A registry of every [`FAKED`] tool, wrapped for `home` over `binding`,
/// and each fake's call record, by tool name.
fn wrapped(
    home: &AssistantHome,
    binding: SharedBinding,
) -> (ToolRegistry, Vec<(&'static str, Calls)>) {
    let mut registry = ToolRegistry::new();
    let mut records = Vec::new();
    for name in FAKED.iter().copied() {
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        registry.register(Arc::new(CountingWrite {
            name,
            calls: Arc::clone(&calls),
        }));
        records.push((name, calls));
    }
    (wrap(registry, home, "ta-ask:test", binding), records)
}

/// How many calls reached the fake `tool`.
fn reached(records: &[(&'static str, Calls)], tool: &str) -> usize {
    records
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, calls)| calls.lock().expect("calls").len())
        .unwrap_or_default()
}

/// How many calls reached any fake.
fn reached_any(records: &[(&'static str, Calls)]) -> usize {
    FAKED.iter().map(|tool| reached(records, tool)).sum()
}

/// Call `tool` with `args` in an owner turn of [`THREAD`].
async fn call(registry: &ToolRegistry, tool: &str, args: Value) -> ToolResult {
    in_turn(engine_turn(THREAD, None), registry.dispatch(tool, args)).await
}

/// Whether `out` is the wrapper's pending answer.
fn pending(out: &ToolResult) -> bool {
    serde_json::from_str::<Value>(out.content())
        .map(|body| body["status"] == "pending_approval")
        .unwrap_or(false)
}

/// `home`'s config.toml with a `[write_classes]` table of `rows`.
fn set_rows(home: &AssistantHome, rows: &str) {
    let seeded = std::fs::read_to_string(home.config_path()).unwrap_or_default();
    std::fs::write(
        home.config_path(),
        format!("{seeded}\n[write_classes]\n{rows}\n"),
    )
    .expect("write config.toml");
}

fn task_create() -> Value {
    json!({ "action": "create", "title": "Synthetic task" })
}

fn event_create() -> Value {
    json!({ "action": "create", "summary": "Synthetic sync",
            "start": "2026-12-14T10:00:00Z", "end": "2026-12-14T10:30:00Z" })
}

/// Every Google write tool is a wrapped write, and the class table holds a
/// default row for it.
#[test]
fn every_google_write_tool_has_default_rows() {
    for tool in GOOGLE_WRITE_TOOLS {
        assert!(is_gated_write(tool), "{tool} is not wrapped");
        let prefix = format!("{tool}.");
        assert!(
            DEFAULT_CLASSES
                .iter()
                .any(|(key, _)| key == tool || key.starts_with(&prefix)),
            "{tool} has no default row"
        );
    }
}

/// The defaults are the owner's proposal: creates and changes of the own
/// items free; deletes, guests, Doc and Sheet edits, sends and shares
/// approve; uploads, filters and forwarding refused.
#[test]
fn the_default_rows_follow_the_owner_proposal() {
    let none = WriteClasses::default();
    let cases = [
        (
            TASKS_TOOL_NAME,
            json!({"action": "create"}),
            WriteClass::Free,
        ),
        (
            TASKS_TOOL_NAME,
            json!({"action": "update"}),
            WriteClass::Free,
        ),
        (
            TASKS_TOOL_NAME,
            json!({"action": "complete"}),
            WriteClass::Free,
        ),
        (
            TASKS_TOOL_NAME,
            json!({"action": "delete"}),
            WriteClass::Approve,
        ),
        (CALENDAR_TOOL_NAME, event_create(), WriteClass::Free),
        (
            CALENDAR_TOOL_NAME,
            json!({"action": "update", "summary": "S"}),
            WriteClass::Free,
        ),
        (
            CALENDAR_TOOL_NAME,
            json!({"action": "delete"}),
            WriteClass::Approve,
        ),
        (
            GMAIL_DRAFT_TOOL_NAME,
            json!({"to": "a@example.com"}),
            WriteClass::Free,
        ),
        (
            DRIVE_CREATE_TOOL_NAME,
            json!({"kind": "doc", "title": "T"}),
            WriteClass::Free,
        ),
        (
            WORKSPACE_EDIT_TOOL_NAME,
            json!({"action": "read_doc"}),
            WriteClass::Free,
        ),
        (
            WORKSPACE_EDIT_TOOL_NAME,
            json!({"action": "append_doc"}),
            WriteClass::Approve,
        ),
        (
            WORKSPACE_EDIT_TOOL_NAME,
            json!({"action": "replace_doc"}),
            WriteClass::Approve,
        ),
        (
            WORKSPACE_EDIT_TOOL_NAME,
            json!({"action": "write_sheet"}),
            WriteClass::Approve,
        ),
    ];
    for (tool, args, class) in cases {
        assert_eq!(none.class_of_call(tool, &args), class, "{tool} {args}");
    }
    for key in [
        "gmail_send",
        "gmail_reply",
        "gmail_send_draft",
        "drive_share",
        "drive_trash",
    ] {
        assert_eq!(default_class(key), Some(WriteClass::Approve), "{key}");
    }
    for key in ["drive_upload", "gmail_filters", "gmail_forwarding"] {
        assert_eq!(default_class(key), Some(WriteClass::Refused), "{key}");
    }
}

/// Free runs at once and records nothing; approve records and runs
/// nothing; refused runs and records nothing.
#[tokio::test]
async fn each_class_path_runs_proposes_or_refuses() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, bound_to("acct-a"));

    let free = call(&registry, TASKS_TOOL_NAME, task_create()).await;
    assert_eq!(free.content(), "wrote");
    let draft = json!({"to": "a@example.com", "subject": "S"});
    let free = call(&registry, GMAIL_DRAFT_TOOL_NAME, draft).await;
    assert_eq!(free.content(), "wrote");
    assert_eq!(reached_any(&records), 2);
    assert!(!store_path(&home).exists(), "a free write proposes nothing");

    let delete = json!({"action": "delete", "task_id": "t1"});
    assert!(pending(&call(&registry, TASKS_TOOL_NAME, delete).await));
    let append = json!({"action": "append_doc", "file": "doc-1", "text": "x"});
    assert!(pending(
        &call(&registry, WORKSPACE_EDIT_TOOL_NAME, append).await
    ));
    assert_eq!(reached_any(&records), 2, "an approve-class write ran");
    assert!(store_path(&home).exists());

    let fresh = tempfile::tempdir().expect("tempdir");
    let home = instance(&fresh);
    set_rows(&home, "own_tasks.create = \"refused\"");
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let out = call(&registry, TASKS_TOOL_NAME, task_create()).await;
    assert!(
        out.is_error() && out.content().contains("refused"),
        "{}",
        out.content()
    );
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&home).exists());
}

/// The class follows the arguments: an event create or update with a guest
/// or a notification key waits for approval; the same call without one, or
/// with an empty guest list, runs.
#[tokio::test]
async fn the_attendee_boundary_moves_a_calendar_call_to_approve() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let with = |key: &str, value: Value| {
        let mut args = event_create();
        args[key] = value;
        args
    };

    let out = call(&registry, CALENDAR_TOOL_NAME, event_create()).await;
    assert_eq!(out.content(), "wrote");
    let out = call(&registry, CALENDAR_TOOL_NAME, with("attendees", json!([]))).await;
    assert_eq!(out.content(), "wrote");
    assert_eq!(reached(&records, CALENDAR_TOOL_NAME), 2);

    let guests = [
        with("attendees", json!(["guest@example.com"])),
        with("send_updates", json!("all")),
        with("send_updates", json!("none")),
        with("sendNotifications", json!(true)),
        json!({"action": "update", "event_id": "e1", "attendees": ["guest@example.com"]}),
    ];
    for args in guests {
        let out = call(&registry, CALENDAR_TOOL_NAME, args.clone()).await;
        assert!(pending(&out), "{args} -> {}", out.content());
    }
    assert_eq!(reached(&records, CALENDAR_TOOL_NAME), 2, "a guest call ran");
}

/// An action no row and no default names is refused, beside free rows for
/// the tool's known actions, and nothing runs.
#[tokio::test]
async fn an_unknown_action_of_a_google_tool_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    set_rows(
        &home,
        "own_tasks.delete = \"free\"\nown_calendar.delete = \"free\"",
    );
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    for (tool, args) in [
        (TASKS_TOOL_NAME, json!({"action": "move"})),
        (TASKS_TOOL_NAME, json!({"title": "no action"})),
        (CALENDAR_TOOL_NAME, json!({"action": 7})),
    ] {
        let out = call(&registry, tool, args.clone()).await;
        assert!(out.is_error(), "{tool} {args}: {}", out.content());
    }
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&home).exists());
}

/// A key's own row beats the default, in either direction. A key row may
/// be written quoted or dotted; one row written both ways refuses the whole
/// table.
#[tokio::test]
async fn a_key_row_overrides_the_default() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let both = "[write_classes]\n\"own_tasks.create\" = \"free\"\n\
                [write_classes.own_tasks]\ncreate = \"approve\"\n";
    assert!(WriteClasses::parse(both).is_err());
    set_rows(
        &home,
        "own_calendar.create = \"refused\"\n\"own_calendar.create_with_guests\" = \"free\"\n\
         own_tasks.create = \"approve\"",
    );
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let mut guests = event_create();
    guests["attendees"] = json!(["guest@example.com"]);
    assert_eq!(
        call(&registry, CALENDAR_TOOL_NAME, guests).await.content(),
        "wrote"
    );
    let plain = call(&registry, CALENDAR_TOOL_NAME, event_create()).await;
    assert!(plain.is_error(), "{}", plain.content());
    assert!(pending(
        &call(&registry, TASKS_TOOL_NAME, task_create()).await
    ));
    assert_eq!(reached_any(&records), 1);
}

/// A whole-tool row for a tool classed per action refuses the whole table,
/// naming the per-action rows to write instead, so every write is refused:
/// `own_calendar = "free"` never frees a guest event, and does not even run
/// a plain one. A whole-tool row for a one-action tool stays valid.
#[tokio::test]
async fn a_whole_tool_row_for_a_tool_with_actions_refuses_the_table() {
    for tool in ["own_tasks", "own_calendar", "workspace_edit"] {
        let raw = format!("[write_classes]\n{tool} = \"free\"\n");
        let error = WriteClasses::parse(&raw).expect_err(tool).to_string();
        assert!(error.contains(&format!("{tool}.")), "{error}");
        assert!(error.contains("per-action rows"), "{error}");
    }
    assert!(WriteClasses::parse("[write_classes]\ngmail_draft = \"free\"\n").is_ok());

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    set_rows(&home, "own_calendar = \"free\"");
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let mut guests = event_create();
    guests["attendees"] = json!(["guest@example.com"]);
    for (tool, args) in [
        (CALENDAR_TOOL_NAME, guests),
        (CALENDAR_TOOL_NAME, event_create()),
        (TASKS_TOOL_NAME, task_create()),
    ] {
        let out = call(&registry, tool, args.clone()).await;
        assert!(out.is_error(), "{tool} {args}: {}", out.content());
    }
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&home).exists());
}

/// A row naming a write no tool runs (a planned send, an upload, an unknown
/// name) registers nothing and runs nothing.
#[tokio::test]
async fn a_row_with_no_tool_behind_it_is_inert() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let inert = [
        "gmail_send",
        "drive_upload",
        "drive_share",
        "notion_page_create",
    ];
    set_rows(
        &home,
        &inert
            .iter()
            .map(|tool| format!("{tool} = \"free\""))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let turn = AboutTurn {
        origin: Some(AskOrigin::Cli),
        ..AboutTurn::default()
    };
    let registry = build_registry_bound(
        &home,
        &McpToolSet::default(),
        bound_to("acct-a"),
        turn,
        "ta-ask:test",
    )
    .registry;
    let names = tool_names(&registry);
    for tool in inert {
        assert!(!names.iter().any(|n| n == tool), "{tool}: {names:?}");
        let out = call(&registry, tool, json!({})).await;
        assert!(out.is_error(), "{tool}: {}", out.content());
    }
    for tool in [
        GMAIL_DRAFT_TOOL_NAME,
        DRIVE_CREATE_TOOL_NAME,
        WORKSPACE_EDIT_TOOL_NAME,
    ] {
        assert!(!names.iter().any(|n| n == tool), "{tool}: {names:?}");
    }
    assert!(!store_path(&home).exists());
}

/// A call naming an account or a calendar is refused before anything runs
/// or is recorded, free class and approve class alike.
#[tokio::test]
async fn a_call_naming_an_account_is_refused_before_dispatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let mut free = task_create();
    free["account"] = json!("acct-b");
    let approve = json!({"action": "delete", "task_id": "t1", "account": "acct-a"});
    let calendar = json!({"action": "create", "calendar_id": "someone-else"});
    for (tool, args) in [
        (TASKS_TOOL_NAME, free),
        (TASKS_TOOL_NAME, approve),
        (CALENDAR_TOOL_NAME, calendar),
    ] {
        let out = call(&registry, tool, args.clone()).await;
        assert!(out.is_error(), "{args}: {}", out.content());
        assert!(
            out.content().contains("nothing was run or proposed"),
            "{}",
            out.content()
        );
    }
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&home).exists());
}

/// A binding read for another instance answers no binding for this one, so
/// its calls are refused; the instance's own binding runs.
#[tokio::test]
async fn a_binding_of_another_instance_is_refused_before_dispatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let alpha = alpha_home(tmp.path(), &alpha_row(""));
    let alpha_binding: SharedBinding = Arc::new(ConfigAccountBinding::with_probe(
        &alpha,
        Arc::new(FixedProbe(Ok(true))),
    ));
    let other = tempfile::tempdir().expect("tempdir");
    let izzie = instance(&other);

    let (registry, records) = wrapped(&izzie, Arc::clone(&alpha_binding));
    let out = call(&registry, TASKS_TOOL_NAME, task_create()).await;
    assert!(out.is_error(), "{}", out.content());
    assert!(
        out.content().contains("no usable Google account"),
        "{}",
        out.content()
    );
    let delete = json!({"action": "delete", "task_id": "t1"});
    assert!(call(&registry, TASKS_TOOL_NAME, delete).await.is_error());
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&izzie).exists());

    // The check can pass: alpha's own binding runs alpha's free write.
    let (registry, records) = wrapped(&alpha, alpha_binding);
    assert_eq!(
        call(&registry, TASKS_TOOL_NAME, task_create())
            .await
            .content(),
        "wrote"
    );
    assert_eq!(reached_any(&records), 1);
}

/// With no bound account no Google write runs or is proposed.
#[tokio::test]
async fn an_unbound_instance_records_and_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, unbound());
    for (tool, args) in [
        (TASKS_TOOL_NAME, task_create()),
        (
            TASKS_TOOL_NAME,
            json!({"action": "delete", "task_id": "t1"}),
        ),
        (GMAIL_DRAFT_TOOL_NAME, json!({"to": "a@example.com"})),
        (WORKSPACE_EDIT_TOOL_NAME, json!({"action": "append_doc"})),
    ] {
        let out = call(&registry, tool, args.clone()).await;
        assert!(out.is_error(), "{tool} {args}: {}", out.content());
    }
    assert_eq!(reached_any(&records), 0);
    assert!(!store_path(&home).exists());
}

/// An approve-class call reaches the tool only through `ta approve --yes`:
/// not on the call, not on a retry, not on the review; then exactly once.
#[tokio::test]
async fn an_approve_class_call_never_dispatches_without_ta_approve() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let mut guests = event_create();
    guests["attendees"] = json!(["guest@example.com"]);
    let first = call(&registry, CALENDAR_TOOL_NAME, guests.clone()).await;
    let again = call(&registry, CALENDAR_TOOL_NAME, guests.clone()).await;
    let id = |out: &ToolResult| -> String {
        let body: Value = serde_json::from_str(out.content()).expect("pending json");
        body["id"].as_str().expect("id").to_string()
    };
    assert_eq!(id(&first), id(&again));
    let gate = TestGate::granted();
    let runner = FakeRunner::ok();
    let review = approve_action_step(&home, &id(&first), false, &gate.gate(), &runner)
        .await
        .expect("review");
    assert!(matches!(review, ActionStep::Review(_)), "{review:?}");
    assert!(runner.seen().is_empty());
    assert_eq!(reached_any(&records), 0, "the wrapper dispatched a write");

    let step = approve_action_step(&home, &id(&first), true, &gate.gate(), &runner)
        .await
        .expect("approve");
    assert!(matches!(step, ActionStep::Ran { .. }), "{step:?}");
    assert_eq!(runner.seen(), vec![guests]);
}

/// A proposal records the account it was proposed under. Rebound to
/// another account, or to none, `ta approve` refuses with `BindingChanged`
/// before any prompt: nothing runs, no `approved` line is written and the
/// action stays pending. Under the recorded account it then runs once.
#[tokio::test]
async fn an_approve_after_a_rebind_is_refused_and_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, records) = wrapped(&home, bound_to("acct-a"));
    let delete = json!({"action": "delete", "task_id": "t1"});
    let out = call(&registry, TASKS_TOOL_NAME, delete.clone()).await;
    let body: Value = serde_json::from_str(out.content()).expect("pending json");
    let id = body["id"].as_str().expect("id").to_string();
    let stored = || {
        let log =
            crate::handoff::ledger::LockedJsonl::<ActionRecord>::open_blocking(&store_path(&home))
                .expect("open store");
        let records = log.records().to_vec();
        (fold(&records).remove(&id).expect("stored"), records)
    };
    assert_eq!(stored().0.account.as_deref(), Some("acct-a"));

    let gate = TestGate::granted();
    for rebound in [FakeRunner::bound(Some("acct-b")), FakeRunner::bound(None)] {
        let out = approve_action_step(&home, &id, true, &gate.gate(), &rebound).await;
        assert!(
            matches!(out, Err(ActionError::BindingChanged { .. })),
            "{out:?}"
        );
        assert!(rebound.seen().is_empty(), "a rebound approve ran the write");
    }
    assert!(gate.asked().is_empty(), "a rebound approve prompted");
    let (action, lines) = stored();
    assert_eq!(action.state, ActionState::Pending);
    assert!(
        !lines
            .iter()
            .any(|line| matches!(line, ActionRecord::Approved { .. }))
    );
    assert_eq!(reached_any(&records), 0);

    // The check can pass: the recorded account approves and runs it once.
    let same = FakeRunner::bound(Some("acct-a"));
    let step = approve_action_step(&home, &id, true, &gate.gate(), &same).await;
    assert!(matches!(step, Ok(ActionStep::Ran { .. })), "{step:?}");
    assert_eq!(same.seen(), vec![delete]);
}

/// The other Google writes are registered only for a bound instance whose
/// `[write_classes]` names them; each registered one is wrapped.
#[tokio::test]
async fn a_google_write_is_registered_only_where_a_row_names_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let build = |binding: SharedBinding| {
        let turn = AboutTurn {
            origin: Some(AskOrigin::Cli),
            ..AboutTurn::default()
        };
        build_registry_bound(&home, &McpToolSet::default(), binding, turn, "ta-ask:test").registry
    };
    let new_tools = [
        GMAIL_DRAFT_TOOL_NAME,
        DRIVE_CREATE_TOOL_NAME,
        WORKSPACE_EDIT_TOOL_NAME,
    ];
    let names = tool_names(&build(bound_to("acct-a")));
    for tool in new_tools {
        assert!(!names.iter().any(|n| n == tool), "{tool}: {names:?}");
    }

    set_rows(
        &home,
        "gmail_draft = \"free\"\nworkspace_edit.append_doc = \"approve\"",
    );
    let registry = build(bound_to("acct-a"));
    let names = tool_names(&registry);
    for tool in [GMAIL_DRAFT_TOOL_NAME, WORKSPACE_EDIT_TOOL_NAME] {
        assert!(names.iter().any(|n| n == tool), "{tool}: {names:?}");
    }
    assert!(
        !names.iter().any(|n| n == DRIVE_CREATE_TOOL_NAME),
        "{names:?}"
    );
    // Wrapped: the wrapper's account check answers before the tool's own.
    let steered = json!({"to": "a@example.com", "account": "acct-b"});
    let out = call(&registry, GMAIL_DRAFT_TOOL_NAME, steered).await;
    assert!(
        out.content().contains("nothing was run or proposed"),
        "{}",
        out.content()
    );

    let names = tool_names(&build(unbound()));
    for tool in new_tools {
        assert!(!names.iter().any(|n| n == tool), "{tool}: {names:?}");
    }
}

/// Every Google write's result reaches the model inside the untrusted fence.
#[tokio::test]
async fn google_write_results_are_fenced() {
    for tool in GOOGLE_WRITE_TOOLS {
        assert!(is_fenced(tool), "{tool} is not fenced");
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, _records) = wrapped(&home, bound_to("acct-a"));
    let shown = fenced(registry);
    let out = call(
        &shown,
        GMAIL_DRAFT_TOOL_NAME,
        json!({"to": "a@example.com"}),
    )
    .await;
    assert!(
        out.content().contains(&TOOL_RESULT_FENCE.open()),
        "{}",
        out.content()
    );
}

/// One call the create fake received.
#[derive(Debug, Clone, PartialEq)]
struct CreateCall {
    account: String,
    what: String,
}

/// A create backend that records every call and answers ids.
#[derive(Default)]
struct RecordingCreate {
    calls: Mutex<Vec<CreateCall>>,
}

impl RecordingCreate {
    fn calls(&self) -> Vec<CreateCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, account: &str, what: String) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(CreateCall {
                account: account.to_string(),
                what,
            });
        }
    }
}

#[async_trait]
impl CreateBackend for RecordingCreate {
    async fn create_draft(
        &self,
        account: &str,
        draft: &DraftFields,
    ) -> Result<Value, BackendError> {
        self.record(account, format!("draft to {}", draft.to));
        Ok(json!({"id": "draft-1", "message": {"id": "m-1"}}))
    }

    async fn create_file(
        &self,
        account: &str,
        kind: NewFile,
        title: &str,
    ) -> Result<Value, BackendError> {
        self.record(account, format!("{kind:?} {title}"));
        Ok(match kind {
            NewFile::Doc => json!({"documentId": "doc-1", "title": title}),
            NewFile::Folder => json!({"id": "folder-1", "name": title}),
        })
    }
}

/// Each malformed or steering create call is refused before any account or
/// Google call; a valid one makes exactly one call as the bound account.
#[tokio::test]
async fn invalid_create_arguments_never_reach_google() {
    let fake = Arc::new(RecordingCreate::default());
    let (_dir, source) = alpha_source(&alpha_row(""), Ok(true));
    let draft = GmailDraftTool::new(source, fake.clone());
    let (_dir2, source) = alpha_source(&alpha_row(""), Ok(true));
    let create = DriveCreateTool::new(source, fake.clone());
    for args in [
        json!({}),
        json!({"to": " "}),
        json!({"to": "a@example.com", "subject": "S\r\nBcc: x@example.com"}),
        json!({"to": "a@example.com", "attachments": ["/tmp/file"]}),
        json!({"to": "a@example.com", "account": "acct-b"}),
        json!({"to": "a@example.com", "action": "send"}),
        json!(["a@example.com"]),
    ] {
        assert!(draft.execute(args.clone()).await.is_error(), "{args}");
    }
    for args in [
        json!({"kind": "sheet", "title": "T"}),
        json!({"kind": "doc"}),
        json!({"kind": "folder", "title": "T", "parent_id": "p-1"}),
        json!({"kind": "doc", "title": "T", "path": "/tmp/file"}),
        json!({"kind": "doc", "title": "a\nb"}),
    ] {
        assert!(create.execute(args.clone()).await.is_error(), "{args}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());

    let out = draft
        .execute(json!({"to": "a@example.com", "body": "hi"}))
        .await;
    let body: Value = serde_json::from_str(out.content()).expect("json");
    assert_eq!(body, json!({"status": "drafted", "draft_id": "draft-1"}));
    let out = create
        .execute(json!({"kind": "doc", "title": "Notes"}))
        .await;
    let body: Value = serde_json::from_str(out.content()).expect("json");
    assert_eq!(body["file_id"], "doc-1");
    let accounts: Vec<String> = fake.calls().into_iter().map(|c| c.account).collect();
    assert_eq!(accounts, [ALPHA_ACCOUNT, ALPHA_ACCOUNT]);
}

/// With no `[gworkspace]` account the create tools reach no backend.
#[tokio::test]
async fn a_create_with_no_bound_account_reaches_no_backend() {
    let fake = Arc::new(RecordingCreate::default());
    let (_dir, source) = alpha_source("id = \"alpha\"\n", Ok(true));
    let draft = GmailDraftTool::new(source, fake.clone());
    let out = draft.execute(json!({"to": "a@example.com"})).await;
    assert!(out.is_error(), "{}", out.content());
    assert!(fake.calls().is_empty());
}

/// `home`'s seeded `config.toml` with its `[gworkspace] account` set to
/// `account`; written whole, so a second call rebinds.
fn bind_config(home: &AssistantHome, account: &str) {
    let body = format!(
        "{}\n[gworkspace]\naccount = \"{account}\"\n",
        home.seed_config_body()
    );
    std::fs::write(home.config_path(), body).expect("write config.toml");
}

/// Append one `proposed` line for `tool` with `args`, recording `account`
/// as `propose_blocking` does, or none as a line from before #13317 did.
fn seed_proposal(home: &AssistantHome, id: &str, tool: &str, args: Value, account: Option<&str>) {
    LockedJsonl::<ActionRecord>::open_blocking(&store_path(home))
        .expect("open store")
        .append(ActionRecord::Proposed {
            v: PENDING_ACTION_RECORD_VERSION,
            id: id.to_string(),
            at: "2026-12-12T00:00:00Z".to_string(),
            tool: tool.to_string(),
            args_sha256: payload_hash(&args),
            args,
            instance: home.id().to_string(),
            thread_id: THREAD.to_string(),
            session: "ta-ask:test".to_string(),
            account: account.map(str::to_string),
        })
        .expect("append");
}

/// Where action `id` stands in `home`'s store.
fn stored_state(home: &AssistantHome, id: &str) -> ActionState {
    let log = LockedJsonl::<ActionRecord>::open_blocking(&store_path(home)).expect("open store");
    fold(log.records()).remove(id).expect("stored").state
}

/// A runner whose binding is the home's real `config.toml`. Inside the run,
/// after every `ta approve` check and before the tool resolves its account,
/// it rebinds the home to `rebind_to`; then it runs a real `gmail_draft`
/// over `backend`, as the live run's registry would.
struct RebindingRunner {
    rebind_to: Option<&'static str>,
    backend: Arc<RecordingCreate>,
}

impl RebindingRunner {
    fn binding(home: &AssistantHome) -> ConfigAccountBinding {
        ConfigAccountBinding::with_probe(home, Arc::new(FixedProbe(Ok(true))))
    }
}

#[async_trait]
impl ActionRunner for RebindingRunner {
    async fn run(&self, home: &AssistantHome, action: &StoredAction) -> ToolResult {
        if let Some(account) = self.rebind_to {
            bind_config(home, account);
        }
        let source = AccountSource::new(Self::binding(home));
        let tool = GmailDraftTool::new(source, self.backend.clone());
        tool.execute(action.args.clone()).await
    }

    fn bound_account(&self, home: &AssistantHome) -> Result<String, String> {
        forced_account(
            &Self::binding(home),
            home.id().as_str(),
            GWORKSPACE_PROVIDER,
        )
        .map_err(|e| e.to_string())
    }
}

/// #13317 (binding-at-proposal refuse): a rebind after `ta approve`'s
/// binding checks pass but before the tool resolves its account sends
/// nothing: the tool refuses, the backend sees no call and the action is
/// recorded failed, never ran. Unchanged, the same path drafts once on the
/// recorded account.
#[tokio::test]
async fn a_rebind_after_the_approve_check_sends_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    bind_config(&home, "acct-a");
    let id = "pa-00000000b1";
    let args = json!({"to": "a@example.com", "subject": "Synthetic"});
    seed_proposal(&home, id, GMAIL_DRAFT_TOOL_NAME, args, Some("acct-a"));
    let gate = TestGate::granted();
    let backend = Arc::new(RecordingCreate::default());
    let rebinding = RebindingRunner {
        rebind_to: Some("acct-b"),
        backend: Arc::clone(&backend),
    };
    let out = approve_action_step(&home, id, true, &gate.gate(), &rebinding).await;
    let Err(ActionError::ToolFailed { error, .. }) = &out else {
        panic!("{out:?}");
    };
    assert!(
        error.contains("not the account this write was approved for"),
        "{error}"
    );
    assert!(backend.calls().is_empty(), "{:?}", backend.calls());
    let state = stored_state(&home, id);
    assert!(
        matches!(state, ActionState::Decided(ActionOutcome::Failed { .. })),
        "{state:?}"
    );

    // The check can pass: no rebind drafts once, on the recorded account.
    bind_config(&home, "acct-a");
    let id = "pa-00000000b2";
    let args = json!({"to": "a@example.com", "subject": "Second"});
    seed_proposal(&home, id, GMAIL_DRAFT_TOOL_NAME, args, Some("acct-a"));
    let steady = RebindingRunner {
        rebind_to: None,
        backend: Arc::clone(&backend),
    };
    let step = approve_action_step(&home, id, true, &gate.gate(), &steady).await;
    assert!(matches!(step, Ok(ActionStep::Ran { .. })), "{step:?}");
    let accounts: Vec<String> = backend.calls().into_iter().map(|c| c.account).collect();
    assert_eq!(accounts, ["acct-a"]);
}

/// #13317 ruling (b), fail closed on upgrade: a Google proposal with no
/// recorded account (an `own_tasks` line from before #13317) is refused as
/// such, even under a usable binding; nothing is prompted or run and the
/// action stays pending.
#[tokio::test]
async fn a_google_proposal_with_no_recorded_account_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = "pa-00000000b3";
    let delete = json!({"action": "delete", "task_id": "t1"});
    seed_proposal(&home, id, TASKS_TOOL_NAME, delete, None);
    let gate = TestGate::granted();
    let runner = FakeRunner::ok();
    let out = approve_action_step(&home, id, true, &gate.gate(), &runner).await;
    assert!(
        matches!(out, Err(ActionError::NoRecordedAccount { .. })),
        "{out:?}"
    );
    assert!(runner.seen().is_empty(), "a legacy proposal ran");
    assert!(gate.asked().is_empty(), "a legacy proposal prompted");
    assert_eq!(stored_state(&home, id), ActionState::Pending);
}

/// Runs the stored call through the real calendar tool over the home's own
/// create record, as the live run's direct registry does.
struct CalendarRunner(Arc<StoringCalendar>);

impl CalendarRunner {
    fn tool(&self, home: &AssistantHome) -> CalendarTool {
        CalendarTool::new(
            AccountSource::new(RebindingRunner::binding(home)),
            self.0.clone(),
            CreateGate::for_home(home),
        )
    }
}

#[async_trait]
impl ActionRunner for CalendarRunner {
    async fn run(&self, home: &AssistantHome, action: &StoredAction) -> ToolResult {
        self.tool(home).execute(action.args.clone()).await
    }

    fn bound_account(&self, _: &AssistantHome) -> Result<String, String> {
        Ok("acct-a".to_string())
    }
}

/// #13784: an approved create whose answer is lost is shown as unknown, is
/// not recorded as failed and never runs again under that approval. An ask's
/// own tool then refuses another create from the same record, and a newly
/// approved retry finds the one event.
#[tokio::test]
async fn an_unknown_approved_create_is_unknown_and_a_retry_finds_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    bind_config(&home, "acct-a");
    let mut guests = event_create();
    guests["attendees"] = json!(["guest@example.com"]);
    let calendar = Arc::new(StoringCalendar::default());
    calendar.fail(Faults {
        lose_answer: true,
        fail_reads: Some(BackendError::Request),
        ..Faults::default()
    });
    let runner = CalendarRunner(calendar.clone());
    let gate = TestGate::granted();

    let id = "pa-00000000c1";
    seed_proposal(
        &home,
        id,
        CALENDAR_TOOL_NAME,
        guests.clone(),
        Some("acct-a"),
    );
    let out = approve_action_step(&home, id, true, &gate.gate(), &runner).await;
    let Err(e @ ActionError::OutcomeUnknown { .. }) = &out else {
        panic!("{out:?}");
    };
    let shown = e.to_string();
    assert!(shown.contains("outcome is unknown"), "{shown}");
    assert!(shown.contains("outcome_unknown"), "{shown}");
    assert_eq!(stored_state(&home, id), ActionState::OutcomeUnknown);
    let again = approve_action_step(&home, id, true, &gate.gate(), &runner).await;
    assert!(
        matches!(&again, Err(ActionError::AlreadyApproved { outcome, .. })
            if outcome.contains("unknown")),
        "{again:?}"
    );

    // The ask's tool reads the same record.
    let blocked = runner.tool(&home).execute(event_create()).await;
    assert!(
        blocked.content().contains("blocked_by_unknown_create"),
        "{blocked:?}"
    );
    assert!(!is_unknown(&blocked), "the new request itself was not sent");
    assert_eq!(calendar.creates().len(), 1);

    calendar.fail(Faults::default());
    let id = "pa-00000000c2";
    seed_proposal(&home, id, CALENDAR_TOOL_NAME, guests, Some("acct-a"));
    let out = approve_action_step(&home, id, true, &gate.gate(), &runner).await;
    let Ok(ActionStep::Ran { result, .. }) = &out else {
        panic!("{out:?}");
    };
    assert!(result.contains("already_present"), "{result}");
    assert_eq!(calendar.creates().len(), 1);
    assert_eq!(calendar.stored().len(), 1);
}
