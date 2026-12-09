//! The durable queue over the real `trusty-events` binary (#13151): a message
//! survives a SIGKILL and a restart, and leaves only on its ack.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{BOUND, spawn, start};
use serde_json::{Value, json};
use trusty_common::uds::{FramedStream, send_framed_request, send_framed_stream_request};

const RECIPIENT: &str = "assistant:it";

async fn call(socket: &Path, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let response: Value = send_framed_request(socket, &request, BOUND)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"));
    assert!(response.get("error").is_none(), "{method}: {response}");
    response["result"].clone()
}

async fn stream(socket: &Path) -> FramedStream<Value> {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "events.queue.stream", "stream": true,
        "params": {"recipient": RECIPIENT},
    });
    send_framed_stream_request(socket, &request, Duration::from_secs(600))
        .await
        .expect("open events.queue.stream")
}

async fn next_id(stream: &mut FramedStream<Value>) -> String {
    let item = tokio::time::timeout(BOUND, stream.next_frame())
        .await
        .expect("a frame within the bound")
        .expect("the stream stays open")
        .expect("an item, not an error");
    item["message_id"]
        .as_str()
        .expect("a message id")
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_message_survives_a_restart_until_its_ack() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut first = start(tmp.path(), &[]).await;
    let reply = call(
        &first.socket,
        "events.queue.publish",
        json!({"recipient": RECIPIENT, "message_id": "slot-1", "payload": {"prompt": "p"}}),
    )
    .await;
    assert_eq!(
        (&reply["status"], &reply["duplicate"]),
        (&json!("queued"), &json!(false))
    );
    first.kill(); // no shutdown path runs
    drop(first);

    let mut second = start(tmp.path(), &[]).await;
    let mut reader = stream(&second.socket).await;
    assert_eq!(next_id(&mut reader).await, "slot-1");
    let acked = call(
        &second.socket,
        "events.queue.ack",
        json!({"recipient": RECIPIENT, "message_id": "slot-1"}),
    )
    .await;
    assert_eq!(acked["status"], "delivered");
    drop(reader);
    let status = second.terminate().await;
    assert!(status.success(), "SIGTERM is a clean exit, got {status}");
    drop(second);

    let third = start(tmp.path(), &[]).await;
    let duplicate = call(
        &third.socket,
        "events.queue.publish",
        json!({"recipient": RECIPIENT, "message_id": "slot-1", "payload": {"prompt":"p"}}),
    )
    .await;
    assert_eq!(
        (&duplicate["status"], &duplicate["duplicate"]),
        (&json!("delivered"), &json!(true)),
        "the ack survived the restart"
    );
    let mode = |p: &Path| {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(p).expect("stat").permissions().mode() & 0o777
    };
    let queue_dir = tmp.path().join("queue");
    assert_eq!(mode(&queue_dir), 0o700);
    assert_eq!(mode(&queue_dir.join("queue.redb")), 0o600);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unopenable_queue_directory_exits_non_zero() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("queue"), b"not a directory").expect("occupy queue dir");
    let mut daemon = spawn(tmp.path(), "daemon", &[]);
    let status = daemon.wait_exit(BOUND).await.unwrap_or_else(|| {
        panic!(
            "the daemon ran on without its queue: {}",
            daemon.stderr_text()
        )
    });
    assert!(
        !status.success(),
        "a failed queue open is a failure exit, got {status}"
    );
    assert!(
        daemon
            .stderr_text()
            .contains("open the trusty-events queue"),
        "{}",
        daemon.stderr_text()
    );
}
