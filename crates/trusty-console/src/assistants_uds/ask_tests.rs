//! Reply parsing and the default bounds of the ask client (#11748).
//!
//! The socket paths — answer, error, no daemon, stale socket, slow daemon,
//! oversize reply, early EOF — run through the real router in
//! `tests/assistants_ask.rs`.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::ask::{
    ASK_TIMEOUT, Answered, AskFailure, AskLimits, CONNECT_TIMEOUT, MAX_REPLY_BYTES, parse_reply,
};
use super::owner_origin::AskIdentity;
use super::{FILES_PROTOCOL_VERSION, ReplyErrorKind};

fn line(value: &serde_json::Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).expect("json");
    bytes.push(b'\n');
    bytes
}

#[test]
fn an_answer_parses() {
    let reply = line(&json!({"protocol": 1, "daemon_pid": 9, "outcome": "answer", "answer": "hi"}));
    let want = Answered {
        answer: "hi".into(),
        files: vec![],
        drafts: vec![],
    };
    assert_eq!(parse_reply(&reply, 1).expect("answer"), want);
    // #12832 Dc4: a protocol-4 reply carries the files the ask saved.
    let reply = line(&json!({
        "protocol": 4, "daemon_pid": 9, "outcome": "answer", "answer": "hi", "files": ["a.md"]
    }));
    let want = Answered {
        answer: "hi".into(),
        files: vec!["a.md".into()],
        drafts: vec![],
    };
    assert_eq!(
        parse_reply(&reply, FILES_PROTOCOL_VERSION).expect("answer"),
        want
    );
}

#[test]
fn a_daemon_error_is_a_failure() {
    let reply = line(&json!({
        "protocol": 1, "daemon_pid": 9, "outcome": "error", "kind": "bad_request", "message": "m"
    }));
    assert!(matches!(
        parse_reply(&reply, 1),
        Err(AskFailure::Daemon {
            kind: ReplyErrorKind::BadRequest,
            ..
        })
    ));
}

#[test]
fn a_protocol_mismatch_is_a_failure() {
    for value in [
        json!({"protocol": 2, "daemon_pid": 9, "outcome": "answer", "answer": "hi"}),
        json!({"daemon_pid": 9, "outcome": "answer", "answer": "hi"}),
    ] {
        assert!(
            matches!(
                parse_reply(&line(&value), 1),
                Err(AskFailure::ProtocolMismatch { .. })
            ),
            "{value}"
        );
    }
    // #12832 Dc4: a version-1 reply to a version-4 request is a mismatch too.
    let old = line(&json!({"protocol": 1, "daemon_pid": 9, "outcome": "answer", "answer": "hi"}));
    assert!(matches!(
        parse_reply(&old, FILES_PROTOCOL_VERSION),
        Err(AskFailure::ProtocolMismatch { theirs: 1, sent: 4 })
    ));
}

#[test]
fn a_malformed_reply_is_a_failure() {
    for bytes in [
        b"nope\n".to_vec(),
        line(&json!({"protocol": 1, "outcome": "answer"})),
    ] {
        assert!(matches!(
            parse_reply(&bytes, 1),
            Err(AskFailure::BadReply(_))
        ));
    }
}

/// The documented production bounds.
#[test]
fn the_default_limits_are_the_documented_consts() {
    let limits = AskLimits::default();
    assert_eq!(limits.connect_timeout, CONNECT_TIMEOUT);
    assert_eq!(limits.ask_timeout, ASK_TIMEOUT);
    assert_eq!(limits.max_reply_bytes, MAX_REPLY_BYTES);
    assert!(CONNECT_TIMEOUT < ASK_TIMEOUT);
    assert!(
        ASK_TIMEOUT >= Duration::from_secs(60),
        "a model answer takes tens of seconds"
    );
}

/// One ask sent as `identity` with no files session and no kind, to a fake
/// daemon that echoes the request's protocol; the request line it read.
async fn sent_as(identity: AskIdentity) -> Value {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let socket = dir.path().join("ask.sock");
    let listener = UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read)
            .read_line(&mut line)
            .await
            .expect("read");
        let request: Value = serde_json::from_str(&line).expect("request is JSON");
        let reply = json!({"protocol": request["protocol"], "daemon_pid": 9,
                           "outcome": "answer", "answer": "hi"});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .expect("write");
        request
    });
    let answered = super::ask::ask_socket_with_surface(
        &socket,
        "q",
        None,
        None,
        None,
        Vec::new(),
        None,
        Vec::new(),
        identity,
        false,
        AskLimits::default(),
        None,
    )
    .await
    .expect("answered");
    assert_eq!(answered.answer, "hi");
    daemon.await.expect("daemon task")
}

/// #12975: the owner identity alone lifts the request to protocol 5 and
/// adds `owner_channel: true`; a non-owner `chat` ask keeps protocol 1 and
/// sends no `owner_channel` key; the unnamed ask keeps its old bytes.
#[tokio::test]
async fn an_owner_request_is_sent_at_protocol_5() {
    let owner = sent_as(AskIdentity::OWNER_FOR_TESTS).await;
    assert_eq!(
        owner,
        json!({"protocol": 5, "question": "q", "origin": "chat", "owner_channel": true})
    );
    let chat = sent_as(AskIdentity::CHAT).await;
    assert_eq!(
        chat,
        json!({"protocol": 1, "question": "q", "origin": "chat"})
    );
    let unnamed = sent_as(AskIdentity::UNNAMED).await;
    assert_eq!(unnamed, json!({"protocol": 1, "question": "q"}));
}
