//! The plan store: persistence, the due query and locking (#12835).
//! Every test uses a store under a temporary directory.
//! Test: this file IS the test.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc, Weekday};
use chrono_tz::Tz;

use super::{local, utc};
use crate::handoff::ledger::LockedJsonl;
use crate::plan::PlanError;
use crate::plan::rule::{Rule, parse_clock};
use crate::plan::store::{NewPlan, PlanFold, PlanRecord, PlanState, PlanStore};

fn store() -> (tempfile::TempDir, PlanStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("stores").join("plans.jsonl"));
    (dir, store)
}

fn daily(title: &str, at: &str) -> NewPlan {
    NewPlan {
        assistant: "demo-a".to_string(),
        title: title.to_string(),
        instruction: format!("{title} instruction"),
        rule: Rule::Daily {
            at: parse_clock(at).expect("clock"),
        },
        tz: Tz::UTC,
        monitor: false,
    }
}

fn lines(store: &PlanStore) -> usize {
    std::fs::read_to_string(store.path())
        .expect("read store")
        .lines()
        .count()
}

const NOW: &str = "2027-01-01T00:00:00Z";

fn now() -> DateTime<Utc> {
    utc(NOW)
}

#[tokio::test]
async fn a_restart_reads_the_same_fold() {
    let (_dir, store) = store();
    let a = store
        .add(daily("brief", "09:00"), now())
        .await
        .expect("add a");
    let weekly = NewPlan {
        rule: Rule::Weekly {
            weekday: Weekday::Fri,
            at: parse_clock("17:30").expect("clock"),
        },
        tz: chrono_tz::America::New_York,
        ..daily("review", "00:00")
    };
    let b = store.add(weekly, now()).await.expect("add b");
    let once = NewPlan {
        rule: Rule::Once {
            at: local(2027, 2, 1, 8, 0),
        },
        ..daily("reminder", "00:00")
    };
    let c = store.add(once, now()).await.expect("add c");
    store.pause(&b.id, now()).await.expect("pause b");

    assert_eq!(a.next_run, Some(utc("2027-01-01T09:00:00Z")));
    // 2027-01-01 is a Friday; 17:30 EST is 22:30 UTC.
    assert_eq!(b.next_run, Some(utc("2027-01-01T22:30:00Z")));
    assert_eq!(c.next_run, Some(utc("2027-02-01T08:00:00Z")));
    assert_eq!(a.state, PlanState::Active);

    let first = store.fold().await.expect("fold");
    // A restart: a new store value over the same file.
    let again = PlanStore::at(store.path())
        .fold()
        .await
        .expect("fold again");
    assert_eq!(first, again);
    assert_eq!(first.live().count(), 3);
    assert_eq!(first.get(&a.id), Some(&a));
    assert_eq!(first.get(&c.id), Some(&c));
    let paused = first.get(&b.id).expect("b");
    assert_eq!(paused.state, PlanState::Paused);
    assert_eq!(paused.next_run, None);
    assert_eq!(paused.tz, "America/New_York");
    assert_eq!(lines(&store), 4);

    let text = std::fs::read_to_string(store.path()).expect("read");
    let records: Vec<PlanRecord> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("record"))
        .collect();
    assert_eq!(PlanFold::from_records(&records), first);
}

#[tokio::test]
async fn paused_and_deleted_plans_are_never_due() {
    let (_dir, store) = store();
    let a = store.add(daily("a", "09:00"), now()).await.expect("a");
    let b = store.add(daily("b", "09:00"), now()).await.expect("b");
    let c = store.add(daily("c", "09:00"), now()).await.expect("c");
    let later = utc("2027-01-02T00:00:00Z");
    let due = |fold: &PlanFold| -> HashSet<String> {
        fold.due(later).into_iter().map(|p| p.id.clone()).collect()
    };
    let fold = store.fold().await.expect("fold");
    assert_eq!(due(&fold).len(), 3);
    assert!(fold.due(utc("2027-01-01T08:59:00Z")).is_empty());

    store.pause(&a.id, now()).await.expect("pause");
    let again = store.pause(&a.id, now()).await.expect("pause twice");
    assert_eq!(again.state, PlanState::Paused);
    let deleted = store.delete(&b.id, now()).await.expect("delete");
    assert_eq!(deleted.state, PlanState::Deleted);
    assert_eq!(deleted.next_run, None);
    assert_eq!(lines(&store), 5, "a repeated pause appends nothing");

    let fold = store.fold().await.expect("fold");
    assert_eq!(due(&fold), HashSet::from([c.id.clone()]));
    assert!(fold.get(&b.id).is_none());
    assert_eq!(fold.live().count(), 2);
    for result in [
        store.delete(&b.id, now()).await,
        store.pause(&b.id, now()).await,
        store.resume(&b.id, now()).await,
        store.pause("nosuchplan", now()).await,
    ] {
        assert!(
            matches!(result, Err(PlanError::UnknownPlan(_))),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn resume_skips_the_paused_slots() {
    let (_dir, store) = store();
    let plan = store.add(daily("a", "09:00"), now()).await.expect("add");
    store.pause(&plan.id, now()).await.expect("pause");
    let resumed = store
        .resume(&plan.id, utc("2027-01-05T10:00:00Z"))
        .await
        .expect("resume");
    assert_eq!(resumed.state, PlanState::Active);
    assert_eq!(resumed.next_run, Some(utc("2027-01-06T09:00:00Z")));
    let same = store
        .resume(&plan.id, utc("2027-01-07T10:00:00Z"))
        .await
        .expect("resume an active plan");
    assert_eq!(same, resumed, "resuming an active plan changes nothing");
}

#[tokio::test]
async fn a_past_once_is_refused() {
    let (_dir, store) = store();
    let past = NewPlan {
        rule: Rule::Once {
            at: local(2026, 12, 31, 8, 0),
        },
        ..daily("late", "00:00")
    };
    let result = store.add(past, now()).await;
    assert!(
        matches!(result, Err(PlanError::InvalidRule(_))),
        "{result:?}"
    );
    assert!(!store.path().exists(), "a refused add writes nothing");
}

#[tokio::test]
async fn the_lock_is_free_between_operations() {
    let (_dir, store) = store();
    let plan = store.add(daily("a", "09:00"), now()).await.expect("add");
    // A sibling test that forks a child copies this process's open files
    // until the child's exec closes them (O_CLOEXEC), so a copy of the
    // store's descriptor can hold the lock for a moment. A bounded retry
    // tells that from a lock this store keeps between operations.
    let probe = || {
        let file = std::fs::File::open(store.path()).expect("open");
        for _ in 0..100 {
            if file.try_lock().is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the store lock is held between operations");
    };
    probe();
    store.pause(&plan.id, now()).await.expect("pause");
    probe();
    store.fold().await.expect("fold");
    probe();
    store.delete(&plan.id, now()).await.expect("delete");
    probe();

    // The probe can fail: while an operation holds the lock, it is taken.
    let held = LockedJsonl::<PlanRecord>::open(store.path())
        .await
        .expect("lock");
    let file = std::fs::File::open(store.path()).expect("open");
    assert!(file.try_lock().is_err(), "a held store lock is seen");
    drop(held);
    probe();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_lose_no_record() {
    let (_dir, store) = store();
    let path = Arc::new(store.path().to_path_buf());
    let tasks: Vec<_> = (0..8)
        .map(|w| {
            let path = Arc::clone(&path);
            tokio::spawn(async move {
                // Each writer is its own store value, as each process would be.
                let mine = PlanStore::at(path.as_path());
                for i in 0..10 {
                    mine.add(daily(&format!("w{w}-{i}"), "09:00"), now())
                        .await
                        .expect("add");
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("join");
    }
    let fold = store.fold().await.expect("fold");
    let titles: HashSet<_> = fold.live().map(|p| p.title.clone()).collect();
    assert_eq!(fold.live().count(), 80);
    assert_eq!(titles.len(), 80);
    assert_eq!(lines(&store), 80);
}
