//! Attached files over a real daemon socket (#14330).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::{Value, json};

use super::{factory, own_uid, raw_ask, serve, short_dir};
use crate::ask::daemon::instance_socket_in;
use crate::ask::tests::attachments_input_tests::{SESSION, upload};
use crate::ask::tests::{Scripted, empty_servers, instance, text};

const FILE: &str = "att_0000000000000000-notes.txt";

/// Send `requests` one after another to one daemon whose home holds [`FILE`];
/// the replies and the model's requests.
async fn asked(requests: &[Value]) -> (Vec<Value>, Vec<trusty_code::llm::ChatRequest>) {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    assert_eq!(upload(&home, "notes.txt", b"CODE-9").as_str(), FILE);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(
        requests.iter().map(|_| text("Read.")).collect(),
    ));
    let engines = factory(&home, &llm, empty_servers(&tmp));
    let running = serve(&socket, engines, own_uid(), None).await;
    let mut replies = Vec::new();
    for request in requests {
        replies.push(raw_ask(&socket, &format!("{request}\n")).await);
    }
    running.finish().await;
    (replies, llm.requests())
}

#[tokio::test]
async fn a_request_with_files_reaches_the_model_at_protocol_7() {
    let request = json!({
        "protocol": 7, "question": "Read it", "files_session": SESSION,
        "thread_key": SESSION, "origin": "chat", "attachments": [FILE],
    });
    let (replies, sent) = asked(&[request]).await;
    assert_eq!(replies[0]["protocol"], 7, "{}", replies[0]);
    assert_eq!(replies[0]["answer"], "Read.", "{}", replies[0]);
    let last = sent[0].messages.last().and_then(|m| m.content.clone());
    assert!(last.is_some_and(|c| c.contains("CODE-9")));
}

/// Every request that names files but cannot carry them is refused, and the
/// model is not asked. The names case covers a path outside the uploads.
#[tokio::test]
async fn files_need_their_protocol_a_session_and_a_plain_ask() {
    let good = json!({
        "protocol": 7, "question": "Read it", "files_session": SESSION, "attachments": [FILE],
    });
    let with = |key: &str, value: Value| {
        let mut request = good.clone();
        request[key] = value;
        request
    };
    let mut no_session = good.clone();
    no_session.as_object_mut().unwrap().remove("files_session");
    let cases = [
        with("protocol", json!(5)),
        with("protocol", json!(4)),
        no_session,
        with("kind", json!("digest")),
        with("thread", json!({ "origin": "owner", "key": "k" })),
        with("attachments", json!(["../../instructions.md"])),
        with("attachments", json!(["/etc/hosts"])),
    ];
    let (replies, sent) = asked(&cases).await;
    for (reply, case) in replies.iter().zip(&cases) {
        assert_eq!(reply["kind"], "bad_request", "{case}: {reply}");
    }
    assert!(sent.is_empty());
}

/// A file the engine refuses is named with its own kind and no path.
#[tokio::test]
async fn a_refused_file_is_reported_as_an_attachment_error() {
    let request = json!({
        "protocol": 7, "question": "Read it", "files_session": "thr_00000000000000bb",
        "attachments": [FILE],
    });
    let (replies, sent) = asked(&[request]).await;
    assert_eq!(replies[0]["kind"], "attachment", "{}", replies[0]);
    assert!(!replies[0]["message"].as_str().unwrap().contains('/'));
    assert!(sent.is_empty());
}

/// A request without files has no `attachments` key.
#[test]
fn a_request_without_files_keeps_its_bytes() {
    let line = r#"{"protocol":1,"question":"hi"}"#;
    let request: super::AskRequest = serde_json::from_str(line).unwrap();
    assert!(request.attachments.is_empty());
    assert_eq!(serde_json::to_string(&request).unwrap(), line);
}

/// #14811: the console sends a spoken ask with files at 9, the highest floor,
/// so files are carried there; at 8 they are still refused.
#[tokio::test]
async fn spoken_files_are_accepted_at_protocol_9_and_still_refused_at_8() {
    let spoken = json!({
        "protocol": 9, "question": "Read it", "files_session": SESSION,
        "thread_key": SESSION, "origin": "chat", "owner_channel": true,
        "spoken": true, "attachments": [FILE],
    });
    let mut at_8 = spoken.clone();
    at_8["protocol"] = json!(8);
    let (replies, sent) = asked(&[spoken, at_8]).await;
    assert_eq!(replies[0]["protocol"], 9, "{}", replies[0]);
    assert_eq!(replies[0]["answer"], "Read.", "{}", replies[0]);
    assert_eq!(replies[1]["kind"], "bad_request", "{}", replies[1]);
    assert_eq!(sent.len(), 1, "only the protocol 9 ask reached the model");
    let last = sent[0].messages.last().and_then(|m| m.content.clone());
    assert!(last.is_some_and(|c| c.contains("CODE-9")));
}
