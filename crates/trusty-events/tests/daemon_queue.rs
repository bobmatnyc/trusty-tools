//! The durable queue over the real `trusty-events` binary (#13151): a message
//! survives a SIGKILL and a restart, and leaves only on its ack. The daemon's
//! timer sends a `not_before` message on time (#13158).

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

/// A queue database that does not decode stops the daemon with a non-zero
/// exit, and the file is left as found (fail closed, like #10052).
#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_queue_database_exits_non_zero() {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let queue_dir = tmp.path().join("queue");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&queue_dir)
        .expect("create queue dir");
    let database = queue_dir.join("queue.redb");
    std::fs::write(&database, b"not a redb database").expect("write corrupt database");
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let mut daemon = spawn(tmp.path(), "daemon", &[]);
    let status = daemon.wait_exit(BOUND).await.unwrap_or_else(|| {
        panic!(
            "the daemon ran on over a corrupt queue: {}",
            daemon.stderr_text()
        )
    });
    assert!(
        !status.success(),
        "a corrupt queue is a failure exit, got {status}"
    );
    let stderr = daemon.stderr_text();
    assert!(stderr.contains("open the trusty-events queue"), "{stderr}");
    assert_eq!(
        std::fs::read(&database).expect("read"),
        b"not a redb database",
        "the corrupt file is left as found"
    );
}

/// Publish `id` and report whether the daemon confirmed it; a connection
/// error (the daemon was killed) is `false`, never a panic.
async fn try_publish(socket: &Path, id: &str) -> bool {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "events.queue.publish",
        "params": {"recipient": RECIPIENT, "message_id": id, "payload": {"n": id}},
    });
    let response: Result<Value, _> = send_framed_request(socket, &request, BOUND).await;
    matches!(response, Ok(response) if response.get("result").is_some())
}

/// The redb counterpart of the journal's torn-tail test (plan P1a: an
/// interrupted transaction leaves the record and its index consistent). A
/// SIGKILL lands while four publishers commit. After a restart every
/// confirmed message is pending, and the pending index (what a stream sends)
/// holds exactly the stored records: a message the stream did not send is
/// new to the store, and one it sent is a duplicate.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_during_publishes_leaves_records_and_index_consistent() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    const PUBLISHERS: usize = 4;
    const PER_PUBLISHER: usize = 100;
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut first = start(tmp.path(), &[]).await;
    let confirmed = Arc::new(Mutex::new(BTreeSet::new()));
    let mut tasks = Vec::new();
    for p in 0..PUBLISHERS {
        let (socket, confirmed) = (first.socket.clone(), Arc::clone(&confirmed));
        tasks.push(tokio::spawn(async move {
            for n in 0..PER_PUBLISHER {
                let id = format!("p{p}-{n:03}");
                if !try_publish(&socket, &id).await {
                    return;
                }
                confirmed.lock().expect("lock").insert(id);
            }
        }));
    }
    let deadline = tokio::time::Instant::now() + BOUND;
    while confirmed.lock().expect("lock").len() < 40 {
        assert!(tokio::time::Instant::now() < deadline, "publishes stalled");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    first.kill(); // mid-burst; no shutdown path runs
    for task in tasks {
        task.await.expect("publisher task");
    }
    let confirmed = confirmed.lock().expect("lock").clone();
    drop(first);

    let second = start(tmp.path(), &[]).await;
    let mut reader = stream(&second.socket).await;
    let mut streamed = BTreeSet::new();
    while let Ok(Some(Ok(item))) =
        tokio::time::timeout(Duration::from_millis(500), reader.next_frame()).await
    {
        let id = item["message_id"]
            .as_str()
            .expect("a message id")
            .to_string();
        assert!(streamed.insert(id.clone()), "{id} sent twice on one stream");
    }
    drop(reader);
    assert!(
        confirmed.is_subset(&streamed),
        "a confirmed publish was lost: {:?}",
        confirmed.difference(&streamed).collect::<Vec<_>>()
    );
    for p in 0..PUBLISHERS {
        for n in 0..PER_PUBLISHER {
            let id = format!("p{p}-{n:03}");
            let reply = call(
                &second.socket,
                "events.queue.publish",
                json!({"recipient": RECIPIENT, "message_id": id, "payload": {"n": id}}),
            )
            .await;
            assert_eq!(
                reply["duplicate"],
                json!(streamed.contains(&id)),
                "{id}: stored record and pending index disagree"
            );
        }
    }
}

/// #13150 P1b over the real binary: a message with a future `not_before_unix`
/// is held while a due one is sent, and `trusty-events queue list` prints
/// both as pending for the recipient.
#[tokio::test(flavor = "multi_thread")]
async fn queue_list_cli_shows_a_pending_message() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let daemon = start(tmp.path(), &[]).await;
    let later = chrono::Utc::now().timestamp() + 3_600;
    for (id, not_before) in [("slot-later", Some(later)), ("slot-now", None)] {
        let mut params = json!({"recipient": RECIPIENT, "message_id": id, "payload": {}});
        if let Some(at) = not_before {
            params["not_before_unix"] = json!(at);
        }
        call(&daemon.socket, "events.queue.publish", params).await;
    }
    let mut reader = stream(&daemon.socket).await;
    assert_eq!(next_id(&mut reader).await, "slot-now");
    let held = tokio::time::timeout(Duration::from_millis(500), reader.next_frame()).await;
    assert!(held.is_err(), "the scheduled message was sent early");

    let socket = daemon.socket.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_trusty-events"))
            .args(["queue", "list", "--socket"])
            .arg(&socket)
            .output()
    })
    .await
    .expect("join")
    .expect("run queue list");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout} {stderr}");
    assert!(
        stdout.contains(&format!("{RECIPIENT}  pending=2")),
        "{stdout}"
    );
    assert!(stdout.contains("queued slot-later  attempts=0"), "{stdout}");
    assert!(stdout.contains("queued slot-now  attempts=1"), "{stdout}");
}

/// `trusty-events queue list` against a socket nobody serves is a failure
/// exit with the reason on stderr, never an empty listing.
#[test]
fn queue_list_cli_fails_when_the_daemon_is_unreachable() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-events"))
        .args(["queue", "list", "--socket"])
        .arg(tmp.path().join("absent.sock"))
        .output()
        .expect("run queue list");
    assert!(!output.status.success(), "an unreachable daemon must fail");
    assert!(output.stdout.is_empty(), "no listing is printed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ask trusty-events for its queue"),
        "{stderr}"
    );
}

/// How long after its publish a message due 1-2 s later may take to arrive.
const DELIVERY_SLACK: Duration = Duration::from_secs(4);

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn publish_not_before(socket: &Path, id: &str, at: i64) {
    let params = json!({
        "recipient": RECIPIENT, "message_id": id, "payload": {}, "not_before_unix": at,
    });
    let reply = call(socket, "events.queue.publish", params).await;
    assert_eq!(reply["status"], "queued", "{reply}");
}

/// Assert nothing arrives on `reader` before `due_ms` (wall clock), then
/// that `id` arrives within [`DELIVERY_SLACK`] of `published`.
async fn held_then_sent(
    reader: &mut FramedStream<Value>,
    id: &str,
    due_ms: i64,
    published: tokio::time::Instant,
) {
    let early = u64::try_from(due_ms - now_ms() - 100).unwrap_or(0);
    let held = tokio::time::timeout(Duration::from_millis(early), reader.next_frame()).await;
    assert!(held.is_err(), "{id} was sent before its due time");
    let left = DELIVERY_SLACK.saturating_sub(published.elapsed());
    let item = tokio::time::timeout(left, reader.next_frame())
        .await
        .unwrap_or_else(|_| panic!("{id} not sent within {DELIVERY_SLACK:?} of its publish"))
        .expect("the stream stays open")
        .expect("an item, not an error");
    assert_eq!(item["message_id"], id, "{item}");
    assert!(now_ms() >= due_ms, "{id} was sent before its due time");
}

/// #13158 H1: only the daemon's timer wakes a stream when a `not_before`
/// comes due; no publish or ack happens at that moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_not_before_message_is_held_then_sent_on_time() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let daemon = start(tmp.path(), &[]).await;
    let published = tokio::time::Instant::now();
    let at = now_ms() / 1_000 + 2;
    publish_not_before(&daemon.socket, "slot-due", at).await;
    let mut reader = stream(&daemon.socket).await;
    held_then_sent(&mut reader, "slot-due", at * 1_000, published).await;
}

/// #13158 H1: the timer sleeps toward a message ~25 s away; a publish due in
/// 2 s re-arms it, so the nearer message is not left until the far one.
#[tokio::test(flavor = "multi_thread")]
async fn a_nearer_not_before_rearms_a_timer_sleeping_longer() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let daemon = start(tmp.path(), &[]).await;
    publish_not_before(&daemon.socket, "slot-far", now_ms() / 1_000 + 25).await;
    tokio::time::sleep(Duration::from_millis(300)).await; // the timer re-plans
    let published = tokio::time::Instant::now();
    let at = now_ms() / 1_000 + 2;
    publish_not_before(&daemon.socket, "slot-near", at).await;
    let mut reader = stream(&daemon.socket).await;
    held_then_sent(&mut reader, "slot-near", at * 1_000, published).await;
}
