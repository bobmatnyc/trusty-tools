//! Missed runs after downtime (#12837), with a fake clock and poster.
//! Test: this file IS the test.

use chrono_tz::Tz;

use super::tick_tests::FakePoster;
use super::{local, utc};
use crate::plan::rule::{Rule, parse_clock};
use crate::plan::store::{NewPlan, PlanState, PlanStore};
use crate::plan::tick::{slot_key, tick_store};

fn store() -> (tempfile::TempDir, PlanStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    (dir, store)
}

fn plan(rule: Rule, monitor: bool) -> NewPlan {
    NewPlan {
        assistant: "demo-a".to_string(),
        title: "t".to_string(),
        instruction: "i".to_string(),
        rule,
        tz: Tz::UTC,
        monitor,
        origin_thread: None,
    }
}

const CREATED: &str = "2027-01-01T00:00:00Z";

#[tokio::test]
async fn a_recurring_plan_runs_once_after_downtime_and_counts_misses() {
    for (rule, now, fired, misses, next) in [
        (
            Rule::Daily {
                at: parse_clock("09:00").expect("clock"),
            },
            // Down from before Jan 1 09:00 until Jan 5 10:00: five slots due.
            "2027-01-05T10:00:00Z",
            "2027-01-05T09:00:00Z",
            4,
            "2027-01-06T09:00:00Z",
        ),
        (
            Rule::Every { secs: 900 },
            // 00:15 .. 02:00 are due: eight slots.
            "2027-01-01T02:07:00Z",
            "2027-01-01T02:00:00Z",
            7,
            "2027-01-01T02:15:00Z",
        ),
    ] {
        let (_dir, store) = store();
        let p = store
            .add(plan(rule.clone(), false), utc(CREATED))
            .await
            .expect("add");
        let poster = FakePoster::default();
        let runs = tick_store(&store, &poster, utc(now)).await.expect("tick");
        assert_eq!(runs.len(), 1, "{rule:?}: one run for the whole gap");
        assert_eq!(poster.keys(), vec![slot_key(&p.id, utc(fired))], "{rule:?}");
        let fold = store.fold().await.expect("fold");
        let after = fold.get(&p.id).expect("plan");
        assert_eq!(after.misses, misses, "{rule:?}");
        assert_eq!(after.next_run, Some(utc(next)), "{rule:?}");
        assert!(
            tick_store(&store, &poster, utc(now))
                .await
                .expect("tick")
                .is_empty()
        );
    }
}

#[tokio::test]
async fn a_monitor_plan_skips_the_gap() {
    let (_dir, store) = store();
    let p = store
        .add(plan(Rule::Every { secs: 900 }, true), utc(CREATED))
        .await
        .expect("add");
    assert!(p.monitor);
    let poster = FakePoster::default();
    let gap = tick_store(&store, &poster, utc("2027-01-01T02:07:00Z")).await;
    assert!(gap.expect("tick").is_empty(), "the gap is not run");
    let fold = store.fold().await.expect("fold");
    let after = fold.get(&p.id).expect("plan");
    assert_eq!(after.misses, 8);
    assert_eq!(after.state, PlanState::Active);
    assert_eq!(after.next_run, Some(utc("2027-01-01T02:15:00Z")));
    let on_time = tick_store(&store, &poster, utc("2027-01-01T02:15:00Z")).await;
    assert_eq!(on_time.expect("tick").len(), 1, "an on-time slot runs");
}

#[tokio::test]
async fn a_once_plan_within_the_grace_runs_once() {
    let (_dir, store) = store();
    let once = Rule::Once {
        at: local(2027, 1, 2, 9, 0),
    };
    let p = store
        .add(plan(once, false), utc(CREATED))
        .await
        .expect("add");
    let poster = FakePoster::default();
    // 23 hours late.
    let runs = tick_store(&store, &poster, utc("2027-01-03T08:00:00Z")).await;
    assert_eq!(runs.expect("tick").len(), 1);
    let fold = store.fold().await.expect("fold");
    assert_eq!(fold.get(&p.id).expect("plan").state, PlanState::Complete);
    assert_eq!(fold.get(&p.id).expect("plan").misses, 0);
}

#[tokio::test]
async fn a_once_plan_past_the_grace_is_missed_and_not_run() {
    let (_dir, store) = store();
    let once = Rule::Once {
        at: local(2027, 1, 2, 9, 0),
    };
    let p = store
        .add(plan(once, false), utc(CREATED))
        .await
        .expect("add");
    let poster = FakePoster::default();
    // 25 hours late.
    let runs = tick_store(&store, &poster, utc("2027-01-03T10:00:00Z")).await;
    assert!(
        runs.expect("tick").is_empty(),
        "past the grace it is not run"
    );
    assert!(poster.keys().is_empty());
    let fold = store.fold().await.expect("fold");
    let missed = fold.get(&p.id).expect("plan");
    assert_eq!(missed.state, PlanState::Missed);
    assert_eq!(missed.next_run, None);
    assert_eq!(missed.misses, 1);
    let later = tick_store(&store, &poster, utc("2027-02-01T00:00:00Z")).await;
    assert!(later.expect("tick").is_empty());
}
