//! Resuming a plan whose slot passed while it was paused (#14119), with a
//! fixed clock and a fake poster.
//! Test: this file IS the test.

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;

use super::tick_tests::FakePoster;
use super::{local, utc};
use crate::plan::rule::{Rule, parse_clock};
use crate::plan::store::{NewPlan, PLAN_RECORD_VERSION, Plan, PlanRecord, PlanState, PlanStore};
use crate::plan::tick::{slot_key, tick_store};

const CREATED: &str = "2027-01-01T00:00:00Z";
const DUE: &str = "2027-01-02T09:00:00Z";

fn due() -> DateTime<Utc> {
    utc(DUE)
}

fn once() -> Rule {
    Rule::Once {
        at: local(2027, 1, 2, 9, 0),
    }
}

/// A store holding one plan with `rule`, created at [`CREATED`].
async fn seeded(rule: Rule, monitor: bool) -> (tempfile::TempDir, PlanStore, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let new = NewPlan {
        assistant: "demo-a".to_string(),
        title: "t".to_string(),
        instruction: "i".to_string(),
        rule,
        tz: Tz::UTC,
        monitor,
        origin_thread: None,
    };
    let id = store.add(new, utc(CREATED)).await.expect("add").id;
    (dir, store, id)
}

/// The same, with the plan paused an hour before its due time.
async fn paused_once() -> (tempfile::TempDir, PlanStore, String) {
    let (dir, store, id) = seeded(once(), false).await;
    let at = due() - TimeDelta::hours(1);
    store.pause(&id, at).await.expect("pause");
    (dir, store, id)
}

async fn read(store: &PlanStore, id: &str) -> Plan {
    let fold = store.fold().await.expect("fold");
    fold.get(id).expect("plan").clone()
}

/// How many runs a tick at `now` made, through a new store value: a daemon
/// restart between two operations.
async fn tick(store: &PlanStore, poster: &FakePoster, now: DateTime<Utc>) -> usize {
    let restarted = PlanStore::at(store.path());
    tick_store(&restarted, poster, now)
        .await
        .expect("tick")
        .len()
}

/// #14119: the reported bug, and the last instant of the grace.
#[tokio::test]
async fn a_once_plan_resumed_within_the_grace_runs_once_on_the_next_tick() {
    for late in [
        TimeDelta::zero(),
        TimeDelta::seconds(30),
        TimeDelta::hours(24),
    ] {
        let (_dir, store, id) = paused_once().await;
        let at = due() + late;
        let resumed = store.resume(&id, at).await.expect("resume");
        assert_eq!(resumed.state, PlanState::Active, "{late}");
        assert_eq!(resumed.next_run, Some(due()), "{late}");
        let poster = FakePoster::default();
        // The next tick is always a little later than the resume.
        let next = at + TimeDelta::seconds(20);
        assert_eq!(tick(&store, &poster, next).await, 1, "{late}");
        assert_eq!(poster.keys(), vec![slot_key(&id, due())], "{late}");
        let later = next + TimeDelta::hours(1);
        assert_eq!(tick(&store, &poster, later).await, 0, "{late}: only once");
        let after = read(&store, &id).await;
        assert_eq!(after.state, PlanState::Complete, "{late}");
        assert_eq!(after.misses, 0, "{late}");
    }
}

#[tokio::test]
async fn a_once_plan_resumed_past_the_grace_is_recorded_as_missed() {
    for over in [TimeDelta::milliseconds(1), TimeDelta::days(30)] {
        let (_dir, store, id) = paused_once().await;
        let at = due() + TimeDelta::hours(24) + over;
        let missed = store.resume(&id, at).await.expect("resume");
        assert_eq!(missed.state, PlanState::Missed, "{over}");
        assert_eq!(missed.next_run, None, "{over}");
        assert_eq!(missed.misses, 1, "{over}");
        let again = store.resume(&id, at).await.expect("resume twice");
        assert_eq!(again, missed, "{over}: counted once");
        let poster = FakePoster::default();
        assert_eq!(tick(&store, &poster, at).await, 0, "{over}");
        assert_eq!(read(&store, &id).await, missed, "{over}");
    }
}

#[tokio::test]
async fn a_once_plan_resumed_before_its_due_time_runs_when_due() {
    let (_dir, store, id) = paused_once().await;
    let early = due() - TimeDelta::seconds(1);
    let resumed = store.resume(&id, early).await.expect("resume");
    assert_eq!(resumed.state, PlanState::Active);
    assert_eq!(resumed.next_run, Some(due()));
    let poster = FakePoster::default();
    assert_eq!(tick(&store, &poster, early).await, 0, "not yet due");
    assert_eq!(tick(&store, &poster, due()).await, 1);
}

#[tokio::test]
async fn a_once_plan_that_ran_does_not_run_again_after_pause_and_resume() {
    let (_dir, store, id) = seeded(once(), false).await;
    let poster = FakePoster::default();
    assert_eq!(tick(&store, &poster, due()).await, 1);
    let at = due() + TimeDelta::hours(1);
    store.pause(&id, at).await.expect("pause");
    let resumed = store.resume(&id, at).await.expect("resume");
    assert_eq!(resumed.state, PlanState::Complete);
    assert_eq!(tick(&store, &poster, at).await, 0);
    assert_eq!(poster.keys().len(), 1);
}

#[tokio::test]
async fn a_once_plan_resumed_twice_runs_once() {
    let (_dir, store, id) = paused_once().await;
    let at = due() + TimeDelta::hours(2);
    let first = store.resume(&id, at).await.expect("resume");
    let later = at + TimeDelta::minutes(1);
    let second = store.resume(&id, later).await.expect("resume twice");
    assert_eq!(second, first, "the second resume changes nothing");
    let poster = FakePoster::default();
    assert_eq!(tick(&store, &poster, later).await, 1);
    let third = store
        .resume(&id, later)
        .await
        .expect("resume after the run");
    assert_eq!(third.state, PlanState::Complete);
    assert_eq!(tick(&store, &poster, later).await, 0);
}

/// Pausing again drops the first resume: the grace is measured from the due
/// time at each resume, so repeated resumes cannot extend it.
#[tokio::test]
async fn a_second_pause_does_not_extend_the_grace() {
    let (_dir, store, id) = paused_once().await;
    let first = due() + TimeDelta::hours(23);
    store.resume(&id, first).await.expect("resume");
    store.pause(&id, first).await.expect("pause again");
    let second = due() + TimeDelta::hours(25);
    let missed = store.resume(&id, second).await.expect("resume again");
    assert_eq!(missed.state, PlanState::Missed);
}

/// A runner down for more than the grace after the resume misses the plan,
/// as it does a plan that was never paused.
#[tokio::test]
async fn a_resumed_once_plan_is_missed_when_no_tick_follows_within_the_grace() {
    let (_dir, store, id) = paused_once().await;
    let at = due() + TimeDelta::hours(1);
    store.resume(&id, at).await.expect("resume");
    let poster = FakePoster::default();
    let late = at + TimeDelta::hours(24) + TimeDelta::seconds(1);
    assert_eq!(tick(&store, &poster, late).await, 0);
    assert_eq!(read(&store, &id).await.state, PlanState::Missed);
}

/// A late resume writes `resumed`, then `skipped`. A store holding only the
/// first (a kill or a full disk between them) must not run the plan: a tick
/// or another resume records it as missed, also when the clock stepped back.
#[tokio::test]
async fn a_late_resume_without_its_skipped_record_never_runs() {
    let grace = TimeDelta::hours(24);
    let ms = TimeDelta::milliseconds(1);
    let cases = [
        (grace, grace, PlanState::Complete),
        (grace + ms, grace + ms, PlanState::Missed),
        (grace + ms, grace - ms, PlanState::Missed),
        (TimeDelta::days(30), TimeDelta::days(30), PlanState::Missed),
    ];
    for (late, tick_late, state) in cases {
        for resume_again in [false, true] {
            let (_dir, store, id) = paused_once().await;
            let half = PlanRecord::Resumed {
                v: PLAN_RECORD_VERSION,
                id: id.clone(),
                at: due() + late,
                next_run: Some(due()),
                edit: None,
                check_run: None,
            };
            store.apply_many(|_| Ok(vec![half])).await.expect("half");
            let now = due() + tick_late;
            let what = format!("{late} {tick_late} {resume_again}");
            if resume_again && state == PlanState::Missed {
                let again = store.resume(&id, due() + late).await.expect("resume");
                assert_eq!(again.state, PlanState::Missed, "{what}");
            }
            let poster = FakePoster::default();
            let runs = usize::from(state == PlanState::Complete);
            assert_eq!(tick(&store, &poster, now).await, runs, "{what}");
            let after = read(&store, &id).await;
            assert_eq!(after.state, state, "{what}");
            assert_eq!(after.misses, u32::from(runs == 0), "{what}");
        }
    }
}

/// A store written before #14119 can hold an active `once` with no next run.
/// Ticks leave it alone; a resume now settles it.
#[tokio::test]
async fn resuming_a_stuck_once_plan_repairs_it() {
    for (late, state) in [
        (TimeDelta::hours(2), PlanState::Active),
        (TimeDelta::hours(25), PlanState::Missed),
    ] {
        let (_dir, store, id) = paused_once().await;
        let old = PlanRecord::Resumed {
            v: PLAN_RECORD_VERSION,
            id: id.clone(),
            at: due() + TimeDelta::hours(1),
            next_run: None,
            edit: None,
            check_run: None,
        };
        store.apply_many(|_| Ok(vec![old])).await.expect("old line");
        let at = due() + late;
        let poster = FakePoster::default();
        assert_eq!(tick(&store, &poster, at).await, 0);
        let stuck = read(&store, &id).await;
        assert_eq!((stuck.state, stuck.next_run), (PlanState::Active, None));

        let repaired = store.resume(&id, at).await.expect("resume");
        assert_eq!(repaired.state, state);
        let runs = usize::from(state == PlanState::Active);
        assert_eq!(tick(&store, &poster, at).await, runs);
    }
}

/// Recurring plans, monitors included, still resume at the first slot after
/// the resume and count no misses.
#[tokio::test]
async fn a_recurring_plan_resumes_at_its_next_slot_without_a_catch_up() {
    let daily = Rule::Daily {
        at: parse_clock("09:00").expect("clock"),
    };
    let every = Rule::Every { secs: 900 };
    for (rule, monitor, next) in [
        (daily, false, "2027-01-06T09:00:00Z"),
        (every.clone(), false, "2027-01-05T10:15:00Z"),
        (every, true, "2027-01-05T10:15:00Z"),
    ] {
        let (_dir, store, id) = seeded(rule.clone(), monitor).await;
        store.pause(&id, utc(CREATED)).await.expect("pause");
        let at = utc("2027-01-05T10:00:00Z");
        let resumed = store.resume(&id, at).await.expect("resume");
        assert_eq!(resumed.state, PlanState::Active, "{rule:?}");
        assert_eq!(resumed.next_run, Some(utc(next)), "{rule:?}");
        assert_eq!(resumed.misses, 0, "{rule:?}");
        let poster = FakePoster::default();
        assert_eq!(tick(&store, &poster, at).await, 0, "{rule:?}");
        assert_eq!(tick(&store, &poster, utc(next)).await, 1, "{rule:?}");
    }
}
