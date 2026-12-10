//! `ta plan tick` with a fake clock and a fake poster (#12836).
//! Every test uses a store under a temporary directory.
//! Test: this file IS the test.

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{local, utc};
use crate::ask::{Origin, ThreadRef};
use crate::assistants::AssistantHome;
use crate::plan::rule::{Rule, parse_clock};
use crate::plan::store::{
    NewPlan, PLAN_RECORD_VERSION, PlanRecord, PlanState, PlanStore, RunState,
};
use crate::plan::tick::{Poster, homes_under, slot_key, tick_homes, tick_store, tick_store_within};

/// Records every post; fails each one when `fail` is set.
#[derive(Default)]
pub(super) struct FakePoster {
    pub(super) posts: Mutex<Vec<(String, String, String)>>,
    pub(super) fail: bool,
}

impl FakePoster {
    pub(super) fn keys(&self) -> Vec<String> {
        self.posts
            .lock()
            .expect("posts")
            .iter()
            .map(|(_, _, key)| key.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl Poster for FakePoster {
    async fn post(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        assert_eq!(thread.origin, Origin::Task);
        self.posts.lock().expect("posts").push((
            assistant.to_string(),
            text.to_string(),
            thread.key.clone(),
        ));
        if self.fail {
            Err("the model is unavailable".to_string())
        } else {
            Ok("noted".to_string())
        }
    }
}

fn store() -> (tempfile::TempDir, PlanStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    (dir, store)
}

fn plan(rule: Rule, tz: Tz) -> NewPlan {
    NewPlan {
        assistant: "demo-a".to_string(),
        title: "brief".to_string(),
        instruction: "Summarise the inbox".to_string(),
        rule,
        tz,
        monitor: false,
        origin_thread: None,
    }
}

fn daily(at: &str) -> Rule {
    Rule::Daily {
        at: parse_clock(at).expect("clock"),
    }
}

async fn next_of(store: &PlanStore, id: &str) -> Option<DateTime<Utc>> {
    store
        .fold()
        .await
        .expect("fold")
        .get(id)
        .and_then(|p| p.next_run)
}

#[tokio::test]
async fn a_due_plan_posts_once_per_slot() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = FakePoster::default();
    let early = tick_store(&store, &poster, utc("2027-01-01T08:59:59Z")).await;
    assert!(early.expect("tick").is_empty(), "not due yet");

    let slot = utc("2027-01-01T09:00:00Z");
    let runs = tick_store(&store, &poster, slot).await.expect("tick");
    assert_eq!(runs.len(), 1);
    let key = format!("plan_{}@{}", p.id, slot.timestamp());
    assert_eq!(slot_key(&p.id, slot), key);
    assert_eq!(runs[0].key, key);
    assert_eq!(runs[0].state, RunState::Done);
    assert_eq!(poster.keys(), vec![key.clone()]);
    let (assistant, text, _) = poster.posts.lock().expect("posts")[0].clone();
    assert_eq!(assistant, "demo-a");
    assert!(text.ends_with("Summarise the inbox"), "{text}");

    for now in [slot, utc("2027-01-01T09:30:00Z")] {
        let again = tick_store(&store, &poster, now).await.expect("tick");
        assert!(again.is_empty(), "a second tick for the slot posts nothing");
    }
    assert_eq!(poster.keys().len(), 1);
    let fold = store.fold().await.expect("fold");
    let after = fold.get(&p.id).expect("plan");
    assert_eq!(after.last_slot, Some(slot));
    assert_eq!(after.last_state, Some(RunState::Done));
    assert_eq!(
        after.last_thread.as_deref(),
        Some(crate::ask::threads::thread_id(Origin::Task, &key).as_str())
    );
    assert_eq!(after.next_run, Some(utc("2027-01-02T09:00:00Z")));
}

#[tokio::test]
async fn two_racing_ticks_post_a_slot_once() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = FakePoster::default();
    let other = PlanStore::at(store.path());
    let now = utc("2027-01-01T09:00:00Z");
    let (a, b) = tokio::join!(
        tick_store(&store, &poster, now),
        tick_store(&other, &poster, now)
    );
    assert_eq!(a.expect("a").len() + b.expect("b").len(), 1);
    assert_eq!(poster.keys(), vec![slot_key(&p.id, now)]);
}

#[tokio::test]
async fn a_once_plan_in_a_non_utc_zone_fires_once_and_completes() {
    let (_dir, store) = store();
    let once = Rule::Once {
        at: local(2027, 1, 10, 9, 0),
    };
    let p = store
        .add(
            plan(once, chrono_tz::Asia::Tokyo),
            utc("2027-01-01T00:00:00Z"),
        )
        .await
        .expect("add");
    // 09:00 in Tokyo (UTC+9) is 00:00 UTC.
    assert_eq!(p.next_run, Some(utc("2027-01-10T00:00:00Z")));
    let poster = FakePoster::default();
    let before = tick_store(&store, &poster, utc("2027-01-09T23:59:59Z")).await;
    assert!(before.expect("tick").is_empty());
    let runs = tick_store(&store, &poster, utc("2027-01-10T00:00:00Z"))
        .await
        .expect("tick");
    assert_eq!(runs.len(), 1);
    let fold = store.fold().await.expect("fold");
    let done = fold.get(&p.id).expect("plan");
    assert_eq!(done.state, PlanState::Complete);
    assert_eq!(done.next_run, None);
    let later = tick_store(&store, &poster, utc("2027-02-01T00:00:00Z")).await;
    assert!(later.expect("tick").is_empty());
    assert_eq!(poster.keys().len(), 1);
}

#[tokio::test]
async fn a_daily_plan_fires_once_per_local_day_across_dst() {
    let ny = chrono_tz::America::New_York;
    for (at, created, want) in [
        (
            "02:30",
            "2026-03-06T12:00:00Z",
            vec![
                "2026-03-07T07:30:00Z",
                "2026-03-08T07:00:00Z",
                "2026-03-09T06:30:00Z",
            ],
        ),
        (
            "01:30",
            "2026-10-30T12:00:00Z",
            vec![
                "2026-10-31T05:30:00Z",
                "2026-11-01T05:30:00Z",
                "2026-11-02T06:30:00Z",
            ],
        ),
    ] {
        let (_dir, store) = store();
        let p = store
            .add(plan(daily(at), ny), utc(created))
            .await
            .expect("add");
        let poster = FakePoster::default();
        let mut fired = Vec::new();
        for _ in 0..want.len() {
            let now = next_of(&store, &p.id).await.expect("a next run");
            let runs = tick_store(&store, &poster, now).await.expect("tick");
            assert_eq!(runs.len(), 1, "daily {at} at {now}");
            assert!(
                tick_store(&store, &poster, now)
                    .await
                    .expect("tick")
                    .is_empty()
            );
            fired.push(runs[0].slot);
        }
        let want: Vec<_> = want.into_iter().map(utc).collect();
        assert_eq!(fired, want, "daily {at}");
    }
}

#[tokio::test]
async fn a_failed_run_is_recorded_and_reported_once() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = FakePoster {
        fail: true,
        ..FakePoster::default()
    };
    let now = utc("2027-01-01T09:00:00Z");
    let runs = tick_store(&store, &poster, now).await.expect("tick");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Failed);
    assert_eq!(runs[0].error.as_deref(), Some("the model is unavailable"));
    assert!(runs[0].line().contains("failed: the model is unavailable"));
    for t in [now, utc("2027-01-01T12:00:00Z")] {
        assert!(
            tick_store(&store, &poster, t)
                .await
                .expect("tick")
                .is_empty()
        );
    }
    let fold = store.fold().await.expect("fold");
    let failed = fold.get(&p.id).expect("plan");
    assert_eq!(failed.last_state, Some(RunState::Failed));
    assert_eq!(
        failed.last_error.as_deref(),
        Some("the model is unavailable")
    );
}

/// #12835 criterion 4: the last result is in the store, not in memory.
#[tokio::test]
async fn the_last_result_survives_a_restart() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = FakePoster {
        fail: true,
        ..FakePoster::default()
    };
    tick_store(&store, &poster, utc("2027-01-01T09:00:00Z"))
        .await
        .expect("tick");
    let before = store.fold().await.expect("fold");
    let restarted = PlanStore::at(store.path()).fold().await.expect("fold");
    assert_eq!(before, restarted);
    let plan = restarted.get(&p.id).expect("plan");
    assert_eq!(plan.last_slot, Some(utc("2027-01-01T09:00:00Z")));
    assert_eq!(plan.last_state, Some(RunState::Failed));
    assert_eq!(plan.last_error.as_deref(), Some("the model is unavailable"));
    assert_eq!(plan.next_run, Some(utc("2027-01-02T09:00:00Z")));
}

#[tokio::test]
async fn a_slot_fired_but_never_settled_is_posted_again_with_its_key() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let slot = utc("2027-01-01T09:00:00Z");
    let key = slot_key(&p.id, slot);
    // A tick that died after its `fired` record and before its post.
    store
        .apply_many(|_| {
            Ok(vec![PlanRecord::Fired {
                v: PLAN_RECORD_VERSION,
                id: p.id.clone(),
                at: slot,
                slot,
                key: key.clone(),
                thread: crate::ask::threads::thread_id(Origin::Task, &key),
                next_run: Some(utc("2027-01-02T09:00:00Z")),
                skipped: 0,
            }])
        })
        .await
        .expect("fired");
    let poster = FakePoster::default();
    let in_flight = tick_store(&store, &poster, utc("2027-01-01T09:05:00Z")).await;
    assert!(
        in_flight.expect("tick").is_empty(),
        "a young claim is in flight"
    );
    let runs = tick_store(&store, &poster, utc("2027-01-01T09:15:00Z"))
        .await
        .expect("tick");
    assert_eq!(runs.len(), 1);
    assert_eq!(poster.keys(), vec![key]);
    let again = tick_store(&store, &poster, utc("2027-01-01T09:16:00Z")).await;
    assert!(again.expect("tick").is_empty());
    let fold = store.fold().await.expect("fold");
    assert_eq!(
        fold.get(&p.id).expect("plan").last_state,
        Some(RunState::Done)
    );
}

/// Critic fix 1: a slot fired and never settled must not be lost when the
/// next slot fires before the retry age. It is recorded failed and counted.
#[tokio::test]
async fn an_unsettled_slot_is_failed_and_counted_when_the_next_slot_fires() {
    let (_dir, store) = store();
    let p = store
        .add(
            plan(Rule::Every { secs: 300 }, Tz::UTC),
            utc("2027-01-01T09:00:00Z"),
        )
        .await
        .expect("add");
    let a = utc("2027-01-01T09:05:00Z");
    let key_a = slot_key(&p.id, a);
    // Slot A fired; its post never settled (the tick was killed mid-post).
    store
        .apply_many(|_| {
            Ok(vec![PlanRecord::Fired {
                v: PLAN_RECORD_VERSION,
                id: p.id.clone(),
                at: a,
                slot: a,
                key: key_a.clone(),
                thread: crate::ask::threads::thread_id(Origin::Task, &key_a),
                next_run: Some(utc("2027-01-01T09:10:00Z")),
                skipped: 0,
            }])
        })
        .await
        .expect("fired");
    let poster = FakePoster::default();
    let b = utc("2027-01-01T09:10:00Z");
    let runs = tick_store(&store, &poster, b).await.expect("tick");
    assert_eq!(poster.keys(), vec![slot_key(&p.id, b)], "slot B runs");
    assert_eq!(runs.len(), 1);
    let text = std::fs::read_to_string(store.path()).expect("store");
    let settled_a = text
        .lines()
        .map(|l| serde_json::from_str::<PlanRecord>(l).expect("record"))
        .find_map(|r| match r {
            PlanRecord::Settled {
                slot, state, error, ..
            } if slot == a => Some((state, error)),
            _ => None,
        });
    let (state, error) = settled_a.expect("slot A is recorded, not dropped");
    assert_eq!(state, RunState::Failed);
    assert!(
        error.as_deref().is_some_and(|e| e.contains("not settled")),
        "{error:?}"
    );
    let fold = store.fold().await.expect("fold");
    let after = fold.get(&p.id).expect("plan");
    assert_eq!(after.misses, 1, "slot A counts as a miss");
    assert_eq!(after.last_slot, Some(b));
    assert_eq!(after.last_state, Some(RunState::Done));
}

/// Critic fix 2: a post that never replies is cut off at the limit and the
/// slot is settled failed, so one hung turn cannot hold the runner.
#[tokio::test]
async fn a_post_past_the_limit_is_settled_failed() {
    struct Hung;
    #[async_trait::async_trait]
    impl Poster for Hung {
        async fn post(&self, _: &str, _: &str, _: &ThreadRef) -> Result<String, String> {
            std::future::pending().await
        }
    }
    let (_dir, store) = store();
    let p = store
        .add(
            plan(Rule::Every { secs: 300 }, Tz::UTC),
            utc("2027-01-01T09:00:00Z"),
        )
        .await
        .expect("add");
    let limit = std::time::Duration::from_millis(50);
    let runs = tick_store_within(&store, &Hung, utc("2027-01-01T09:05:00Z"), limit)
        .await
        .expect("tick");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Failed);
    let fold = store.fold().await.expect("fold");
    let after = fold.get(&p.id).expect("plan");
    assert_eq!(after.last_state, Some(RunState::Failed));
    assert!(
        after
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("no reply within")),
        "{:?}",
        after.last_error
    );
}

/// One instance home under a temporary root, and its plan store: the store
/// `ta plan delete` finds through `PlanStore::for_home`.
fn home_store() -> (tempfile::TempDir, Vec<AssistantHome>, PlanStore) {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("demo-a");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    let homes = homes_under(root.path()).expect("homes");
    assert_eq!(homes.len(), 1);
    let store = PlanStore::for_home(&homes[0]);
    (root, homes, store)
}

/// Every `fired` record's slot for `id`, read from the file.
fn fired_slots(store: &PlanStore, id: &str) -> Vec<DateTime<Utc>> {
    std::fs::read_to_string(store.path())
        .expect("store")
        .lines()
        .map(|l| serde_json::from_str::<PlanRecord>(l).expect("record"))
        .filter_map(|r| match r {
            PlanRecord::Fired { id: rid, slot, .. } if rid == id => Some(slot),
            _ => None,
        })
        .collect()
}

/// #13112: a plan deleted between two slots fires at the first and never at
/// the second; the second tick claims no thread and reports no error.
#[tokio::test]
async fn a_plan_deleted_between_slots_does_not_fire_at_the_next_slot() {
    let (_root, homes, store) = home_store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = FakePoster::default();
    let slot1 = utc("2027-01-01T09:00:00Z");
    let first = tick_homes(&homes, &poster, slot1).await;
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.runs.len(), 1);
    assert_eq!(first.runs[0].state, RunState::Done);
    assert_eq!(poster.keys(), vec![slot_key(&p.id, slot1)]);

    // The `ta plan delete` path: the home's store, then `PlanStore::delete`.
    let deleted = store
        .delete(&p.id, utc("2027-01-01T12:00:00Z"))
        .await
        .expect("delete");
    assert_eq!(deleted.state, PlanState::Deleted);

    let slot2 = utc("2027-01-02T09:00:00Z");
    for now in [slot2, utc("2027-01-02T09:30:00Z")] {
        let second = tick_homes(&homes, &poster, now).await;
        assert!(second.errors.is_empty(), "{:?}", second.errors);
        assert!(second.runs.is_empty(), "a deleted plan fires nothing");
    }
    assert_eq!(poster.keys(), vec![slot_key(&p.id, slot1)]);
    assert_eq!(fired_slots(&store, &p.id), vec![slot1], "no slot-2 claim");
    assert!(store.fold().await.expect("fold").get(&p.id).is_none());
}

/// Deletes the plan while its post is in flight, then answers.
struct DeletingPoster {
    store: PlanStore,
    id: String,
    inner: FakePoster,
}

#[async_trait::async_trait]
impl Poster for DeletingPoster {
    async fn post(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        self.store
            .delete(&self.id, utc("2027-01-01T09:00:01Z"))
            .await
            .map_err(|e| e.to_string())?;
        self.inner.post(assistant, text, thread).await
    }
}

/// #13112: a plan deleted while its slot-1 post is in flight settles that
/// run without an error and never fires at slot 2.
#[tokio::test]
async fn a_plan_deleted_while_its_run_is_in_flight_does_not_fire_again() {
    let (_root, homes, store) = home_store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
        .await
        .expect("add");
    let poster = DeletingPoster {
        store: PlanStore::at(store.path()),
        id: p.id.clone(),
        inner: FakePoster::default(),
    };
    let slot1 = utc("2027-01-01T09:00:00Z");
    let first = tick_homes(&homes, &poster, slot1).await;
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.runs.len(), 1);
    assert_eq!(first.runs[0].state, RunState::Done, "the run settles");
    assert!(store.fold().await.expect("fold").get(&p.id).is_none());

    let slot2 = utc("2027-01-02T09:00:00Z");
    let second = tick_homes(&homes, &poster, slot2).await;
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert!(second.runs.is_empty(), "a deleted plan fires nothing");
    assert_eq!(poster.inner.keys(), vec![slot_key(&p.id, slot1)]);
    assert_eq!(fired_slots(&store, &p.id), vec![slot1], "no slot-2 claim");
}
