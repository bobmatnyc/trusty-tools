//! The plan store: persistence, the due query and locking (#12835).
//! Every test uses a store under a temporary directory.
//! Test: this file IS the test.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc, Weekday};
use chrono_tz::Tz;

use super::tick_tests::FakePoster;
use super::{local, utc};
use crate::handoff::ledger::LockedJsonl;
use crate::plan::PlanError;
use crate::plan::check::CheckSpec;
use crate::plan::rule::{Rule, parse_clock};
use crate::plan::store::{NewPlan, Plan, PlanFold, PlanRecord, PlanState, PlanStore};
use crate::plan::tick::tick_store;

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
        origin_thread: None,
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

/// A `created` line as a `ta` without #13112 wrote it: no `origin_thread`.
const OLD_CREATED: &str = concat!(
    r#"{"kind":"created","v":1,"id":"a1b2c3d4e5f6","at":"2027-01-01T00:00:00Z","#,
    r#""assistant":"demo-a","title":"t","instruction":"i","rule":{"kind":"hourly"},"#,
    r#""tz":"UTC","next_run":"2027-01-01T01:00:00Z"}"#
);

// See #13112: an old store loads; the link is absent, never invented.
#[tokio::test]
async fn a_line_without_origin_thread_loads() {
    let (_dir, store) = store();
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    std::fs::write(store.path(), format!("{OLD_CREATED}\n")).expect("write");
    let fold = store.fold().await.expect("fold");
    let plan = fold.get("a1b2c3d4e5f6").expect("the old plan");
    assert_eq!(plan.origin_thread, None);
    let view = serde_json::to_value(plan).expect("view");
    assert!(view.get("origin_thread").is_none(), "{view}");
}

// See #13112: the link is written, read back and shown by the plan view.
#[tokio::test]
async fn a_record_with_origin_thread_round_trips() {
    let (_dir, store) = store();
    let new = NewPlan {
        origin_thread: Some("thr_0123456789abcdef".to_string()),
        ..daily("linked", "09:00")
    };
    let added = store.add(new, now()).await.expect("add");
    let raw = std::fs::read_to_string(store.path()).expect("read");
    assert!(
        raw.contains(r#""origin_thread":"thr_0123456789abcdef""#),
        "{raw}"
    );
    let record: PlanRecord = serde_json::from_str(raw.trim_end()).expect("record");
    let text = serde_json::to_string(&record).expect("ser");
    let again: PlanRecord = serde_json::from_str(&text).expect("de");
    assert_eq!(again, record);
    let fold = store.fold().await.expect("fold");
    let plan = fold.get(&added.id).expect("plan");
    assert_eq!(plan.origin_thread.as_deref(), Some("thr_0123456789abcdef"));
    let view = serde_json::to_value(plan).expect("view");
    assert_eq!(view["origin_thread"], "thr_0123456789abcdef");
    // A plan made without the link writes no `origin_thread` key at all.
    store
        .add(daily("plain", "10:00"), now())
        .await
        .expect("add");
    let raw = std::fs::read_to_string(store.path()).expect("read");
    let last = raw.lines().last().expect("line");
    assert!(!last.contains("origin_thread"), "{last}");
}

// See #13112: an older `ta` reads a newer file, so `PlanRecord` must ignore a
// field it does not know (no `deny_unknown_fields`).
#[test]
fn a_record_with_an_unknown_field_still_parses() {
    let mut line: serde_json::Value = serde_json::from_str(OLD_CREATED).expect("json");
    line["origin_thread"] = "thr_x".into();
    line["a_field_from_a_later_ta"] = serde_json::json!({ "any": [1, 2] });
    let created: PlanRecord = serde_json::from_value(line).expect("tolerant");
    assert_eq!(created.id(), "a1b2c3d4e5f6");
    let paused = concat!(
        r#"{"kind":"paused","v":1,"id":"a1b2c3d4e5f6","#,
        r#""at":"2027-01-01T00:00:00Z","later":true}"#
    );
    let paused: PlanRecord = serde_json::from_str(paused).expect("tolerant");
    let fold = PlanFold::from_records(&[created, paused]);
    assert_eq!(
        fold.get("a1b2c3d4e5f6").map(|p| p.state),
        Some(PlanState::Paused)
    );
}

/// A plan linked to the card thread `thr_0123456789abcdef`.
fn linked(title: &str) -> NewPlan {
    NewPlan {
        origin_thread: Some("thr_0123456789abcdef".to_string()),
        ..daily(title, "09:00")
    }
}

// See #13284: the same create twice from one thread makes one plan.
#[tokio::test]
async fn a_repeated_linked_add_returns_the_first_plan() {
    let (_dir, store) = store();
    let first = store.add(linked("brief"), now()).await.expect("add 1");
    let second = store.add(linked("brief"), now()).await.expect("add 2");
    assert_eq!(second.id, first.id);
    assert_eq!(second, first);
    assert_eq!(store.fold().await.expect("fold").live().count(), 1);
    assert_eq!(lines(&store), 1);
}

// See #13284: racing writers on one file still make one plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_linked_adds_make_one_plan() {
    let (_dir, store) = store();
    let path = Arc::new(store.path().to_path_buf());
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let path = Arc::clone(&path);
            tokio::spawn(async move {
                let mine = PlanStore::at(path.as_path());
                mine.add(linked("brief"), now()).await.expect("add").id
            })
        })
        .collect();
    let mut ids = HashSet::new();
    for task in tasks {
        ids.insert(task.await.expect("join"));
    }
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(store.fold().await.expect("fold").live().count(), 1);
    assert_eq!(lines(&store), 1);
}

// See #13284: without a thread link, the same create twice makes one plan.
#[tokio::test]
async fn a_repeated_unlinked_add_returns_the_first_plan() {
    let (_dir, store) = store();
    let first = store.add(daily("brief", "09:00"), now()).await.expect("1");
    let later = utc("2027-01-01T00:05:00Z");
    let second = store.add(daily("brief", "09:00"), later).await.expect("2");
    assert_eq!(second, first);
    assert_eq!(store.fold().await.expect("fold").live().count(), 1);
    assert_eq!(lines(&store), 1);
}

// See #13284: racing creates without a thread link make one plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_unlinked_adds_make_one_plan() {
    let (_dir, store) = store();
    let path = Arc::new(store.path().to_path_buf());
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let path = Arc::clone(&path);
            tokio::spawn(async move {
                let mine = PlanStore::at(path.as_path());
                mine.add(daily("brief", "09:00"), now())
                    .await
                    .expect("add")
                    .id
            })
        })
        .collect();
    let mut ids = HashSet::new();
    for task in tasks {
        ids.insert(task.await.expect("join"));
    }
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(lines(&store), 1);
}

// See #13284: each field that changes what fires, or when, makes a new plan.
#[tokio::test]
async fn a_different_create_makes_its_own_plan() {
    let (_dir, store) = store();
    let base = || daily("brief", "09:00");
    let other_thread = NewPlan {
        origin_thread: Some("thr_other".to_string()),
        ..base()
    };
    let variants = [
        base(),
        NewPlan {
            instruction: "something else".to_string(),
            ..base()
        },
        NewPlan {
            rule: daily("brief", "10:00").rule,
            ..base()
        },
        NewPlan {
            tz: Tz::America__New_York,
            ..base()
        },
        NewPlan {
            assistant: "demo-b".to_string(),
            ..base()
        },
        NewPlan {
            monitor: true,
            ..base()
        },
        linked("brief"),
        NewPlan {
            monitor: true,
            ..linked("brief")
        },
        NewPlan {
            title: "another title".to_string(),
            ..base()
        },
        other_thread,
    ];
    let mut ids = HashSet::new();
    for new in variants.clone() {
        ids.insert(store.add(new, now()).await.expect("add").id);
    }
    assert_eq!(ids.len(), variants.len(), "{ids:?}");

    // Each repeats onto itself, so no plan's thread was changed.
    for new in variants.clone() {
        let thread = new.origin_thread.clone();
        let again = store.add(new, now()).await.expect("again");
        assert!(ids.contains(&again.id), "{again:?}");
        assert_eq!(again.origin_thread, thread);
    }
    // A check is its own plan, and so is another selection.
    let spec = |labels: &[&str]| {
        let labels = labels.iter().map(|l| (*l).to_string()).collect();
        CheckSpec::email("work", labels).expect("spec")
    };
    let check = store.add_check(base(), spec(&[]), now()).await.expect("c");
    assert!(!ids.contains(&check.id));
    let news = store.add_check(base(), spec(&["News"]), now()).await;
    assert_ne!(news.expect("news").id, check.id);
    let again = store.add_check(base(), spec(&[]), now()).await;
    assert_eq!(again.expect("again").id, check.id);
    assert_eq!(lines(&store), variants.len() + 2);
}

// See #13284: the title is part of the text that fires, with or without a thread.
#[tokio::test]
async fn a_create_with_another_title_makes_its_own_plan() {
    let (_dir, store) = store();
    for base in [daily("brief", "09:00"), linked("brief")] {
        let retitled = NewPlan {
            title: "another title".to_string(),
            ..base.clone()
        };
        let first = store.add(base.clone(), now()).await.expect("add");
        let second = store.add(retitled.clone(), now()).await.expect("retitled");
        assert_ne!(second.id, first.id);
        assert_eq!(second.title, "another title");
        for (new, want) in [(base, &first), (retitled, &second)] {
            let again = store.add(new, now()).await.expect("again");
            assert_eq!(again.id, want.id);
        }
    }
    assert_eq!(lines(&store), 4);
}

/// The refusal of a create whose only equal plan, `id`, is paused.
fn assert_paused_refusal(result: Result<Plan, PlanError>, id: &str) {
    let refused = result.expect_err("a paused plan is no answer");
    assert!(refused.is_refusal(), "{refused:?}");
    let why = refused.to_string();
    assert!(why.contains(id) && why.contains("is paused"), "{why}");
}

// See #13284: a paused plan never fires, so a create must not report it.
#[tokio::test]
async fn a_repeat_of_a_paused_plan_is_refused_with_its_id() {
    for base in [daily("brief", "09:00"), linked("brief")] {
        let (_dir, store) = store();
        let first = store.add(base.clone(), now()).await.expect("add");
        store.pause(&first.id, now()).await.expect("pause");
        assert_paused_refusal(store.add(base.clone(), now()).await, &first.id);
        assert_eq!(lines(&store), 2, "created and paused only");
        let fold = store.fold().await.expect("fold");
        assert_eq!(fold.live().count(), 1);
        let state = fold.get(&first.id).map(|p| p.state);
        assert_eq!(state, Some(PlanState::Paused), "not resumed");

        // Once resumed it answers again.
        store.resume(&first.id, now()).await.expect("resume");
        let again = store.add(base, now()).await.expect("resumed");
        assert_eq!(again.id, first.id);
    }
    let (_dir, store) = store();
    let spec = || CheckSpec::email("work", Vec::new()).expect("spec");
    let first = store
        .add_check(daily("brief", "09:00"), spec(), now())
        .await;
    let first = first.expect("add");
    store.pause(&first.id, now()).await.expect("pause");
    let again = store
        .add_check(daily("brief", "09:00"), spec(), now())
        .await;
    assert_paused_refusal(again, &first.id);
}

// See #13284: stored duplicates, the lower id paused: the active one answers.
#[tokio::test]
async fn an_active_plan_answers_before_a_paused_one() {
    let thread = r#""tz":"UTC","origin_thread":"thr_0123456789abcdef","#;
    for link in [None, Some("thr_0123456789abcdef".to_string())] {
        let (_dir, store) = store();
        let created = match link {
            Some(_) => OLD_CREATED.replace(r#""tz":"UTC","#, thread),
            None => OLD_CREATED.to_string(),
        };
        let twin = created.replace("a1b2c3d4e5f6", "f6e5d4c3b2a1");
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        std::fs::write(store.path(), format!("{created}\n{twin}\n")).expect("write");
        store.pause("a1b2c3d4e5f6", now()).await.expect("pause");
        let new = NewPlan {
            title: "t".to_string(),
            instruction: "i".to_string(),
            rule: Rule::Hourly,
            origin_thread: link,
            ..daily("t", "09:00")
        };
        let same = store.add(new, now()).await.expect("add");
        assert_eq!(same.id, "f6e5d4c3b2a1");
        assert_eq!(lines(&store), 3);
    }
}

// See #13284: only an active plan answers a repeated create.
#[tokio::test]
async fn only_an_active_plan_answers_a_repeat() {
    let due = utc("2027-01-02T09:00:00Z");
    let once = || NewPlan {
        rule: Rule::Once {
            at: local(2027, 1, 2, 9, 0),
        },
        ..daily("brief", "09:00")
    };
    let poster = FakePoster::default();

    // A recurring plan that has fired is still active, so it answers.
    let (_dir, recurring) = store();
    let first = recurring.add(daily("brief", "09:00"), now()).await;
    let first = first.expect("add");
    let slot = utc("2027-01-01T09:00:00Z");
    tick_store(&recurring, &poster, slot).await.expect("tick");
    let again = recurring.add(daily("brief", "09:00"), slot).await;
    assert_eq!(again.expect("fired").id, first.id);
    recurring.pause(&first.id, slot).await.expect("pause");
    let again = recurring.add(daily("brief", "09:00"), slot).await;
    assert_paused_refusal(again, &first.id);
    recurring.delete(&first.id, slot).await.expect("delete");
    let again = recurring.add(daily("brief", "09:00"), slot).await;
    assert_ne!(again.expect("deleted").id, first.id);

    // A `once` that has fired is complete and does not answer. `now()` is
    // before the slot only to get past the past-time refusal.
    let (_dir, done) = store();
    let first = done.add(once(), now()).await.expect("add");
    tick_store(&done, &poster, due).await.expect("tick");
    let again = done.add(once(), now()).await.expect("complete");
    assert_ne!(again.id, first.id);

    // Nor does a missed one.
    let (_dir, late) = store();
    let first = late.add(once(), now()).await.expect("add");
    late.pause(&first.id, now()).await.expect("pause");
    let resumed = late.resume(&first.id, utc("2027-01-05T00:00:00Z")).await;
    assert_eq!(resumed.expect("resume").state, PlanState::Missed);
    let again = late.add(once(), now()).await.expect("missed");
    assert_ne!(again.id, first.id);
}

// See #13284: duplicates an older build stored load and stay as they are.
#[tokio::test]
async fn stored_duplicates_load_and_are_left_alone() {
    let (_dir, store) = store();
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    let twin = OLD_CREATED.replace("a1b2c3d4e5f6", "f6e5d4c3b2a1");
    let text = format!("{OLD_CREATED}\n{twin}\n");
    std::fs::write(store.path(), &text).expect("write");
    let new = NewPlan {
        title: "t".to_string(),
        instruction: "i".to_string(),
        rule: Rule::Hourly,
        ..daily("t", "09:00")
    };
    let same = store.add(new, now()).await.expect("add");
    assert_eq!(same.id, "a1b2c3d4e5f6");
    assert_eq!(store.fold().await.expect("fold").live().count(), 2);
    assert_eq!(std::fs::read_to_string(store.path()).expect("read"), text);
}

// See #13284: an unreadable store reports no plan, not even a matching one.
#[tokio::test]
async fn an_add_to_an_unreadable_store_is_an_error() {
    let (_dir, store) = store();
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    let text = format!("{OLD_CREATED}\nnot json\n{OLD_CREATED}\n");
    std::fs::write(store.path(), &text).expect("write");
    let result = store.add(daily("brief", "09:00"), now()).await;
    assert!(matches!(result, Err(PlanError::Store(_))), "{result:?}");
    assert_eq!(std::fs::read_to_string(store.path()).expect("read"), text);
}

// See #13284: while another writer holds the lock, a repeat gets no answer;
// once it is free, the answer is the first plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_waits_for_a_locked_store() {
    let (_dir, store) = store();
    let first = store.add(daily("brief", "09:00"), now()).await.expect("1");
    let held = LockedJsonl::<PlanRecord>::open(store.path())
        .await
        .expect("lock");
    let mine = store.clone();
    let repeat = tokio::spawn(async move { mine.add(daily("brief", "09:00"), now()).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!repeat.is_finished(), "no answer while the store is locked");
    drop(held);
    let second = repeat.await.expect("join").expect("add");
    assert_eq!(second.id, first.id);
    assert_eq!(lines(&store), 1);
}

// See #13284: a deleted plan is not live, so the same add makes a new one.
#[tokio::test]
async fn a_linked_add_after_delete_makes_a_new_plan() {
    let (_dir, store) = store();
    let first = store.add(linked("brief"), now()).await.expect("add 1");
    store.delete(&first.id, now()).await.expect("delete");
    let second = store.add(linked("brief"), now()).await.expect("add 2");
    assert_ne!(second.id, first.id);
    assert_eq!(second.state, PlanState::Active);
    assert_eq!(store.fold().await.expect("fold").live().count(), 1);
}
