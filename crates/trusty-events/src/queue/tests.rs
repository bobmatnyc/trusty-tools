//! Tests for the durable per-recipient queue (#13151).

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::database::{DATABASE_FILE, MESSAGES, RedbStore};
use super::store::{AckOutcome, Expired, Published, QueueError, QueueStore, RedriveOutcome};
use super::wire::{
    METHOD_QUEUE_ACK, METHOD_QUEUE_PUBLISH, METHOD_QUEUE_STREAM, MessageStatus, QueuedMessage,
    RecipientState,
};
use super::{MAX_QUEUE_STREAMS, Queue, STREAM_BUSY};
use crate::bus::{EventBus, EventBusConfig};
use crate::serve::{Connection, ServeLimits, handle_connection};

const BOUND: Duration = Duration::from_secs(5);
pub(super) const ALICE: &str = "assistant:alice";

/// A connection whose router serves `queue`.
pub(super) fn served(queue: Queue) -> Arc<Connection> {
    let bus = Arc::new(EventBus::new(EventBusConfig::default()));
    Arc::new(Connection::with_queue(
        bus,
        ServeLimits::default(),
        Some(Arc::new(queue)),
    ))
}

fn database_queue(dir: &Path) -> Queue {
    Queue::open(dir).expect("open the queue")
}

/// Reopen the queue in `dir` as a restart would, retrying while a stream task
/// that is still closing holds the database open.
async fn reopened(dir: &Path) -> Queue {
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        match Queue::open(dir) {
            Ok(queue) => return queue,
            Err(e) => {
                assert!(tokio::time::Instant::now() < deadline, "reopen: {e}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

/// Write one request line on a fresh connection; the reader of its answer.
pub(super) async fn request(
    shared: &Arc<Connection>,
    method: &str,
    params: Value,
) -> BufReader<UnixStream> {
    let (mut client, served) = UnixStream::pair().expect("socket pair");
    let shared = Arc::clone(shared);
    tokio::spawn(async move { handle_connection(served, &shared).await });
    let streaming = method == METHOD_QUEUE_STREAM;
    let request =
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params, "stream": streaming});
    let mut line = serde_json::to_vec(&request).expect("encode request");
    line.push(b'\n');
    client.write_all(&line).await.expect("write request");
    BufReader::new(client)
}

pub(super) async fn frame(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    let read = tokio::time::timeout(BOUND, reader.read_line(&mut line))
        .await
        .expect("a frame within the bound")
        .expect("read frame");
    assert!(read > 0, "the connection closed without a frame");
    serde_json::from_str(&line).expect("frame is JSON")
}

/// A unary call's whole response frame.
pub(super) async fn call(shared: &Arc<Connection>, method: &str, params: Value) -> Value {
    frame(&mut request(shared, method, params).await).await
}

async fn publish(shared: &Arc<Connection>, id: &str, payload: Value) -> Value {
    let params = json!({"recipient": ALICE, "message_id": id, "payload": payload});
    call(shared, METHOD_QUEUE_PUBLISH, params).await
}

async fn ack(shared: &Arc<Connection>, id: &str) -> Value {
    let params = json!({"recipient": ALICE, "message_id": id});
    call(shared, METHOD_QUEUE_ACK, params).await
}

pub(super) async fn stream(shared: &Arc<Connection>, recipient: &str) -> BufReader<UnixStream> {
    request(shared, METHOD_QUEUE_STREAM, json!({"recipient": recipient})).await
}

pub(super) async fn next_message(reader: &mut BufReader<UnixStream>) -> QueuedMessage {
    let frame = frame(reader).await;
    assert_eq!(frame["stream"], "item", "expected an item frame: {frame}");
    serde_json::from_value(frame["result"].clone()).expect("a QueuedMessage")
}

/// Open a stream for `recipient` and read its first message, retrying while
/// the server has not yet seen a previous stream for it close.
async fn first_message_retrying(
    shared: &Arc<Connection>,
    recipient: &str,
) -> (BufReader<UnixStream>, QueuedMessage) {
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        let mut reader = stream(shared, recipient).await;
        let first = frame(&mut reader).await;
        if first["stream"] == "item" {
            let message = serde_json::from_value(first["result"].clone()).expect("a message");
            return (reader, message);
        }
        let busy = first["error"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with(STREAM_BUSY));
        assert!(busy, "expected a message or a busy refusal: {first}");
        assert!(tokio::time::Instant::now() < deadline, "stream stayed busy");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// No frame arrives on `reader` within a short wait.
pub(super) async fn assert_quiet(reader: &mut BufReader<UnixStream>) {
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_millis(200), reader.read_line(&mut line)).await;
    assert!(read.is_err(), "expected no frame, got {line}");
}

pub(super) fn result(response: &Value) -> &Value {
    assert!(response.get("error").is_none(), "{response}");
    &response["result"]
}

pub(super) fn error_message(response: &Value) -> String {
    assert!(
        response.get("result").is_none(),
        "expected an error: {response}"
    );
    response["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn pending(store: &RedbStore) -> Vec<String> {
    store
        .queued_ok(ALICE)
        .expect("read pending")
        .into_iter()
        .map(|m| m.message_id)
        .collect()
}

#[tokio::test]
async fn publish_then_stream_then_ack_leaves_nothing_pending() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    let reply = publish(&shared, "m1", json!({"prompt": "hi"})).await;
    assert_eq!(result(&reply)["status"], "queued");
    assert_eq!(result(&reply)["duplicate"], false);
    let other = json!({"recipient": "assistant:bob", "message_id": "b1", "payload": 1});
    result(&call(&shared, METHOD_QUEUE_PUBLISH, other).await);

    let mut reader = stream(&shared, ALICE).await;
    let message = next_message(&mut reader).await;
    assert_eq!(
        (message.message_id.as_str(), &message.payload),
        ("m1", &json!({"prompt": "hi"}))
    );
    assert_quiet(&mut reader).await; // bob's message is not alice's

    let acked = ack(&shared, "m1").await;
    assert_eq!(result(&acked)["status"], "delivered");
    assert_eq!(result(&acked)["already_delivered"], false);
    let again = ack(&shared, "m1").await;
    assert_eq!(result(&again)["already_delivered"], true);
    drop(reader);

    let duplicate = publish(&shared, "m1", json!({"prompt":"hi"})).await;
    assert_eq!(result(&duplicate)["status"], "delivered");

    // After a restart the acked message is gone from alice's stream.
    drop(shared);
    let restarted = served(reopened(tmp.path()).await);
    let mut reader = stream(&restarted, ALICE).await;
    assert_quiet(&mut reader).await;
}

#[tokio::test]
async fn an_unacked_message_is_redelivered_on_the_next_stream() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    result(&publish(&shared, "m1", json!(1)).await);
    let mut first = stream(&shared, ALICE).await;
    assert_eq!(next_message(&mut first).await.message_id, "m1");
    assert_quiet(&mut first).await; // sent once per stream
    drop(first);

    let (_second, again) = first_message_retrying(&shared, ALICE).await;
    assert_eq!(again.message_id, "m1");
}

#[tokio::test]
async fn publish_returns_only_after_durable_commit() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    result(&publish(&shared, "durable", json!("x")).await);
    drop(shared);
    let reader = RedbStore::open(tmp.path()).expect("reopen after receipt");
    assert_eq!(pending(&reader), ["durable"]);
}

#[tokio::test]
async fn kill_between_commit_and_stream_send_delivers_once_after_restart() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    store.put(ALICE, "m1", json!(1)).expect("publish");
    drop(store); // the daemon dies before any stream sends it

    let shared = served(database_queue(tmp.path()));
    let mut reader = stream(&shared, ALICE).await;
    assert_eq!(next_message(&mut reader).await.message_id, "m1");
    assert_quiet(&mut reader).await;
}

#[tokio::test]
async fn dropped_stream_frame_redelivers_once_on_reopen() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    result(&publish(&shared, "m1", json!(1)).await);
    // The stream sends the frame; the recipient goes away without reading it.
    let mut lost = stream(&shared, ALICE).await;
    assert_eq!(next_message(&mut lost).await.message_id, "m1");
    drop(lost);

    let (mut reader, message) = first_message_retrying(&shared, ALICE).await;
    assert_eq!(message.message_id, "m1");
    assert_quiet(&mut reader).await; // once, not twice
    drop(reader);

    // And after a restart, from the database alone.
    drop(shared);
    let restarted = served(reopened(tmp.path()).await);
    let (mut reader, message) = first_message_retrying(&restarted, ALICE).await;
    assert_eq!(message.message_id, "m1");
    assert_quiet(&mut reader).await;
}

#[tokio::test]
async fn backlog_drains_in_order_on_reconnect() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    // More than one stream batch.
    let ids: Vec<String> = (0..150).map(|n| format!("m{n:03}")).collect();
    for id in &ids {
        store.put(ALICE, id, json!(id)).expect("publish");
    }
    drop(store);

    let shared = served(database_queue(tmp.path()));
    let mut reader = stream(&shared, ALICE).await;
    let mut seen = Vec::new();
    for _ in &ids {
        seen.push(next_message(&mut reader).await.message_id);
    }
    assert_eq!(seen, ids, "publish order");
    assert_quiet(&mut reader).await;
}

#[tokio::test]
async fn second_stream_for_one_recipient_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    result(&publish(&shared, "m1", json!(1)).await);
    let mut first = stream(&shared, ALICE).await;
    assert_eq!(next_message(&mut first).await.message_id, "m1");

    let mut second = stream(&shared, ALICE).await;
    let refused = frame(&mut second).await;
    assert_eq!(refused["stream"], "error", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(message.starts_with(STREAM_BUSY), "{refused}");

    // Another recipient is not affected.
    let bob = json!({"recipient": "assistant:bob", "message_id": "b1", "payload": 2});
    result(&call(&shared, METHOD_QUEUE_PUBLISH, bob).await);
    let mut other = stream(&shared, "assistant:bob").await;
    assert_eq!(next_message(&mut other).await.message_id, "b1");

    // A new message goes to the one open stream only.
    result(&publish(&shared, "m2", json!(2)).await);
    assert_eq!(next_message(&mut first).await.message_id, "m2");
    drop(first);
    let (_reader, again) = first_message_retrying(&shared, ALICE).await;
    assert_eq!(
        again.message_id, "m1",
        "the next stream opens once the first closes"
    );
}

#[tokio::test]
async fn a_message_published_while_streaming_arrives_live() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    let mut reader = stream(&shared, ALICE).await;
    assert_quiet(&mut reader).await;
    result(&publish(&shared, "live", json!(2)).await);
    assert_eq!(next_message(&mut reader).await.message_id, "live");
}

#[test]
fn a_restart_keeps_an_unacked_message() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    store.put(ALICE, "kept", json!("p")).expect("publish");
    store.put(ALICE, "done", json!("q")).expect("publish");
    assert_eq!(
        store.acked(ALICE, "done").expect("ack"),
        AckOutcome::Delivered
    );
    drop(store);

    let reopened = RedbStore::open(tmp.path()).expect("reopen");
    assert_eq!(pending(&reopened), ["kept"]);
    let next = reopened.put(ALICE, "new", json!(0)).expect("publish");
    assert!(!next.duplicate);
    let seqs: Vec<u64> = reopened
        .queued_ok(ALICE)
        .expect("pending")
        .iter()
        .map(|m| m.seq)
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq grows: {seqs:?}");
}

#[test]
fn a_duplicate_publish_is_stored_once() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    let first = store.put(ALICE, "m", json!("first")).expect("publish");
    assert!(matches!(
        store.put(ALICE, "m", json!("second")),
        Err(QueueError::Conflict)
    ));
    let second = store.put(ALICE, "m", json!("first")).expect("publish");
    assert_eq!(
        (first.duplicate, second.duplicate, second.status),
        (false, true, MessageStatus::Queued)
    );
    let stored = store.queued_ok(ALICE).expect("pending");
    assert_eq!((stored.len(), &stored[0].payload), (1, &json!("first")));
}

#[test]
fn the_queue_dir_is_0700_and_the_database_0600() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path().join("trusty-events").join("queue");
    let store = RedbStore::open(&dir).expect("open");
    store.put(ALICE, "m", json!(1)).expect("publish");
    let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join(DATABASE_FILE)), 0o600);
    drop(store);

    // A database left wider is narrowed on open.
    let database = dir.join(DATABASE_FILE);
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o644)).expect("widen");
    drop(RedbStore::open(&dir).expect("reopen"));
    assert_eq!(mode(&database), 0o600);
}

#[tokio::test]
async fn an_ack_of_an_unknown_id_is_an_error_and_changes_nothing() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    result(&publish(&shared, "m1", json!(1)).await);
    let before = std::fs::read(tmp.path().join(DATABASE_FILE)).expect("read");

    let refused = ack(&shared, "never-published").await;
    assert!(
        error_message(&refused).contains("never-published"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join(DATABASE_FILE)).expect("read"),
        before,
        "nothing written"
    );
    let mut reader = stream(&shared, ALICE).await;
    assert_eq!(next_message(&mut reader).await.message_id, "m1");
}

/// A store whose every write fails.
pub(super) struct FailingStore;

fn refused() -> QueueError {
    QueueError::Database(anyhow::anyhow!("refused writes"))
}

impl QueueStore for FailingStore {
    fn publish(
        &self,
        _: &str,
        _: &str,
        _: Value,
        _: Option<i64>,
        _: i64,
    ) -> Result<Published, QueueError> {
        Err(QueueError::Io {
            action: "append to",
            path: "queue.redb".into(),
            source: std::io::Error::other("injected write failure"),
        })
    }

    fn take_due(&self, _: &str, _: i64, _: usize) -> Result<Vec<QueuedMessage>, QueueError> {
        Err(refused())
    }

    fn release(&self, _: &str, _: i64) -> Result<(), QueueError> {
        Err(refused())
    }

    fn ack(&self, _: &str, _: &str, _: i64) -> Result<AckOutcome, QueueError> {
        Err(refused())
    }

    fn redrive(&self, _: &str, _: &str, _: i64) -> Result<RedriveOutcome, QueueError> {
        Err(refused())
    }

    fn expire(&self, _: i64) -> Result<Expired, QueueError> {
        Err(refused())
    }

    fn list(&self, _: Option<&str>, _: i64) -> Result<Vec<RecipientState>, QueueError> {
        Err(refused())
    }
}

/// The P1a store calls at the system clock, with no `not_before`.
pub(super) trait AtNow {
    fn put(&self, recipient: &str, id: &str, payload: Value) -> Result<Published, QueueError>;
    fn acked(&self, recipient: &str, id: &str) -> Result<AckOutcome, QueueError>;
    fn queued_ok(&self, recipient: &str) -> Result<Vec<QueuedMessage>, QueueError>;
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl AtNow for RedbStore {
    fn put(&self, recipient: &str, id: &str, payload: Value) -> Result<Published, QueueError> {
        self.publish(recipient, id, payload, None, now_ms())
    }

    fn acked(&self, recipient: &str, id: &str) -> Result<AckOutcome, QueueError> {
        self.ack(recipient, id, now_ms())
    }

    fn queued_ok(&self, recipient: &str) -> Result<Vec<QueuedMessage>, QueueError> {
        Ok(self.queued(recipient))
    }
}

#[tokio::test]
async fn a_store_write_error_is_an_rpc_error_not_a_success() {
    let shared = served(Queue::new(Arc::new(FailingStore), MAX_QUEUE_STREAMS));
    let published = publish(&shared, "m1", json!(1)).await;
    assert!(
        error_message(&published).contains("injected write failure"),
        "{published}"
    );
    assert!(error_message(&ack(&shared, "m1").await).contains("refused writes"));
    let mut reader = stream(&shared, ALICE).await;
    let ended = frame(&mut reader).await;
    assert_eq!(ended["stream"], "error", "{ended}");
}

/// A database whose header no longer decodes fails the open and is left
/// byte-for-byte as it was: the store never re-creates it over the old data.
#[test]
fn corrupt_database_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    store.put(ALICE, "kept", json!(1)).expect("publish");
    drop(store);
    let path = tmp.path().join(DATABASE_FILE);
    let mut bytes = std::fs::read(&path).expect("read");
    bytes[..64].fill(0xA5);

    for corrupt in [bytes.clone(), b"invalid database".to_vec()] {
        std::fs::write(&path, &corrupt).expect("write corrupt database");
        match RedbStore::open(tmp.path()) {
            Ok(_) => panic!("a corrupt database must fail the open"),
            Err(e) => assert!(e.to_string().contains(DATABASE_FILE), "{e}"),
        }
        assert_eq!(
            std::fs::read(&path).expect("read"),
            corrupt,
            "left as found"
        );
    }
}

#[tokio::test]
async fn an_empty_or_oversized_name_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    let long = "x".repeat(super::wire::MAX_NAME_BYTES + 1);
    for (recipient, id) in [
        ("", "m"),
        (ALICE, ""),
        (long.as_str(), "m"),
        (ALICE, "a\nb"),
    ] {
        let params = json!({"recipient": recipient, "message_id": id, "payload": 1});
        let refused = call(&shared, METHOD_QUEUE_PUBLISH, params).await;
        assert!(!error_message(&refused).is_empty());
    }
}

#[tokio::test]
async fn an_unknown_request_field_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let shared = served(database_queue(tmp.path()));
    let params = json!({"recipient": ALICE, "message_id": "m", "payload": 1, "not_before": 5});
    let refused = call(&shared, METHOD_QUEUE_PUBLISH, params).await;
    assert!(error_message(&refused).contains("not_before"), "{refused}");
}

/// At 1,000 pending messages a recipient refuses new IDs with a retryable
/// `queue_full` error; existing IDs still answer their state, other recipients
/// still publish, and an ack frees a slot. A reused ID with other content is
/// an `invalid_params` error.
#[tokio::test]
async fn full_recipient_keeps_duplicate_receipts_and_other_recipients_available() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    for n in 0..super::database::MAX_PENDING {
        store.put(ALICE, &n.to_string(), json!(0)).expect("publish");
    }
    assert!(matches!(
        store.put(ALICE, "overflow", json!(1)),
        Err(QueueError::Full)
    ));
    drop(store);

    let shared = served(database_queue(tmp.path()));
    let full = publish(&shared, "overflow", json!(1)).await;
    assert!(error_message(&full).starts_with("queue_full"), "{full}");
    assert_eq!(
        result(&publish(&shared, "0", json!(0)).await)["duplicate"],
        true
    );
    let conflict = publish(&shared, "0", json!("other")).await;
    assert_eq!(
        conflict["error"]["code"],
        trusty_common::uds::server::CODE_INVALID_PARAMS,
        "{conflict}"
    );
    let other = json!({"recipient": "assistant:bob", "message_id": "other", "payload": 1});
    result(&call(&shared, METHOD_QUEUE_PUBLISH, other).await);
    result(&ack(&shared, "0").await);
    assert_eq!(
        result(&publish(&shared, "overflow", json!(1)).await)["status"],
        "queued"
    );
}

/// The stored record for (ALICE, `id`), read straight from the database file
/// in `dir` once no store holds it open.
fn raw_record(dir: &Path, id: &str) -> Value {
    use redb::ReadableDatabase as _;
    let db = redb::Database::open(dir.join(DATABASE_FILE)).expect("open the database");
    let tx = db.begin_read().expect("begin read");
    let table = tx.open_table(MESSAGES).expect("open messages");
    let row = table
        .get((ALICE, id))
        .expect("read")
        .expect("a stored record");
    serde_json::from_slice(row.value()).expect("a JSON record")
}

const MARKER: &str = "payload-marker-13151";

/// Assert the stored record for `id` is an acked receipt with no payload.
fn assert_receipt_without_payload(dir: &Path, id: &str) {
    let record = raw_record(dir, id);
    assert_eq!(record["status"], "delivered", "{record}");
    assert!(record.get("message").is_none(), "{record}");
    assert!(!record.to_string().contains(MARKER), "{record}");
}

// #13151: an ack drops the payload in its own transaction.
#[test]
fn an_acked_record_keeps_no_payload() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    store
        .put(ALICE, "m", json!({"prompt": MARKER}))
        .expect("publish");
    store
        .put(ALICE, "kept", json!({"prompt": MARKER}))
        .expect("publish");
    assert_eq!(store.acked(ALICE, "m").expect("ack"), AckOutcome::Delivered);
    drop(store);

    assert_receipt_without_payload(tmp.path(), "m");
    let unacked = raw_record(tmp.path(), "kept");
    assert_eq!(unacked["message"]["payload"]["prompt"], MARKER, "{unacked}");
}

#[test]
fn a_same_content_republish_after_ack_is_delivered_without_its_payload() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    let payload = json!({"prompt": MARKER, "n": 1});
    store.put(ALICE, "m", payload.clone()).expect("publish");
    store.acked(ALICE, "m").expect("ack");
    let again = store.put(ALICE, "m", payload).expect("republish");
    assert_eq!(
        again,
        Published {
            status: MessageStatus::Delivered,
            duplicate: true
        }
    );
    assert!(pending(&store).is_empty(), "not queued again");
    drop(store);
    assert_receipt_without_payload(tmp.path(), "m");
}

#[test]
fn a_different_content_republish_after_ack_is_a_conflict_across_a_reopen() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    store
        .put(ALICE, "m", json!({"prompt": MARKER}))
        .expect("publish");
    store.acked(ALICE, "m").expect("ack");
    assert!(matches!(
        store.put(ALICE, "m", json!({"prompt": "other"})),
        Err(QueueError::Conflict)
    ));
    drop(store);

    let reopened = RedbStore::open(tmp.path()).expect("reopen");
    assert!(matches!(
        reopened.put(ALICE, "m", json!({"prompt": "other"})),
        Err(QueueError::Conflict)
    ));
    let same = reopened
        .put(ALICE, "m", json!({"prompt": MARKER}))
        .expect("same");
    assert_eq!(same.status, MessageStatus::Delivered);
    drop(reopened);
    assert_receipt_without_payload(tmp.path(), "m");
}

/// A `queue.redb` that is a symlink fails the open, and the file it points at
/// is left byte-for-byte as it was.
#[test]
fn a_symlinked_queue_database_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let target = tmp.path().join("elsewhere.bin");
    let original = b"not a queue database".to_vec();
    std::fs::write(&target, &original).expect("write the target");
    let dir = tmp.path().join("queue");
    std::fs::create_dir(&dir).expect("queue dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("0700");
    std::os::unix::fs::symlink(&target, dir.join(DATABASE_FILE)).expect("plant the symlink");

    match RedbStore::open(&dir) {
        Ok(_) => panic!("a symlinked queue database must fail the open"),
        Err(e) => assert!(e.to_string().contains(DATABASE_FILE), "{e}"),
    }
    assert_eq!(std::fs::read(&target).expect("read the target"), original);
    let link = std::fs::symlink_metadata(dir.join(DATABASE_FILE)).expect("lstat");
    assert!(
        link.file_type().is_symlink(),
        "the symlink is left in place"
    );
}
