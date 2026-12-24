//! The task store: persistence, torn and corrupt lines, concurrency and
//! idempotent retries (#13437 persistence criteria).
//! Test: this file IS the test.

use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;

use super::{ASSISTANT, lines, list, now, p, store, task};
use crate::handoff::HandoffError;
use crate::tasks::TaskError;
use crate::tasks::record::{TaskRecord, TaskStatus};
use crate::tasks::store::{NewTask, TaskEdit, TaskStore};

/// Append `text` to the store file as raw bytes.
fn append_raw(store: &TaskStore, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(store.path())
        .expect("open store");
    file.write_all(text.as_bytes()).expect("append");
}

/// A task for `list` titled `title` with idempotency key `idem`.
fn keyed(list: &str, title: &str, idem: &str) -> NewTask {
    NewTask {
        list: list.to_string(),
        title: title.to_string(),
        idem: Some(idem.to_string()),
        ..NewTask::default()
    }
}

#[tokio::test]
async fn a_new_store_instance_reads_the_same_fold() {
    let (_dir, store) = store();
    let work = list(&store, "user:owner", "Work", Some("user:alice")).await;
    let a = task(&store, "user:owner", "Work", "Draft the Q1 note").await;
    task(&store, "user:owner", "Work", "Call the bank").await;
    store
        .set_state(&p("user:owner"), &a.id, TaskStatus::Done, now())
        .await
        .expect("done");
    let first = store.fold().expect("fold");

    let reopened = TaskStore::at(store.path(), ASSISTANT)
        .fold()
        .expect("refold");
    assert_eq!(reopened, first);
    let got = reopened.task(&a.id).expect("task");
    assert_eq!(got.state, TaskStatus::Done);
    assert_eq!(got.acting_assistant, ASSISTANT);
    assert_eq!(got.creator, p("user:owner"));
    assert_eq!(got.id.len(), 12);
    assert!(got.id.bytes().all(|b| b.is_ascii_hexdigit()), "{}", got.id);
    assert_eq!(reopened.tasks_in(&work.id).len(), 2);
    assert_eq!(work.acting_assistant, ASSISTANT);
    assert_eq!(work.target, Some(p("user:alice")));
    for line in lines(&store) {
        let record: TaskRecord = serde_json::from_str(&line).expect("record");
        assert!(line.contains(r#""v":1"#), "{line}");
        assert!(!record.id().is_empty());
    }
}

#[tokio::test]
async fn a_torn_last_line_keeps_earlier_tasks() {
    let (dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    task(&store, "user:owner", "Work", "one").await;
    task(&store, "user:owner", "Work", "two").await;
    append_raw(&store, r#"{"kind":"task_created","v":1,"id":"ab"#);

    // An unlocked read ignores the torn tail and leaves the file alone.
    let fold = store.fold().expect("fold");
    let work = fold
        .resolve_list(&p("user:owner"), "Work")
        .expect("list")
        .clone();
    assert_eq!(fold.tasks_in(&work.id).len(), 2);
    assert_eq!(lines(&store).len(), 4);

    // The next write quarantines the tail and appends after the whole lines.
    task(&store, "user:owner", "Work", "three").await;
    let fold = store.fold().expect("refold");
    assert_eq!(fold.tasks_in(&work.id).len(), 3);
    let quarantined = std::fs::read_dir(dir.path().join("stores"))
        .expect("dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .count();
    assert_eq!(quarantined, 1);
}

#[tokio::test]
async fn a_bad_middle_line_is_an_error() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    append_raw(&store, "not json\n");
    append_valid_line(&store);
    let before = std::fs::read_to_string(store.path()).expect("read");

    let read = store.fold().expect_err("corrupt read");
    assert!(
        matches!(
            read,
            TaskError::Store(HandoffError::CorruptLedger { line: 2, .. })
        ),
        "{read}"
    );
    let write = store
        .add_task(&p("user:owner"), keyed("Work", "after", "k1"), now())
        .await
        .expect_err("corrupt write");
    assert!(!write.is_refusal(), "a store failure exits 1: {write}");
    assert_eq!(
        std::fs::read_to_string(store.path()).expect("reread"),
        before,
        "the file is untouched"
    );
}

/// A valid line after the corrupt one, so the bad line is a middle line.
fn append_valid_line(store: &TaskStore) {
    append_raw(
        store,
        "{\"kind\":\"list_archived\",\"v\":1,\"id\":\"ffffffffffff\",\
         \"at\":\"2026-12-12T15:00:00Z\",\"by\":\"user:owner\"}\n",
    );
}

#[tokio::test]
async fn an_unknown_version_is_an_error() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    append_raw(
        &store,
        "{\"kind\":\"list_archived\",\"v\":2,\"id\":\"aaaaaaaaaaaa\",\
         \"at\":\"2026-12-12T15:00:00Z\",\"by\":\"user:owner\"}\n",
    );
    let err = store.fold().expect_err("v2 refused");
    assert!(
        err.to_string().contains("unknown record version 2"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_adds_keep_lines_whole() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let store = Arc::new(store);
    let mut joins = Vec::new();
    for n in 0..16 {
        let store = Arc::clone(&store);
        joins.push(tokio::spawn(async move {
            let new = NewTask {
                list: "Work".to_string(),
                title: format!("task {n}"),
                ..NewTask::default()
            };
            store.add_task(&p("user:owner"), new, now()).await
        }));
    }
    let mut ids = HashSet::new();
    for join in joins {
        ids.insert(join.await.expect("join").expect("add").id);
    }
    assert_eq!(ids.len(), 16);
    let all = lines(&store);
    assert_eq!(all.len(), 17);
    for line in &all {
        serde_json::from_str::<TaskRecord>(line).expect("whole line");
    }
}

#[tokio::test]
async fn an_idem_retry_adds_no_duplicate() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let owner = p("user:owner");
    let first = store
        .add_task(&owner, keyed("Work", "Call the bank", "turn-7"), now())
        .await
        .expect("first");
    let count = lines(&store).len();
    let again = store
        .add_task(&owner, keyed("Work", "Call the bank", "turn-7"), now())
        .await
        .expect("retry");
    assert_eq!(again.id, first.id);
    assert_eq!(lines(&store).len(), count, "a retry writes nothing");

    let clash = store
        .add_task(&owner, keyed("Work", "Something else", "turn-7"), now())
        .await
        .expect_err("same key, other task");
    assert!(matches!(clash, TaskError::IdemConflict(_)), "{clash}");
    assert_eq!(lines(&store).len(), count);
}

#[tokio::test]
async fn done_reopen_and_cancel_change_the_state() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let t = task(&store, "user:owner", "Work", "one").await;
    let owner = p("user:owner");
    for state in [TaskStatus::Done, TaskStatus::Open, TaskStatus::Cancelled] {
        let got = store
            .set_state(&owner, &t.id, state, now())
            .await
            .expect("state");
        assert_eq!(got.state, state);
    }
    let count = lines(&store).len();
    store
        .set_state(&owner, &t.id, TaskStatus::Cancelled, now())
        .await
        .expect("same state");
    assert_eq!(lines(&store).len(), count, "the same state writes nothing");
    assert_eq!(
        store.fold().expect("fold").task(&t.id).expect("kept").rev,
        4
    );
}

#[tokio::test]
async fn an_edit_bumps_the_revision() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let t = task(&store, "user:owner", "Work", "one").await;
    assert_eq!(t.rev, 1);
    let edit = TaskEdit {
        title: Some("one, revised".to_string()),
        due: Some("2026-12-14".to_string()),
        ..TaskEdit::default()
    };
    let got = store
        .edit_task(&p("user:owner"), &t.id, edit, now())
        .await
        .expect("edit");
    assert_eq!(got.rev, 2);
    assert_eq!(got.title, "one, revised");
    assert_eq!(got.due.as_deref(), Some("2026-12-14"));
    let bad = TaskEdit {
        due: Some("next tuesday".to_string()),
        ..TaskEdit::default()
    };
    let err = store
        .edit_task(&p("user:owner"), &t.id, bad, now())
        .await
        .expect_err("bad due");
    assert!(err.is_refusal(), "{err}");
}
