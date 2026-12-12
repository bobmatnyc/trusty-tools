//! The access rule: cross-user refusal, private by default, and no access
//! through assignment (#13437 criteria 1 and 4).
//! Test: this file IS the test.

use super::{ASSISTANT, lines, list, now, p, store, task};
use crate::tasks::TaskError;
use crate::tasks::principal::Principal;
use crate::tasks::record::{ShareLevel, TaskRecord};
use crate::tasks::store::{NewTask, TaskStore};

/// The names of the lists `who` can see.
fn names(store: &TaskStore, who: &str) -> Vec<String> {
    store
        .fold()
        .expect("fold")
        .visible_lists(&p(who))
        .into_iter()
        .map(|l| l.name.clone())
        .collect()
}

/// Add `title` to `list` as `by`, returning the error.
async fn add_err(store: &TaskStore, by: &str, list: &str, title: &str) -> TaskError {
    let new = NewTask {
        list: list.to_string(),
        title: title.to_string(),
        ..NewTask::default()
    };
    store
        .add_task(&p(by), new, now())
        .await
        .expect_err("refused")
}

#[test]
fn a_principal_parses_only_its_two_forms() {
    assert_eq!(p("user:alice"), Principal::User("alice".to_string()));
    assert_eq!(
        p("assistant:izzie"),
        Principal::Assistant("izzie".to_string())
    );
    assert_eq!(Principal::owner().to_string(), "user:owner");
    for bad in ["alice", "group:x", "user:", "user:a b", "user:a/b", ":x"] {
        assert!(Principal::parse(bad).is_err(), "{bad}");
    }
    let json = serde_json::to_string(&p("user:alice")).expect("json");
    assert_eq!(json, r#""user:alice""#);
    assert!(serde_json::from_str::<Principal>(r#""root""#).is_err());
}

#[tokio::test]
async fn lists_for_two_users_and_an_assistant_survive_reopen() {
    let (_dir, store) = store();
    list(&store, "user:alice", "Home", None).await;
    list(&store, "user:bob", "Garage", None).await;
    list(&store, "assistant:izzie", "Ops", None).await;
    task(&store, "user:alice", "Home", "Fix the tap").await;

    let reopened = TaskStore::at(store.path(), ASSISTANT);
    assert_eq!(names(&reopened, "user:alice"), ["Home"]);
    assert_eq!(names(&reopened, "user:bob"), ["Garage"]);
    assert_eq!(names(&reopened, "assistant:izzie"), ["Ops"]);
    assert!(names(&reopened, "user:owner").is_empty());
    let fold = reopened.fold().expect("fold");
    let home = fold
        .resolve_list(&p("user:alice"), "home")
        .expect("any case");
    assert_eq!(fold.tasks_in(&home.id).len(), 1);
    assert_eq!(home.owner, p("user:alice"));
    assert_eq!(home.creator, p("user:alice"));
}

#[tokio::test]
async fn a_forbidden_list_reads_like_a_missing_one() {
    let (_dir, store) = store();
    let garage = list(&store, "user:bob", "Garage", None).await;
    let t = task(&store, "user:bob", "Garage", "Oil change").await;
    let (_empty_dir, empty) = super::store();
    let alice = p("user:alice");

    let forbidden = store.fold().expect("fold");
    let missing = empty.fold().expect("fold");
    for given in ["Garage", garage.id.as_str()] {
        let a = forbidden
            .resolve_list(&alice, given)
            .expect_err("forbidden");
        let b = missing.resolve_list(&alice, given).expect_err("missing");
        assert_eq!(a.to_string(), b.to_string());
        assert!(matches!(a, TaskError::NoSuchList(_)), "{a}");
    }
    let a = forbidden
        .readable_task(&alice, &t.id)
        .expect_err("forbidden");
    let b = missing.readable_task(&alice, &t.id).expect_err("missing");
    assert_eq!(a.to_string(), b.to_string());

    // Writes refuse the same way and write nothing.
    let count = lines(&store).len();
    let write = add_err(&store, "user:alice", "Garage", "steal").await;
    assert_eq!(
        write.to_string(),
        TaskError::NoSuchList("Garage".to_string()).to_string()
    );
    let edit = store
        .assign(&alice, &t.id, Some(alice.clone()), now())
        .await
        .expect_err("forbidden edit");
    assert_eq!(edit.to_string(), b.to_string());
    let share = store
        .share(&alice, "Garage", alice.clone(), ShareLevel::Edit, now())
        .await
        .expect_err("forbidden share");
    assert_eq!(
        share.to_string(),
        TaskError::NoSuchList("Garage".to_string()).to_string()
    );
    assert_eq!(lines(&store).len(), count);
}

#[tokio::test]
async fn a_target_reads_but_cannot_edit_without_a_share() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Team", Some("user:alice")).await;
    let t = task(&store, "user:owner", "Team", "Book the room").await;
    assert_eq!(names(&store, "user:alice"), ["Team"]);
    let fold = store.fold().expect("fold");
    fold.readable_task(&p("user:alice"), &t.id)
        .expect("target reads");

    let err = add_err(&store, "user:alice", "Team", "more").await;
    assert!(matches!(err, TaskError::ReadOnly(_)), "{err}");

    store
        .share(
            &p("user:owner"),
            "Team",
            p("user:alice"),
            ShareLevel::Edit,
            now(),
        )
        .await
        .expect("share");
    task(&store, "user:alice", "Team", "Order lunch").await;
}

#[tokio::test]
async fn a_share_grants_exactly_that_principal() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let owner = p("user:owner");
    assert!(names(&store, "user:alice").is_empty(), "private by default");

    store
        .share(&owner, "Work", p("user:alice"), ShareLevel::Read, now())
        .await
        .expect("share read");
    store
        .share(&owner, "Work", p("user:carol"), ShareLevel::Edit, now())
        .await
        .expect("share edit");
    assert_eq!(names(&store, "user:alice"), ["Work"]);
    assert_eq!(names(&store, "user:carol"), ["Work"]);
    assert!(names(&store, "user:bob").is_empty());
    assert!(names(&store, "assistant:izzie").is_empty());

    let err = add_err(&store, "user:alice", "Work", "x").await;
    assert!(matches!(err, TaskError::ReadOnly(_)), "{err}");
    task(&store, "user:carol", "Work", "y").await;
    let err = add_err(&store, "user:bob", "Work", "z").await;
    assert!(matches!(err, TaskError::NoSuchList(_)), "{err}");

    // A share holder cannot pass the list on.
    let err = store
        .share(
            &p("user:carol"),
            "Work",
            p("user:bob"),
            ShareLevel::Read,
            now(),
        )
        .await
        .expect_err("not the owner");
    assert!(matches!(err, TaskError::NotOwner(_)), "{err}");
}

#[tokio::test]
async fn an_assistant_list_is_private_until_shared() {
    let (_dir, store) = store();
    list(&store, "assistant:izzie", "Ops", Some("user:owner")).await;
    task(&store, "assistant:izzie", "Ops", "Re-run the backup").await;
    assert!(
        names(&store, "user:owner").is_empty(),
        "the target does not read it"
    );

    store
        .share(
            &p("assistant:izzie"),
            "Ops",
            p("user:owner"),
            ShareLevel::Read,
            now(),
        )
        .await
        .expect("share");
    assert_eq!(names(&store, "user:owner"), ["Ops"]);
}

#[tokio::test]
async fn unshare_removes_access() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let owner = p("user:owner");
    store
        .share(&owner, "Work", p("user:alice"), ShareLevel::Edit, now())
        .await
        .expect("share");
    assert_eq!(names(&store, "user:alice"), ["Work"]);
    store
        .unshare(&owner, "Work", p("user:alice"), now())
        .await
        .expect("unshare");
    assert!(names(&store, "user:alice").is_empty());
    let err = add_err(&store, "user:alice", "Work", "x").await;
    assert!(matches!(err, TaskError::NoSuchList(_)), "{err}");
}

#[tokio::test]
async fn an_archived_list_is_hidden() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Old", None).await;
    store
        .archive_list(&p("user:owner"), "Old", now())
        .await
        .expect("archive");
    assert!(names(&store, "user:owner").is_empty());
    // Its name is free again.
    list(&store, "user:owner", "Old", None).await;
}

#[tokio::test]
async fn assigning_adds_no_read_access() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let new = NewTask {
        list: "Work".to_string(),
        title: "Review the deck".to_string(),
        assignee: Some(p("user:carol")),
        ..NewTask::default()
    };
    let t = store
        .add_task(&p("user:owner"), new, now())
        .await
        .expect("add");
    let u = task(&store, "user:owner", "Work", "Second").await;
    store
        .assign(&p("user:owner"), &u.id, Some(p("assistant:izzie")), now())
        .await
        .expect("assign");

    let fold = store.fold().expect("fold");
    assert_eq!(fold.task(&t.id).expect("t").assignee, Some(p("user:carol")));
    for who in ["user:carol", "assistant:izzie"] {
        assert!(names(&store, who).is_empty(), "{who}");
        assert!(fold.readable_task(&p(who), &t.id).is_err(), "{who}");
        assert!(fold.readable_task(&p(who), &u.id).is_err(), "{who}");
    }
}

/// The source of every production file in `src/tasks/`.
const SOURCES: &[(&str, &str)] = &[
    ("mod.rs", include_str!("../mod.rs")),
    ("principal.rs", include_str!("../principal.rs")),
    ("record.rs", include_str!("../record.rs")),
    ("fold.rs", include_str!("../fold.rs")),
    ("store.rs", include_str!("../store.rs")),
    ("cli.rs", include_str!("../cli.rs")),
    ("ask_tool.rs", include_str!("../ask_tool.rs")),
];

/// Paths that would let a task change schedule, hand off, send or sync.
const FORBIDDEN: &[&str] = &[
    "crate::plan",
    "crate::runner",
    "crate::bus",
    "crate::channels",
    "crate::lifecycle",
    "crate::ask::propose_handoff",
    "crate::ask::tasks",
    "crate::ask::calendar",
    "crate::ask::mail",
    "trusty_gworkspace",
    "trusty_channels",
];

#[tokio::test]
async fn assignment_appends_one_record_and_calls_nothing() {
    let (_dir, store) = store();
    list(&store, "user:owner", "Work", None).await;
    let t = task(&store, "user:owner", "Work", "Review").await;
    let before = lines(&store);
    store
        .assign(&p("user:owner"), &t.id, Some(p("user:carol")), now())
        .await
        .expect("assign");
    let after = lines(&store);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after[..before.len()], before[..]);
    let last: TaskRecord = serde_json::from_str(&after[before.len()]).expect("record");
    assert!(matches!(last, TaskRecord::TaskAssigned { .. }), "{last:?}");

    // The module reaches no scheduler, handoff, sender or connector: its only
    // `crate::handoff` use is the shared JSONL file format and its error.
    for (file, source) in SOURCES {
        for line in source.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for path in FORBIDDEN {
                assert!(!line.contains(path), "{file}: {line}");
            }
            if line.contains("crate::handoff") {
                assert!(
                    line.contains("crate::handoff::ledger")
                        || line.contains("crate::handoff::HandoffError"),
                    "{file}: {line}"
                );
            }
        }
    }
}
