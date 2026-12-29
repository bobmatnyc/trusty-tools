//! The record of messages to the Architect and the listing over it, against a
//! fake client and made-up files (#14492). No test reaches a real Architect.
//! Test: this file IS the test.

use std::sync::Arc;

use serde_json::Value;

use super::super::architect_folder::{ARCHIVE_FILE, REPLIES_FILE};
use super::super::architect_requests::{
    ArchitectPort, Draft, Outcome, REQUESTS_FILE, RequestRecord, listing, requests_path, send_once,
};
use super::super::{CallError, ledger};
use super::architect_folder_tests::MadeUp;
use super::{FakeArchitect, home};
use crate::assistants::{AssistantHome, AssistantInstanceId};

const CHAT: &str = "ta-ask:izzie:thr_0123456789abcdef";

fn port(fake: &Arc<FakeArchitect>, made: &MadeUp) -> ArchitectPort {
    ArchitectPort {
        client: fake.clone(),
        folder: Ok(made.folder()),
    }
}

fn draft(key: &str, task: Option<&str>) -> Draft {
    Draft {
        key: key.to_string(),
        thread: CHAT.to_string(),
        task: task.map(str::to_string),
        text: format!("Task: {}\n{key}", task.unwrap_or("new")),
    }
}

/// Send `key` and give its id.
async fn sent(home: &AssistantHome, port: &ArchitectPort, key: &str, task: Option<&str>) -> String {
    let (request, fresh) = send_once(home, port, draft(key, task), || true)
        .await
        .expect("send");
    assert!(fresh);
    request.id().expect("an id").to_string()
}

fn list(home: &AssistantHome, port: &ArchitectPort, thread: &str) -> Value {
    listing(home, &port.folder, thread, None).expect("listing")
}

/// The row of request `id`.
fn row<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["requests"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {list}"))
}

/// A second call with the same key returns the first one and sends nothing,
/// also with another text; another key sends.
#[tokio::test]
async fn one_turn_sends_one_message() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    assert_eq!(sent(&home, &port, "k1", None).await, "arch-1");
    let mut other = draft("k1", None);
    other.text = "Task: new\nanother text".to_string();
    let (again, fresh) = send_once(&home, &port, other, || true).await.unwrap();
    assert!(!fresh);
    assert_eq!(again.id(), Some("arch-1"));
    assert_eq!(again.text, "Task: new\nk1");
    assert_eq!(
        fake.seen(),
        [("izzie".to_string(), "Task: new\nk1".to_string())]
    );
    assert_eq!(sent(&home, &port, "k2", None).await, "arch-2");
}

/// `NotSent` queued nothing, so a retry sends; an unknown end never does.
#[tokio::test]
async fn a_message_that_did_not_go_can_be_tried_again() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    fake.fail_next(CallError::NotSent("no bridge".into()));
    let (first, _) = send_once(&home, &port, draft("k1", None), || true)
        .await
        .unwrap();
    assert!(matches!(first.outcome, Outcome::NotSent { ref reason } if reason == "no bridge"));
    sent(&home, &port, "k1", None).await;

    fake.fail_next(CallError::Unknown("no answer".into()));
    let (lost, _) = send_once(&home, &port, draft("k2", None), || true)
        .await
        .unwrap();
    assert!(matches!(lost.outcome, Outcome::Unknown { .. }));
    let (again, fresh) = send_once(&home, &port, draft("k2", None), || true)
        .await
        .unwrap();
    assert!(!fresh && again.id().is_none());
    assert_eq!(fake.seen().len(), 3);
}

/// The process died between the intent and the end of the send.
#[tokio::test]
async fn a_crash_during_the_send_never_sends_again() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    let path = requests_path(&home);
    let mut log = ledger::LockedJsonl::<RequestRecord>::open(&path)
        .await
        .unwrap();
    log.append(RequestRecord::Intent {
        v: 1,
        at: ledger::now(),
        key: "k1".into(),
        thread: CHAT.into(),
        task: None,
        text: "Task: new\nk1".into(),
    })
    .unwrap();
    drop(log);
    let (request, fresh) = send_once(&home, &port, draft("k1", None), || true)
        .await
        .unwrap();
    assert!(!fresh);
    assert!(matches!(request.outcome, Outcome::Unknown { .. }));
    assert!(fake.seen().is_empty(), "sent after a crash");
    let shown = list(&home, &port, CHAT);
    assert_eq!(shown["requests"][0]["state"], "may have been sent");
}

/// The record comes before the send: with no usable record, a turn that has
/// ended, or no Architect named, the client is never called.
#[tokio::test]
async fn with_no_record_nothing_is_sent() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let mut port = port(&fake, &made);
    assert!(
        send_once(&home, &port, draft("k1", None), || false)
            .await
            .is_err()
    );
    port.folder = Err("no folder".into());
    let (request, _) = send_once(&home, &port, draft("k1", None), || true)
        .await
        .unwrap();
    assert!(matches!(request.outcome, Outcome::NotSent { ref reason } if reason == "no folder"));
    std::fs::write(requests_path(&home), "not json\n").unwrap();
    port.folder = Ok(made.folder());
    let bad = send_once(&home, &port, draft("k2", None), || true)
        .await
        .unwrap_err();
    assert!(!bad.contains('/'), "a path: {bad}");
    assert!(fake.seen().is_empty());
}

/// Every state, computed from the files at the time of the read.
#[tokio::test]
async fn the_listing_gives_every_state() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    let waiting = sent(&home, &port, "k1", None).await;
    let answered = sent(&home, &port, "k2", None).await;
    let by_id = sent(&home, &port, "k3", Some("ar-x03@1227")).await;
    let by_answer = sent(&home, &port, "k4", None).await;
    let by_both = sent(&home, &port, "k6", Some("ar-x06")).await;
    fake.fail_next(CallError::NotSent("no bridge".into()));
    send_once(&home, &port, draft("k5", None), || true)
        .await
        .unwrap();
    made.set_live(&[("ar-x05", "open")]);
    made.reply(&answered, "t1", "Taken, as ar-x05.");
    made.reply(&by_answer, "t2", "It waits for ar-x04.");
    made.reply(&by_both, "t3", "It waits for ar-x04.");
    let shown = list(&home, &port, CHAT);
    for (id, state) in [
        (&waiting, "waiting"),
        (&answered, "answered"),
        (&by_id, "waiting"),
        (&by_answer, "answered"),
    ] {
        assert_eq!(row(&shown, id)["state"], state, "{id}");
    }
    assert_eq!(shown["requests"][0]["state"], "not sent");
    assert_eq!(shown["requests"][0]["reason"], "no bridge");
    assert_eq!(shown["total"], 6);
    assert_eq!(shown["could_not_read"], serde_json::json!([]));

    let close = (chrono::Utc::now() + chrono::Duration::minutes(2)).format("%Y-%m-%dT%H:%MZ");
    made.close("ar-x03", &close.to_string());
    made.close("ar-x04", &close.to_string());
    let shown = list(&home, &port, CHAT);
    assert_eq!(row(&shown, &by_id)["state"], "closed");
    for id in [&answered, &by_answer, &by_both] {
        let state = &row(&shown, id)["state"];
        assert_eq!(state, "answered", "{id}: an answer names another task");
    }
    assert_eq!(row(&shown, &by_answer)["task"], "new");
}

/// A file that is missing or bad is named, and no state is guessed from it.
#[tokio::test]
async fn what_cannot_be_read_is_said() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let mut port = port(&fake, &made);
    let none = list(&home, &port, CHAT);
    assert!(none["no_record"].as_str().unwrap().contains(REQUESTS_FILE));

    let id = sent(&home, &port, "k1", None).await;
    std::fs::remove_file(made.replies()).unwrap();
    std::fs::remove_file(made.tasks_dir().join(ARCHIVE_FILE)).unwrap();
    let shown = list(&home, &port, CHAT);
    assert_eq!(row(&shown, &id)["state"], "not known");
    let named = shown["could_not_read"].to_string();
    assert!(
        named.contains(REPLIES_FILE) && named.contains(ARCHIVE_FILE),
        "{named}"
    );
    assert!(row(&shown, &id)["task_state"].is_string());

    port.folder = Err("no folder".into());
    let shown = list(&home, &port, CHAT);
    assert_eq!(row(&shown, &id)["state"], "not known");
    assert_eq!(shown["could_not_read"], serde_json::json!(["no folder"]));

    std::fs::write(requests_path(&home), "not json\n").unwrap();
    let bad = listing(&home, &port.folder, CHAT, None).unwrap_err();
    assert!(bad.contains("could not be read"), "{bad}");
}

/// Two homes, one Architect: each one lists what it sent itself.
#[tokio::test]
async fn a_home_sees_only_its_own_requests() {
    let (root, home) = home();
    let id = AssistantInstanceId::new("finch").unwrap();
    let other = AssistantHome::under(root.path(), id);
    std::fs::create_dir_all(other.path()).unwrap();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    let mine = sent(&home, &port, "k1", None).await;
    let theirs = sent(&other, &port, "k1", None).await;
    made.reply(&mine, "t1", "for izzie");
    made.reply(&theirs, "t2", "for finch");
    let shown = list(&home, &port, CHAT).to_string();
    assert!(
        shown.contains("for izzie") && !shown.contains("for finch"),
        "{shown}"
    );
    let asked = listing(&home, &port.folder, CHAT, Some(&theirs)).unwrap();
    assert_eq!(asked["requests"], serde_json::json!([]));
    assert!(asked["not_found"].is_string());
}

/// The chat of the request is gone: from any other chat the listing still
/// gives the answer, and says that it is there.
#[tokio::test]
async fn an_answer_of_a_deleted_chat_is_in_the_listing() {
    let (_root, home) = home();
    let (fake, made) = (Arc::new(FakeArchitect::default()), MadeUp::new());
    let port = port(&fake, &made);
    let id = sent(&home, &port, "k1", None).await;
    made.reply(&id, "t1", "early");
    made.reply(&id, "t2", &"é".repeat(1200));
    let shown = list(&home, &port, "ta-ask:izzie:thr_ffffffffffffffff");
    let row = row(&shown, &id);
    assert_eq!(
        (&row["chat"], &row["state"]),
        (&"another chat".into(), &"answered".into())
    );
    assert_eq!(row["answer_count"], 2);
    let text = row["answers"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("ééé") && text.contains("[cut;"), "{text}");
    assert!(
        shown["note"]
            .as_str()
            .unwrap()
            .contains("deleted or archived")
    );
    let full = listing(&home, &port.folder, CHAT, Some(&id)).unwrap();
    assert_eq!(full["requests"][0]["answers"][0]["text"], "early");
    assert_eq!(full["requests"][0]["answers"][1]["text"], "é".repeat(1200));
}
