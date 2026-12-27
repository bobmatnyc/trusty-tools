//! `agenda` tool tests (#13783): all three sources joined, each source
//! failing on its own and named as missing, an empty window, and argument
//! refusals. Synthetic names and data only.
//! Test: this module IS the test.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::*;
use crate::ask::gw_backend::BackendError;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, RecordingCalendar, alpha_row, alpha_source};
use crate::assistants::AssistantInstanceId;
use crate::identity::user_profile::UserProfile;
use crate::plan::Rule;
use crate::plan::store::NewPlan;
use crate::tasks::{NewList, NewTask};

const OWNER_CAL: &str = "owner-cal@example.com";

fn at(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// The #13783 case window: 2026-12-07 09:00-11:00 UTC.
fn args() -> Value {
    json!({"start": "2026-12-07T09:00:00Z", "end": "2026-12-07T11:00:00Z"})
}

/// Seed `dir`: a task due 10:00 on the owner's list and a plan at 09:30.
async fn seed(dir: &Path) -> (TaskStore, PlanStore) {
    let tasks = TaskStore::at(dir.join("tasks.jsonl"), "alpha");
    let created = at("2026-12-06T12:00:00Z");
    let owner = Principal::owner();
    let list = NewList {
        name: "Work".to_string(),
        owner: owner.clone(),
        target: None,
        source: None,
    };
    tasks
        .create_list(&owner, list, created)
        .await
        .expect("list");
    let task = NewTask {
        list: "Work".to_string(),
        title: "report".to_string(),
        due: Some("2026-12-07T10:00:00Z".to_string()),
        ..NewTask::default()
    };
    tasks.add_task(&owner, task, created).await.expect("task");
    let plans = PlanStore::at(dir.join("plans.jsonl"));
    let plan = NewPlan {
        assistant: "alpha".to_string(),
        title: "Q".to_string(),
        instruction: "synthetic".to_string(),
        rule: Rule::Daily {
            at: chrono::NaiveTime::from_hms_opt(9, 30, 0).expect("time"),
        },
        tz: chrono_tz::Tz::UTC,
        monitor: false,
        origin_thread: None,
    };
    plans.add(plan, created).await.expect("plan");
    (tasks, plans)
}

struct Fixture {
    _dir: tempfile::TempDir,
    _stores: tempfile::TempDir,
    fake: Arc<RecordingCalendar>,
    tool: AgendaTool,
}

/// A tool bound to the alpha account (signed in when `probe` is `Ok(true)`),
/// with the owner calendar set, over seeded stores, reading as the owner.
async fn fixture(
    lists: HashMap<String, Result<Value, BackendError>>,
    probe: Result<bool, &'static str>,
) -> Fixture {
    let fake = Arc::new(RecordingCalendar {
        lists,
        ..RecordingCalendar::default()
    });
    let extra = format!("owner_calendar = \"{OWNER_CAL}\"\n");
    let (dir, source) = alpha_source(&alpha_row(&extra), probe);
    let stores = tempfile::tempdir().expect("stores");
    let (tasks, plans) = seed(stores.path()).await;
    let tool = AgendaTool {
        source,
        backend: fake.clone(),
        tasks,
        plans,
        profile: Some(stores.path().join("user.toml")),
        viewer: Some(Principal::owner()),
    };
    Fixture {
        _dir: dir,
        _stores: stores,
        fake,
        tool,
    }
}

/// Set the fixture's owner profile, with `zone` as its `timezone`.
fn set_profile_zone(f: &Fixture, zone: &str) {
    let profile = UserProfile {
        name: "Sample".to_string(),
        timezone: Some(zone.to_string()),
        ..UserProfile::default()
    };
    profile
        .save_to(&f._stores.path().join("user.toml"))
        .expect("profile");
}

fn own_events() -> HashMap<String, Result<Value, BackendError>> {
    let own = json!({"timeZone": "UTC", "items": [{"id": "a", "summary": "A",
        "start": {"dateTime": "2026-12-07T09:00:00Z"}, "end": {"dateTime": "2026-12-07T11:00:00Z"}}]});
    HashMap::from([
        ("primary".to_string(), Ok(own)),
        (OWNER_CAL.to_string(), Ok(json!({"items": []}))),
    ])
}

async fn run(tool: &AgendaTool, args: Value) -> Value {
    let result = tool.execute(args).await;
    assert!(!result.is_error(), "{result:?}");
    serde_json::from_str(result.content()).expect("json")
}

fn missing_sources(body: &Value) -> Vec<&str> {
    body["missing"]
        .as_array()
        .expect("missing")
        .iter()
        .filter_map(|m| m["source"].as_str())
        .collect()
}

fn item_titles(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["title"].as_str())
        .collect()
}

/// Every source read: the event, the plan run and the task in time order,
/// complete, and only the two configured calendars listed over the window.
#[tokio::test]
async fn all_three_sources_join_in_time_order() {
    let f = fixture(own_events(), Ok(true)).await;
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], true, "{body}");
    assert_eq!(missing_sources(&body), Vec::<&str>::new());
    assert_eq!(item_titles(&body), ["A", "Q", "report"]);
    assert_eq!(
        body["sources_read"],
        json!(["calendar:own", "calendar:owner", "tasks", "plans"])
    );
    let calls = f.fake.calls();
    let seen: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.op, c.account.as_str(), c.calendar_id.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("list", ALPHA_ACCOUNT, "primary"),
            ("list", ALPHA_ACCOUNT, OWNER_CAL)
        ]
    );
    assert_eq!(calls[0].fields["time_min"], "2026-12-07T09:00:00+00:00");
    assert_eq!(calls[0].fields["time_max"], "2026-12-07T11:00:00+00:00");
}

/// One calendar failing is named; the other sources still appear.
#[tokio::test]
async fn a_failed_calendar_is_missing_and_the_rest_still_read() {
    let mut lists = own_events();
    lists.insert(OWNER_CAL.to_string(), Err(BackendError::Request));
    let f = fixture(lists, Ok(true)).await;
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], false);
    assert_eq!(missing_sources(&body), ["calendar:owner"]);
    assert_eq!(item_titles(&body), ["A", "Q", "report"]);
}

/// No usable account: the calendar is missing, tasks and plans still read.
#[tokio::test]
async fn an_unusable_account_is_a_missing_calendar_not_an_empty_one() {
    let f = fixture(own_events(), Ok(false)).await;
    let mut zoned = args();
    zoned["time_zone"] = json!("UTC");
    let body = run(&f.tool, zoned).await;
    assert_eq!(body["complete"], false);
    assert_eq!(missing_sources(&body), ["calendar"]);
    assert_eq!(item_titles(&body), ["Q", "report"]);
    assert!(f.fake.calls().is_empty());
}

/// An unreadable task store is named; calendar and plans still appear.
#[tokio::test]
async fn a_failed_task_read_is_missing_never_zero_tasks() {
    let mut f = fixture(own_events(), Ok(true)).await;
    let blocked = f._stores.path().join("tasks-dir");
    std::fs::create_dir_all(&blocked).expect("dir");
    f.tool.tasks = TaskStore::at(&blocked, "alpha");
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], false);
    assert_eq!(missing_sources(&body), ["tasks"]);
    assert_eq!(item_titles(&body), ["A", "Q"]);
}

/// An unreadable plan store is named; calendar and tasks still appear.
#[tokio::test]
async fn a_failed_plan_read_is_missing_never_no_runs() {
    let mut f = fixture(own_events(), Ok(true)).await;
    let blocked = f._stores.path().join("plans-dir");
    std::fs::create_dir_all(&blocked).expect("dir");
    f.tool.plans = PlanStore::at(&blocked);
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], false);
    assert_eq!(missing_sources(&body), ["plans"]);
    assert_eq!(item_titles(&body), ["A", "report"]);
}

/// Off the owner channel the task lists and plans are not read, and the
/// answer says so instead of reporting none.
#[tokio::test]
async fn a_turn_with_no_viewer_names_tasks_and_plans_as_missing() {
    let mut f = fixture(own_events(), Ok(true)).await;
    f.tool.viewer = None;
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], false);
    assert_eq!(missing_sources(&body), ["tasks", "plans"]);
    assert_eq!(item_titles(&body), ["A"]);
}

/// #13783: the own read fails and no `time_zone` is given: the owner
/// calendar's zone is used, so a date-only task due the next local day stays
/// out of an evening window (a UTC fallback would let it in).
#[tokio::test]
async fn a_failed_own_read_takes_the_owner_zone_never_utc() {
    let lists = HashMap::from([
        ("primary".to_string(), Err(BackendError::Request)),
        (
            OWNER_CAL.to_string(),
            Ok(json!({"timeZone": "America/New_York", "items": []})),
        ),
    ]);
    let f = fixture(lists, Ok(true)).await;
    let next_day = NewTask {
        list: "Work".to_string(),
        title: "tomorrow".to_string(),
        due: Some("2026-12-08".to_string()),
        ..NewTask::default()
    };
    let created = at("2026-12-06T12:00:00Z");
    f.tool
        .tasks
        .add_task(&Principal::owner(), next_day, created)
        .await
        .expect("task");
    // 20:00-23:30 New York on Dec 7 is 01:00-04:30 UTC on Dec 8.
    let evening = json!({"start": "2026-12-07T20:00:00-05:00", "end": "2026-12-07T23:30:00-05:00"});
    let body = run(&f.tool, evening).await;
    assert_eq!(body["time_zone"], "America/New_York", "{body}");
    assert_eq!(body["window_start"], "2026-12-07T20:00:00-05:00");
    assert_eq!(missing_sources(&body), ["calendar:own"]);
    assert!(!item_titles(&body).contains(&"tomorrow"), "{body}");
}

/// #14036: no usable account and no `time_zone`: tasks and plans are still
/// returned in the owner profile's zone, which the answer names, and the
/// calendar is missing with its reason.
#[tokio::test]
async fn an_unusable_account_with_no_zone_given_keeps_tasks_and_plans() {
    let f = fixture(own_events(), Ok(false)).await;
    set_profile_zone(&f, "America/New_York");
    let body = run(&f.tool, args()).await;
    assert_eq!(body["complete"], false, "{body}");
    assert_eq!(missing_sources(&body), ["calendar"]);
    assert_eq!(item_titles(&body), ["Q", "report"]);
    assert_eq!(body["sources_read"], json!(["tasks", "plans"]));
    assert_eq!(body["time_zone"], "America/New_York");
    assert_eq!(body["time_zone_source"], "owner_profile");
    let reason = body["missing"][0]["reason"].as_str().expect("reason");
    assert!(reason.contains("no usable Google account"), "{reason}");
    let note = body["note"].as_str().expect("note");
    assert!(note.contains("NOT complete"), "{note}");
    assert!(note.contains("America/New_York"), "{note}");
    assert!(note.contains("owner_profile"), "{note}");
}

/// #14036: an own `timeZone` that is not an IANA name falls through to the
/// owner calendar's, and the answer says so; both calendars were read.
#[tokio::test]
async fn an_invalid_own_zone_falls_through_to_the_owner_zone() {
    let lists = HashMap::from([
        (
            "primary".to_string(),
            Ok(json!({"timeZone": "Mars/Base", "items": []})),
        ),
        (
            OWNER_CAL.to_string(),
            Ok(json!({"timeZone": "America/New_York", "items": []})),
        ),
    ]);
    let f = fixture(lists, Ok(true)).await;
    set_profile_zone(&f, "Asia/Tokyo");
    let body = run(&f.tool, args()).await;
    assert_eq!(body["time_zone"], "America/New_York", "{body}");
    assert_eq!(body["time_zone_source"], "calendar:owner");
    assert_eq!(body["time_zone_passed_over"][0]["source"], "calendar:own");
    assert_eq!(body["complete"], true);
}

/// #14036: calendars that failed are missing; calendars that were read but
/// report no zone are not. Both take the profile's zone, for named reasons.
#[tokio::test]
async fn a_failed_calendar_stays_distinct_from_one_without_a_zone() {
    let both = |answer: Result<Value, BackendError>| {
        HashMap::from([
            ("primary".to_string(), answer.clone()),
            (OWNER_CAL.to_string(), answer),
        ])
    };
    let f = fixture(both(Err(BackendError::Request)), Ok(true)).await;
    set_profile_zone(&f, "America/New_York");
    let failed = run(&f.tool, args()).await;
    assert_eq!(failed["complete"], false, "{failed}");
    assert_eq!(missing_sources(&failed), ["calendar:own", "calendar:owner"]);
    assert_eq!(item_titles(&failed), ["Q", "report"]);

    let f = fixture(both(Ok(json!({"items": []}))), Ok(true)).await;
    set_profile_zone(&f, "America/New_York");
    let zoneless = run(&f.tool, args()).await;
    assert_eq!(zoneless["complete"], true, "{zoneless}");
    assert_eq!(missing_sources(&zoneless), Vec::<&str>::new());
    for (body, reason) in [(&failed, "read failed"), (&zoneless, "gives no time zone")] {
        assert_eq!(body["time_zone_source"], "owner_profile");
        let passed = body["time_zone_passed_over"].as_array().expect("passed");
        assert_eq!(passed.len(), 2, "{body}");
        for row in passed {
            let text = row["reason"].as_str().expect("reason");
            assert!(text.contains(reason), "{text}");
        }
    }
}

/// #13783, #14036: no zone given and none in a calendar or the profile:
/// refused, naming each source, rather than answered in UTC.
#[tokio::test]
async fn no_known_zone_is_refused_naming_every_source() {
    let lists = HashMap::from([
        ("primary".to_string(), Err(BackendError::Request)),
        (OWNER_CAL.to_string(), Ok(json!({"items": []}))),
    ]);
    let f = fixture(lists, Ok(true)).await;
    let result = f.tool.execute(args()).await;
    assert!(result.is_error(), "{result:?}");
    for part in [
        "calendar:own: read failed",
        "calendar:owner: the calendar was read but gives no time zone",
        "owner_profile: no profile is set",
        "give `time_zone`",
    ] {
        assert!(result.content().contains(part), "{part}: {result:?}");
    }
}

/// A window with nothing in it, every source read, is complete and empty.
#[tokio::test]
async fn an_empty_window_is_complete_with_no_items() {
    let f = fixture(own_events(), Ok(true)).await;
    let quiet = json!({"start": "2026-12-08T13:00:00Z", "end": "2026-12-08T14:00:00Z"});
    let body = run(&f.tool, quiet).await;
    assert_eq!(body["complete"], true, "{body}");
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["missing"], json!([]));
}

/// Bad arguments refuse before any read.
#[tokio::test]
async fn bad_arguments_refuse_before_any_read() {
    let mut cases = Vec::new();
    for (key, value) in [
        ("calendar_id", json!("someone-else")),
        ("list", json!("Garage")),
        ("owner", json!("user:bob")),
        ("start", json!("tomorrow")),
        ("end", json!("2026-12-30T00:00:00Z")),
        ("end", json!("2026-12-07T09:00:00Z")),
        ("time_zone", json!("Mars/Base")),
    ] {
        let mut bad = args();
        bad[key] = value;
        cases.push(bad);
    }
    for bad in cases {
        let f = fixture(own_events(), Ok(true)).await;
        let result = f.tool.execute(bad.clone()).await;
        assert!(result.is_error(), "{bad} -> {result:?}");
        assert!(
            f.fake.calls().is_empty(),
            "{bad}: no call before validation"
        );
    }
}

/// The tool registers under its const name and nothing else, and says it
/// reads only.
#[test]
fn register_agenda_adds_exactly_the_named_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root.path().join("trusty-agents"), id);
    let mut registry = ToolRegistry::new();
    register_agenda(&mut registry, &home, None);
    for name in AGENDA_TOOLS {
        assert!(registry.contains(name), "{name}");
    }
    assert_eq!(registry.schemas().len(), AGENDA_TOOLS.len());
    let schema = registry.schema_for(AGENDA_TOOL_NAME).expect("schema");
    let text = schema.to_string();
    assert!(text.contains("Reads only"), "{text}");
}
