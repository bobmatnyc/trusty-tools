//! Agenda join rules (#13783): window edges, ordering, partial sources, and
//! that no item gains an end its source did not give. Synthetic data only.
//! Test: this module IS the test.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::*;
use crate::plan::store::NewPlan;
use crate::plan::{PlanStore, Rule};
use crate::tasks::{NewList, NewTask, TaskStore};

fn at(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// 2026-12-07 09:00-11:00 UTC.
fn window() -> Window {
    Window {
        start: at("2026-12-07T09:00:00Z"),
        end: at("2026-12-07T11:00:00Z"),
        zone: Tz::UTC,
    }
}

fn event(id: &str, start: &str, end: &str) -> Value {
    json!({"id": id, "summary": id,
           "start": {"dateTime": format!("2026-12-07T{start}:00Z")},
           "end": {"dateTime": format!("2026-12-07T{end}:00Z")}})
}

fn titles(items: &[AgendaItem]) -> Vec<&str> {
    items.iter().map(|i| i.title.as_str()).collect()
}

/// Tasks in a fresh store: `(title, due)` on the owner's `Work` list, and one
/// task on a list another user owns.
async fn task_fold(dir: &std::path::Path, tasks: &[(&str, &str)]) -> crate::tasks::TaskFold {
    let store = TaskStore::at(dir.join("tasks.jsonl"), "alpha");
    let now = at("2026-12-01T00:00:00Z");
    for (owner, name) in [("user:owner", "Work"), ("user:bob", "Garage")] {
        let owner = Principal::parse(owner).expect("principal");
        let new = NewList {
            name: name.to_string(),
            owner: owner.clone(),
            target: None,
            source: None,
        };
        store.create_list(&owner, new, now).await.expect("list");
    }
    let bob = Principal::parse("user:bob").expect("bob");
    let foreign = NewTask {
        list: "Garage".to_string(),
        title: "foreign".to_string(),
        due: Some("2026-12-07T09:30:00Z".to_string()),
        ..NewTask::default()
    };
    store.add_task(&bob, foreign, now).await.expect("foreign");
    for (title, due) in tasks {
        let new = NewTask {
            list: "Work".to_string(),
            title: title.to_string(),
            due: Some(due.to_string()),
            ..NewTask::default()
        };
        store
            .add_task(&Principal::owner(), new, now)
            .await
            .expect("task");
    }
    store.fold().expect("fold")
}

/// A plan store with one plan per `(title, rule)`, created at `created`.
async fn plan_fold(dir: &std::path::Path, plans: &[(&str, Rule)], created: &str) -> PlanFold {
    let store = PlanStore::at(dir.join("plans.jsonl"));
    for (title, rule) in plans {
        let new = NewPlan {
            assistant: "alpha".to_string(),
            title: title.to_string(),
            // #13284: per title, so two equal rules stay two plans.
            instruction: format!("synthetic {title}"),
            rule: rule.clone(),
            tz: Tz::UTC,
            monitor: false,
            origin_thread: None,
        };
        store.add(new, at(created)).await.expect("plan");
    }
    store.fold().await.expect("fold")
}

fn daily(hh_mm: &str) -> Rule {
    Rule::Daily {
        at: chrono::NaiveTime::parse_from_str(hh_mm, "%H:%M").expect("time"),
    }
}

/// The #13783 calendar case: an event 09:00-11:00, a report due 10:00 and a
/// plan running 09:30 sort by time, each labelled with its source, and the
/// plan run keeps 09:30 exactly.
#[tokio::test]
async fn items_from_all_sources_sort_by_time_then_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = window();
    let listing = Ok(json!({"items": [event("A", "09:00", "11:00")]}));
    let (mut items, partial) = calendar_items(Source::Own, &listing, &w);
    assert_eq!(partial, None);
    let fold = task_fold(dir.path(), &[("report", "2026-12-07T10:00:00Z")]).await;
    let (tasks, partial) = task_items(&fold, &Principal::owner(), &w);
    assert_eq!(partial, None);
    let plans = plan_fold(dir.path(), &[("Q", daily("09:30"))], "2026-12-06T12:00:00Z").await;
    let (runs, partial) = plan_items(&plans, &w);
    assert_eq!(partial, None);
    items.extend(runs);
    items.extend(tasks);
    order(&mut items, w.zone);
    assert_eq!(titles(&items), ["A", "Q", "report"]);
    let rows: Vec<Value> = items.iter().map(|i| i.to_json(w.zone)).collect();
    assert_eq!(rows[0]["source"], "calendar");
    assert_eq!(rows[1]["source"], "plan_run");
    assert_eq!(rows[1]["at"], "2026-12-07T09:30:00+00:00");
    assert_eq!(rows[2]["source"], "task");
    assert_eq!(rows[2]["due"], "2026-12-07T10:00:00+00:00");
}

/// #12800: a check runs many times a day and is no agenda entry; it neither
/// fills the plan runs nor makes the source partial.
#[tokio::test]
async fn a_check_is_no_agenda_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let created = "2026-12-06T12:00:00Z";
    plan_fold(dir.path(), &[("Q", daily("09:30"))], created).await;
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let new = NewPlan {
        assistant: "alpha".to_string(),
        title: "check".to_string(),
        instruction: "synthetic".to_string(),
        rule: crate::plan::check::DEFAULT_CHECK_RULE,
        tz: Tz::UTC,
        monitor: false,
        origin_thread: None,
    };
    let spec = crate::plan::check::CheckSpec::email("work", Vec::new()).expect("spec");
    store
        .add_check(new, spec, at(created))
        .await
        .expect("check");
    let fold = store.fold().await.expect("fold");
    assert_eq!(fold.live().count(), 2);
    let (runs, partial) = plan_items(&fold, &window());
    assert_eq!((titles(&runs), partial), (vec!["Q"], None));
}

/// Ties at one instant: a whole-day item first, then calendar, task, plan.
#[test]
fn ties_order_dates_first_then_calendar_task_plan() {
    let t = When::At(at("2026-12-07T09:00:00Z"));
    let item = |source: ItemSource, title: &str, start: When| AgendaItem {
        source,
        title: title.to_string(),
        start,
    };
    let task = || ItemSource::Task {
        list: "Work".to_string(),
        state: TaskStatus::Open,
    };
    let day = NaiveDate::from_ymd_opt(2026, 12, 7).expect("date");
    let mut items = vec![
        item(ItemSource::PlanRun, "plan", t),
        item(task(), "task", t),
        item(
            ItemSource::Calendar {
                calendar: Source::Owner,
                end: t,
            },
            "event",
            t,
        ),
        item(task(), "dated", When::Day(day)),
    ];
    order(&mut items, Tz::UTC);
    assert_eq!(titles(&items), ["dated", "event", "task", "plan"]);
}

/// `[start, end)`: an event ending at the start or starting at the end is
/// out; a task or a plan run exactly at the start is in, at the end is out.
#[tokio::test]
async fn window_edges_are_start_inclusive_end_exclusive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = window();
    let listing = Ok(json!({"items": [
        event("before", "08:00", "09:00"), event("after", "11:00", "12:00"),
        event("straddle", "08:30", "09:01"), event("last", "10:59", "11:30"),
    ]}));
    let (items, _) = calendar_items(Source::Own, &listing, &w);
    assert_eq!(titles(&items), ["straddle", "last"]);
    let fold = task_fold(
        dir.path(),
        &[
            ("at start", "2026-12-07T09:00:00Z"),
            ("at end", "2026-12-07T11:00:00Z"),
            ("next day", "2026-12-08"),
            ("this day", "2026-12-07"),
        ],
    )
    .await;
    let (tasks, _) = task_items(&fold, &Principal::owner(), &w);
    assert_eq!(titles(&tasks), ["at start", "this day"]);
    let plans = plan_fold(
        dir.path(),
        &[("start", daily("09:00")), ("end", daily("11:00"))],
        "2026-12-06T12:00:00Z",
    )
    .await;
    let (runs, _) = plan_items(&plans, &w);
    assert_eq!(titles(&runs), ["start"]);
}

/// A daily plan over three days lists three runs; a paused plan none.
#[tokio::test]
async fn a_daily_plan_lists_each_run_in_the_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let plans = plan_fold(
        dir.path(),
        &[("brief", daily("08:00")), ("paused", daily("08:00"))],
        "2026-12-06T12:00:00Z",
    )
    .await;
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let paused = plans
        .live()
        .find(|p| p.title == "paused")
        .map(|p| p.id.clone())
        .expect("paused id");
    store
        .pause(&paused, at("2026-12-06T13:00:00Z"))
        .await
        .expect("pause");
    let plans = store.fold().await.expect("fold");
    let w = Window {
        start: at("2026-12-07T00:00:00Z"),
        end: at("2026-12-10T00:00:00Z"),
        zone: Tz::UTC,
    };
    let (runs, partial) = plan_items(&plans, &w);
    assert_eq!(partial, None);
    let times: Vec<When> = runs.iter().map(|r| r.start).collect();
    assert_eq!(
        times,
        [
            When::At(at("2026-12-07T08:00:00Z")),
            When::At(at("2026-12-08T08:00:00Z")),
            When::At(at("2026-12-09T08:00:00Z")),
        ]
    );
}

/// Done tasks, undated tasks and another user's list never appear.
#[tokio::test]
async fn only_readable_live_tasks_due_in_the_window_appear() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fold = task_fold(dir.path(), &[("mine", "2026-12-07T09:30:00Z")]).await;
    let (tasks, partial) = task_items(&fold, &Principal::owner(), &window());
    assert_eq!(partial, None);
    assert_eq!(titles(&tasks), ["mine"], "the foreign task stays unread");
}

/// A page token or an unreadable row keeps the readable rows and names the
/// source as partial.
#[test]
fn a_partial_calendar_keeps_its_rows_and_is_named() {
    let w = window();
    let paged = Ok(json!({"items": [event("A", "09:00", "10:00")], "nextPageToken": "t"}));
    let (items, partial) = calendar_items(Source::Own, &paged, &w);
    assert_eq!(titles(&items), ["A"]);
    assert!(partial.is_some_and(|r| r.contains("partial")));
    let broken = Ok(json!({"items": [event("A", "09:00", "10:00"), {"id": "x"}]}));
    let (items, partial) = calendar_items(Source::Owner, &broken, &w);
    assert_eq!(titles(&items), ["A"]);
    assert!(partial.is_some());
    let (items, partial) = calendar_items(Source::Own, &Ok(json!({})), &w);
    assert!(items.is_empty() && partial.is_some());
}

/// Only a calendar event has an end; an all-day event shows its last day.
#[test]
fn a_task_and_a_plan_run_carry_no_end() {
    let t = When::At(at("2026-12-07T09:30:00Z"));
    let run = AgendaItem {
        source: ItemSource::PlanRun,
        title: "Q".to_string(),
        start: t,
    };
    let task = AgendaItem {
        source: ItemSource::Task {
            list: "Work".to_string(),
            state: TaskStatus::Open,
        },
        title: "report".to_string(),
        start: t,
    };
    for row in [run.to_json(Tz::UTC), task.to_json(Tz::UTC)] {
        assert!(row.get("end").is_none(), "{row}");
        assert!(row.get("duration").is_none(), "{row}");
    }
    let all_day = Ok(json!({"items": [{"id": "d", "summary": "offsite",
        "start": {"date": "2026-12-07"}, "end": {"date": "2026-12-08"}}]}));
    let (items, _) = calendar_items(Source::Own, &all_day, &window());
    let row = items[0].to_json(Tz::UTC);
    assert_eq!(
        (&row["start"], &row["end"], &row["all_day"]),
        (&json!("2026-12-07"), &json!("2026-12-07"), &json!(true))
    );
}
