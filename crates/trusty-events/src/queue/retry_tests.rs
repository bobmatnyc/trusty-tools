//! Tests for retries, dead letters, `not_before`, `events.queue.list` and
//! `events.queue.redrive` (epic #13150 phase P1b, plan v3.1 P1b test list).
//!
//! Every test drives an injected wall clock; none sleeps for a due time.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};

use super::admin::REDRIVE_UNVERIFIABLE;
use super::database::{DUE, MAX_PENDING, MESSAGES, Record, RedbStore};
use super::delivery::exhausted;
use super::schedule::{
    ACK_TIMEOUT_MS, BACKOFF_BASE_MS, BACKOFF_CAP_MS, Clock, DELIVERED_RETENTION_MS, JITTER_PERCENT,
    MAX_ATTEMPTS, MAX_HORIZON_SECS, MAX_TIMER_SLEEP, backoff_ms, timer_sleep,
};
use super::store::{AckOutcome, QueueError, QueueStore, RedriveOutcome};
use super::tests::{
    ALICE, FailingStore, assert_quiet, call, error_message, frame, next_message, result, stream,
};
use super::wire::{
    METHOD_QUEUE_ACK, METHOD_QUEUE_LIST, METHOD_QUEUE_PUBLISH, METHOD_QUEUE_REDRIVE,
};
use super::{MAX_QUEUE_STREAMS, Queue};
use crate::bus::{EventBus, EventBusConfig};
use crate::serve::{Connection, ServeLimits};

/// A fixed starting wall-clock time, Unix ms (2027-01-15).
const T0: i64 = 1_800_000_000_000;
const BOB: &str = "assistant:bob";

/// A wall clock a test sets by hand; no monotonic time is involved.
struct ManualClock(AtomicI64);

impl ManualClock {
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    fn add(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A redb queue on a manual clock, served on a connection.
struct Rig {
    _tmp: tempfile::TempDir,
    store: Arc<RedbStore>,
    clock: Arc<ManualClock>,
    queue: Arc<Queue>,
    conn: Arc<Connection>,
}

fn served_on(store: Arc<dyn QueueStore>, clock: Arc<ManualClock>) -> (Arc<Queue>, Arc<Connection>) {
    let queue = Arc::new(Queue::with_clock(store, MAX_QUEUE_STREAMS, clock));
    let bus = Arc::new(EventBus::new(EventBusConfig::default()));
    let conn = Arc::new(Connection::with_queue(
        bus,
        ServeLimits::default(),
        Some(Arc::clone(&queue)),
    ));
    (queue, conn)
}

fn rig() -> Rig {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = Arc::new(RedbStore::open(tmp.path()).expect("open"));
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let (queue, conn) = served_on(
        Arc::clone(&store) as Arc<dyn QueueStore>,
        Arc::clone(&clock),
    );
    Rig {
        _tmp: tmp,
        store,
        clock,
        queue,
        conn,
    }
}

fn open_store() -> (tempfile::TempDir, RedbStore) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = RedbStore::open(tmp.path()).expect("open");
    (tmp, store)
}

async fn publish_at(conn: &Arc<Connection>, id: &str, not_before_unix: Option<i64>) -> Value {
    let mut params = json!({"recipient": ALICE, "message_id": id, "payload": {"id": id}});
    if let Some(at) = not_before_unix {
        params["not_before_unix"] = json!(at);
    }
    call(conn, METHOD_QUEUE_PUBLISH, params).await
}

async fn named(conn: &Arc<Connection>, method: &str, id: &str) -> Value {
    call(conn, method, json!({"recipient": ALICE, "message_id": id})).await
}

/// (id, attempt) of each message `store` sends to ALICE at `now`.
fn send(store: &RedbStore, now: i64) -> Vec<(String, u32)> {
    store
        .take_due(ALICE, now, 64)
        .expect("take due")
        .into_iter()
        .map(|m| (m.message_id, m.attempt))
        .collect()
}

/// Send ALICE's only pending message until it is dead; the time it died.
fn drive_to_dead(store: &RedbStore, start: i64) -> i64 {
    let mut now = start;
    for attempt in 1..=MAX_ATTEMPTS {
        assert_eq!(send(store, now).len(), 1, "send {attempt}");
        now = store.expire(now).expect("expire").next_due_ms.expect("due");
    }
    assert_eq!(store.expire(now).expect("expire").dead, 1);
    now
}

/// Publish ALICE's "m" and send it [`MAX_ATTEMPTS`] times through `take_due`
/// alone, each at its due time; the last send's time and its ack deadline.
fn send_until_the_last(store: &RedbStore) -> (i64, i64) {
    store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    let (mut sent_at, mut due) = (T0, T0);
    for attempt in 1..=MAX_ATTEMPTS {
        sent_at = due;
        assert_eq!(send(store, sent_at), [("m".to_string(), attempt)]);
        // Read at the send time: nothing is due yet, so nothing is buried.
        due = store
            .expire(sent_at)
            .expect("expire")
            .next_due_ms
            .expect("due");
    }
    assert_eq!(
        due,
        sent_at + ACK_TIMEOUT_MS,
        "the last send waits its deadline"
    );
    (sent_at, due)
}

/// Assert ALICE has no pending message and one dead letter at `now`.
fn assert_buried(store: &RedbStore, now: i64) {
    let listed = store.list(Some(ALICE), now).expect("list");
    assert_eq!((listed[0].pending, listed[0].dead_count), (0, 1));
}

/// #13158 M1: a stream reading at the last send's deadline, before the timer
/// has run, dead-letters the message instead of sending it a sixth time.
#[test]
fn a_due_deadline_after_the_last_send_buries_instead_of_sending() {
    let (_tmp, store) = open_store();
    let (_, deadline) = send_until_the_last(&store);
    assert!(send(&store, deadline).is_empty(), "no sixth send");
    assert_buried(&store, deadline);
}

/// #13158 M1: a new stream releases the last unacked send at once; the send
/// that follows dead-letters it instead of sending it a sixth time.
#[test]
fn a_release_after_the_last_send_buries_instead_of_sending() {
    let (_tmp, store) = open_store();
    let (sent_at, _) = send_until_the_last(&store);
    let reopened = sent_at + 1;
    store.release(ALICE, reopened).expect("release");
    assert!(send(&store, reopened).is_empty(), "no sixth send");
    assert_buried(&store, reopened);
}

/// #13158 M2: a record overwritten behind its indexes. A send and a release
/// fail closed; the timer drops the due entry and keeps running.
#[test]
fn a_stale_index_entry_fails_a_send_and_the_timer_drops_it() {
    use redb::{ReadableDatabase as _, ReadableTableMetadata as _};

    let (_tmp, store) = open_store();
    store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    let receipt = Record::Delivered {
        digest: [0; 32],
        not_before_unix: None,
        delivered_at_ms: Some(T0),
    };
    let tx = store.0.begin_write().expect("begin");
    {
        let mut messages = tx.open_table(MESSAGES).expect("messages");
        let bytes = serde_json::to_vec(&receipt).expect("encode");
        messages
            .insert((ALICE, "m"), bytes.as_slice())
            .expect("overwrite");
    }
    tx.commit().expect("commit");
    let due_entries = || {
        let tx = store.0.begin_read().expect("begin read");
        tx.open_table(DUE).expect("due").len().expect("count")
    };
    assert_eq!(due_entries(), 1);

    let sent = store.take_due(ALICE, T0, 64).map(|_| ());
    let released = store.release(ALICE, T0);
    for (step, outcome) in [("take_due", sent), ("release", released)] {
        let error = outcome.err().map(|e| format!("{e:#}")).unwrap_or_default();
        assert!(error.contains("not queued"), "{step}: {error:?}");
    }

    let expired = store.expire(T0).expect("the timer step still succeeds");
    assert_eq!((expired.dead, expired.next_due_ms), (0, None));
    assert_eq!(due_entries(), 0, "the stale due entry is dropped");
    store.expire(T0 + 1).expect("and the next step too");
}

#[test]
fn seeded_jitter_delays_stay_under_the_cap() {
    let mut seen = std::collections::HashSet::new();
    for failed in 1..=40 {
        let full = (BACKOFF_BASE_MS << (failed - 1).min(20)).min(BACKOFF_CAP_MS);
        let floor = full - full * JITTER_PERCENT / 100;
        for seed in [0, 1, 7, 1 << 20, u64::MAX / 3, u64::MAX] {
            let delay = backoff_ms(failed, seed);
            assert!(
                delay <= BACKOFF_CAP_MS,
                "failure {failed}: {delay} over the cap"
            );
            assert!(delay >= floor, "failure {failed}: {delay} under {floor}");
            seen.insert(delay);
        }
        assert_eq!(backoff_ms(failed, 99), backoff_ms(failed, 99), "seeded");
    }
    assert!(seen.len() > 40, "the seed spreads delays: {}", seen.len());
    assert_eq!(backoff_ms(1, 0), BACKOFF_BASE_MS, "a zero cut is the base");
    assert!(
        backoff_ms(40, 0) == BACKOFF_CAP_MS,
        "doubling stops at the cap"
    );
}

#[test]
fn dead_after_max_attempts_and_listed() {
    let (_tmp, store) = open_store();
    store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    let mut now = T0;
    for attempt in 1..=MAX_ATTEMPTS {
        assert_eq!(send(&store, now), [("m".to_string(), attempt)]);
        assert!(
            send(&store, now + ACK_TIMEOUT_MS - 1).is_empty(),
            "no resend before the ack deadline"
        );
        let next = store.expire(now).expect("expire").next_due_ms.expect("due");
        let gap = next - now;
        if attempt < MAX_ATTEMPTS {
            let low = ACK_TIMEOUT_MS + BACKOFF_BASE_MS - BACKOFF_BASE_MS * JITTER_PERCENT / 100;
            assert!(
                (low..=ACK_TIMEOUT_MS + BACKOFF_CAP_MS).contains(&gap),
                "{gap}"
            );
        } else {
            assert_eq!(gap, ACK_TIMEOUT_MS, "the last send waits its deadline only");
        }
        now = next;
    }
    let expired = store.expire(now).expect("expire");
    assert_eq!((expired.dead, expired.next_due_ms), (1, None));
    assert!(
        send(&store, now + 100 * BACKOFF_CAP_MS).is_empty(),
        "never sent again"
    );

    let listed = store.list(Some(ALICE), now).expect("list");
    assert_eq!((listed[0].pending, listed[0].dead_count), (0, 1));
    let dead = &listed[0].dead[0];
    assert_eq!(
        (
            dead.message_id.as_str(),
            dead.attempts,
            dead.last_error.clone()
        ),
        ("m", MAX_ATTEMPTS, Some(exhausted(MAX_ATTEMPTS)))
    );
}

/// Plan v3.1 C: a signal lost on a healthy connection is retried at the ack
/// deadline on the same stream.
#[tokio::test]
async fn an_unacked_send_is_retried_on_the_same_stream_after_its_deadline() {
    let r = rig();
    result(&publish_at(&r.conn, "m", None).await);
    let mut s = stream(&r.conn, ALICE).await;
    assert_eq!(next_message(&mut s).await.attempt, 1);

    r.clock.add(ACK_TIMEOUT_MS - 1);
    r.queue.tick().await.expect("tick");
    assert_quiet(&mut s).await;
    r.clock.add(1 + BACKOFF_CAP_MS);
    r.queue.tick().await.expect("tick");
    let again = next_message(&mut s).await;
    assert_eq!((again.message_id.as_str(), again.attempt), ("m", 2));

    result(&named(&r.conn, METHOD_QUEUE_ACK, "m").await);
    r.clock.add(100 * BACKOFF_CAP_MS);
    r.queue.tick().await.expect("tick");
    assert_quiet(&mut s).await;
}

#[test]
fn never_delivered_before_not_before() {
    let (_tmp, store) = open_store();
    let at = T0 / 1_000 + 60;
    store
        .publish(ALICE, "m", json!(1), Some(at), T0)
        .expect("publish");
    // A new stream releases unacked sends only; a scheduled message keeps its time.
    store.release(ALICE, T0 + 1).expect("release");
    assert!(send(&store, T0 + 1).is_empty());
    assert!(send(&store, at * 1_000 - 1).is_empty());
    assert_eq!(
        store.expire(T0).expect("expire").next_due_ms,
        Some(at * 1_000)
    );
    assert_eq!(send(&store, at * 1_000), [("m".to_string(), 1)]);
}

#[tokio::test]
async fn a_past_not_before_is_delivered_at_once() {
    let r = rig();
    let past = T0 / 1_000 - 86_400;
    result(&publish_at(&r.conn, "m", Some(past)).await);
    let mut s = stream(&r.conn, ALICE).await;
    let message = next_message(&mut s).await;
    assert_eq!((message.attempt, message.not_before_unix), (1, Some(past)));
}

#[test]
fn a_wall_clock_step_forward_and_back_delivers_once() {
    let (_tmp, store) = open_store();
    let due = T0 + 60_000;
    store
        .publish(ALICE, "a", json!(1), Some(due / 1_000), T0)
        .expect("a");
    store
        .publish(ALICE, "b", json!(2), Some(due / 1_000), T0)
        .expect("b");
    // Stepped back before the due time: nothing; forward to it: once.
    assert!(send(&store, due - 3_600_000).is_empty());
    assert_eq!(
        send(&store, due + 3_600_000),
        [("a".into(), 1), ("b".into(), 1)]
    );
    // Stepped back again after the send: no second send.
    assert!(send(&store, due - 3_600_000).is_empty());
    assert!(
        send(&store, due + 3_600_000).is_empty(),
        "same instant again"
    );
    assert_eq!(
        store.ack(ALICE, "a", due - 3_600_000).expect("ack"),
        AckOutcome::Delivered
    );
    assert_eq!(
        store.ack(ALICE, "b", due).expect("ack"),
        AckOutcome::Delivered
    );
    assert!(send(&store, due + 100 * BACKOFF_CAP_MS).is_empty());
}

/// System sleep: the wall clock jumps two hours while the monotonic timer is
/// parked. The capped sleep wakes the timer, which reads the wall clock once.
#[tokio::test]
async fn a_simulated_sleep_delivers_once() {
    let r = rig();
    result(&publish_at(&r.conn, "m", Some(T0 / 1_000 + 3_600)).await);
    let mut s = stream(&r.conn, ALICE).await;
    let sleep = r.queue.tick().await.expect("tick");
    assert_eq!(
        sleep, MAX_TIMER_SLEEP,
        "an hour away still wakes within the cap"
    );
    assert_quiet(&mut s).await;

    r.clock.add(2 * 3_600_000);
    r.queue.tick().await.expect("tick");
    assert_eq!(next_message(&mut s).await.attempt, 1);
    r.queue.tick().await.expect("tick");
    assert_quiet(&mut s).await;
    assert_eq!(
        timer_sleep(T0, Some(T0 + 1_500)).as_millis(),
        1_500,
        "1 s precision"
    );
}

#[tokio::test]
async fn a_horizon_over_400_days_is_refused() {
    let r = rig();
    let now = T0 / 1_000;
    let far = publish_at(&r.conn, "far", Some(now + MAX_HORIZON_SECS + 1)).await;
    assert!(error_message(&far).contains("400 days"), "{far}");
    let huge = publish_at(&r.conn, "huge", Some(i64::MAX)).await;
    assert!(error_message(&huge).contains("out of range"), "{huge}");
    result(&publish_at(&r.conn, "edge", Some(now + MAX_HORIZON_SECS)).await);
    let ids: Vec<String> = r
        .store
        .queued(ALICE)
        .into_iter()
        .map(|m| m.message_id)
        .collect();
    assert_eq!(ids, ["edge"], "a refused publish stores nothing");
}

#[test]
fn a_republish_with_another_not_before_is_a_conflict() {
    let (_tmp, store) = open_store();
    store
        .publish(ALICE, "m", json!(1), Some(10), T0)
        .expect("publish");
    for other in [Some(11), None] {
        assert!(matches!(
            store.publish(ALICE, "m", json!(1), other, T0),
            Err(QueueError::Conflict)
        ));
    }
    assert!(
        store
            .publish(ALICE, "m", json!(1), Some(10), T0)
            .expect("same")
            .duplicate
    );
    store.ack(ALICE, "m", T0).expect("ack");
    assert!(matches!(
        store.publish(ALICE, "m", json!(1), Some(11), T0),
        Err(QueueError::Conflict)
    ));
}

#[tokio::test]
async fn queue_list_reports_oldest_pending_age_attempts_last_error_and_dead() {
    let r = rig();
    r.store
        .publish(ALICE, "doomed", json!(0), None, T0)
        .expect("publish");
    let t1 = drive_to_dead(&r.store, T0);
    r.store
        .publish(ALICE, "old", json!(1), None, t1)
        .expect("publish");
    assert_eq!(send(&r.store, t1), [("old".into(), 1)]);
    let t2 = t1 + ACK_TIMEOUT_MS + BACKOFF_CAP_MS;
    assert_eq!(send(&r.store, t2), [("old".into(), 2)]);
    let later = t2 / 1_000 + 3_600;
    r.store
        .publish(ALICE, "later", json!(2), Some(later), t2)
        .expect("publish");
    r.store
        .publish(BOB, "b", json!(3), None, t2)
        .expect("publish");
    r.clock.set(t2 + 90_000);

    let all = result(&call(&r.conn, METHOD_QUEUE_LIST, json!({})).await).clone();
    let names: Vec<&str> = all["recipients"]
        .as_array()
        .expect("array")
        .iter()
        .map(|s| s["recipient"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, [ALICE, BOB]);
    let only = result(&call(&r.conn, METHOD_QUEUE_LIST, json!({"recipient": ALICE})).await).clone();
    let alice = &only["recipients"][0];
    assert_eq!(only["recipients"].as_array().map(Vec::len), Some(1));
    assert_eq!(alice["pending"], 2);
    assert_eq!(alice["oldest_pending_age_secs"], (t2 + 90_000 - t1) / 1_000);
    assert_eq!(alice["queued"][0]["message_id"], "old");
    assert_eq!(alice["queued"][0]["attempts"], 2);
    assert_eq!(alice["queued"][0]["last_error"], "send 1 was not acked");
    assert_eq!(alice["queued"][1]["message_id"], "later");
    assert_eq!(alice["queued"][1]["attempts"], 0);
    assert_eq!(alice["queued"][1]["at_unix"], later);
    assert_eq!(alice["dead_count"], 1);
    assert_eq!(alice["dead"][0]["message_id"], "doomed");
    assert_eq!(alice["dead"][0]["attempts"], MAX_ATTEMPTS);
    assert_eq!(alice["dead"][0]["last_error"], exhausted(MAX_ATTEMPTS));
}

#[tokio::test]
async fn redrive_requeues_a_dead_letter_under_its_own_id() {
    let r = rig();
    r.store
        .publish(ALICE, "m", json!({"p": 1}), None, T0)
        .expect("publish");
    let seq = r.store.queued(ALICE)[0].seq;
    r.clock.set(drive_to_dead(&r.store, T0));
    let reply = result(&named(&r.conn, METHOD_QUEUE_REDRIVE, "m").await).clone();
    assert_eq!(
        (&reply["status"], &reply["redriven"]),
        (&json!("queued"), &json!(true))
    );
    let mut s = stream(&r.conn, ALICE).await;
    let again = next_message(&mut s).await;
    assert_eq!(
        (
            again.message_id.as_str(),
            again.seq,
            again.attempt,
            &again.payload
        ),
        ("m", seq, 1, &json!({"p": 1}))
    );
    let listed = r.store.list(Some(ALICE), r.clock.now_ms()).expect("list");
    assert_eq!((listed[0].pending, listed[0].dead_count), (1, 0));
}

#[tokio::test]
async fn a_duplicate_redrive_is_harmless() {
    let r = rig();
    r.store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    r.clock.set(drive_to_dead(&r.store, T0));
    result(&named(&r.conn, METHOD_QUEUE_REDRIVE, "m").await);
    let twice = result(&named(&r.conn, METHOD_QUEUE_REDRIVE, "m").await).clone();
    assert_eq!(
        (&twice["status"], &twice["redriven"]),
        (&json!("queued"), &json!(false))
    );
    let mut s = stream(&r.conn, ALICE).await;
    assert_eq!(next_message(&mut s).await.message_id, "m");
    assert_quiet(&mut s).await;
    result(&named(&r.conn, METHOD_QUEUE_ACK, "m").await);
    let after = result(&named(&r.conn, METHOD_QUEUE_REDRIVE, "m").await).clone();
    assert_eq!(
        (&after["status"], &after["redriven"]),
        (&json!("delivered"), &json!(false))
    );
    r.queue.tick().await.expect("tick");
    assert_quiet(&mut s).await;
    assert!(r.store.queued(ALICE).is_empty(), "nothing replayed");
}

/// A lost ack reply, then redrive on both sides of the seven-day receipt
/// retention: inside it the receipt answers `delivered`; past it the
/// evidence is gone and the replay is refused with the reason.
#[tokio::test]
async fn redrive_after_the_receipt_aged_out_is_refused() {
    let r = rig();
    result(&publish_at(&r.conn, "m", None).await);
    result(&named(&r.conn, METHOD_QUEUE_ACK, "m").await); // its reply is "lost"
    let re = result(&named(&r.conn, METHOD_QUEUE_ACK, "m").await).clone();
    assert_eq!(re["already_delivered"], true);
    assert!(r.store.has_receipt_age(ALICE, "m"));

    r.clock.set(T0 + DELIVERED_RETENTION_MS - 1);
    r.queue.tick().await.expect("tick");
    let inside = result(&named(&r.conn, METHOD_QUEUE_REDRIVE, "m").await).clone();
    assert_eq!(
        (&inside["status"], &inside["redriven"]),
        (&json!("delivered"), &json!(false))
    );

    r.clock.set(T0 + DELIVERED_RETENTION_MS + 1);
    r.queue.tick().await.expect("tick");
    assert!(!r.store.has_receipt_age(ALICE, "m"), "the receipt aged out");
    for id in ["m", "never-published"] {
        let refused = named(&r.conn, METHOD_QUEUE_REDRIVE, id).await;
        let message = error_message(&refused);
        assert!(message.starts_with(REDRIVE_UNVERIFIABLE), "{refused}");
        assert!(message.contains("cannot be checked"), "{refused}");
    }
    assert!(r.store.queued(ALICE).is_empty(), "nothing replayed");
}

#[tokio::test]
async fn redrive_into_a_full_recipient_is_refused_and_keeps_the_dead_letter() {
    let r = rig();
    r.store
        .publish(ALICE, "dead", json!(0), None, T0)
        .expect("publish");
    let t = drive_to_dead(&r.store, T0);
    for n in 0..MAX_PENDING {
        r.store
            .publish(ALICE, &n.to_string(), json!(n), None, t)
            .expect("fill");
    }
    r.clock.set(t);
    let full = named(&r.conn, METHOD_QUEUE_REDRIVE, "dead").await;
    assert!(error_message(&full).starts_with("queue_full"), "{full}");
    assert_eq!(r.store.list(Some(ALICE), t).expect("list")[0].dead_count, 1);
    r.store.ack(ALICE, "0", t).expect("ack");
    assert_eq!(
        r.store.redrive(ALICE, "dead", t).expect("redrive"),
        RedriveOutcome::Redriven
    );
}

#[test]
fn a_late_ack_of_a_dead_letter_delivers_it() {
    let (_tmp, store) = open_store();
    store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    let t = drive_to_dead(&store, T0);
    assert_eq!(
        store.ack(ALICE, "m", t).expect("ack"),
        AckOutcome::Delivered
    );
    assert_eq!(
        store.redrive(ALICE, "m", t).expect("redrive"),
        RedriveOutcome::AlreadyDelivered
    );
    assert_eq!(store.list(Some(ALICE), t).expect("list"), []);
    assert!(store.has_receipt_age(ALICE, "m"));
}

#[tokio::test]
async fn a_failing_store_never_reports_a_redrive_or_list_as_success() {
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let (queue, conn) = served_on(Arc::new(FailingStore), clock);
    for method in [METHOD_QUEUE_REDRIVE, METHOD_QUEUE_ACK] {
        assert!(error_message(&named(&conn, method, "m").await).contains("refused writes"));
    }
    let listed = call(&conn, METHOD_QUEUE_LIST, json!({})).await;
    assert!(
        error_message(&listed).contains("refused writes"),
        "{listed}"
    );
    let published = publish_at(&conn, "m", Some(T0 / 1_000 - 1)).await;
    assert!(error_message(&published).contains("injected write failure"));
    let tick = queue.tick().await;
    assert!(tick.is_err_and(|e| e.message.contains("refused writes")));
    let mut s = stream(&conn, ALICE).await;
    let ended = frame(&mut s).await;
    assert_eq!(ended["stream"], "error", "{ended}");
}

/// A redb store whose `release` alone fails.
struct ReleaseFails(RedbStore);

impl QueueStore for ReleaseFails {
    fn publish(
        &self,
        r: &str,
        id: &str,
        payload: Value,
        at: Option<i64>,
        now: i64,
    ) -> Result<super::store::Published, QueueError> {
        self.0.publish(r, id, payload, at, now)
    }

    fn take_due(
        &self,
        r: &str,
        now: i64,
        limit: usize,
    ) -> Result<Vec<super::wire::QueuedMessage>, QueueError> {
        self.0.take_due(r, now, limit)
    }

    fn release(&self, _: &str, _: i64) -> Result<(), QueueError> {
        Err(QueueError::Database(anyhow::anyhow!("release refused")))
    }

    fn ack(&self, r: &str, id: &str, now: i64) -> Result<AckOutcome, QueueError> {
        self.0.ack(r, id, now)
    }

    fn redrive(&self, r: &str, id: &str, now: i64) -> Result<RedriveOutcome, QueueError> {
        self.0.redrive(r, id, now)
    }

    fn expire(&self, now: i64) -> Result<super::store::Expired, QueueError> {
        self.0.expire(now)
    }

    fn list(
        &self,
        r: Option<&str>,
        now: i64,
    ) -> Result<Vec<super::wire::RecipientState>, QueueError> {
        self.0.list(r, now)
    }
}

/// A stream whose opening release fails ends with an error frame and sends
/// nothing: a message is never sent from a state the store did not commit.
#[tokio::test]
async fn a_failed_release_ends_the_stream_before_any_send() {
    let (_tmp, store) = open_store();
    store
        .publish(ALICE, "m", json!(1), None, T0)
        .expect("publish");
    let clock = Arc::new(ManualClock(AtomicI64::new(T0)));
    let (_queue, conn) = served_on(Arc::new(ReleaseFails(store)), clock);
    let mut s = stream(&conn, ALICE).await;
    let ended = frame(&mut s).await;
    assert_eq!(ended["stream"], "error", "{ended}");
    assert!(ended.to_string().contains("release refused"), "{ended}");
}
