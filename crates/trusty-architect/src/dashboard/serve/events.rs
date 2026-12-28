//! `dashboard_events`: the SSE `Broker` and the route `GET /api/events`.
//!
//! Why: a write by any process must reach open pages within a second
//! without the 2 s poll.
//! What: [`Broker`] keeps one bounded queue per client; a full queue is
//! replaced by one resync event (`{"coll": "*"}`), so a slow client never
//! blocks the others. While any client is connected one watcher thread
//! stats each collection every [`INTERVAL`] through a [`VersionSource`] and
//! publishes `{coll, id, version}` per changed document (version 0 =
//! deleted). The first client's baseline is read before its stream opens, so
//! a write after the opening frames is always reported. [`stream`] answers
//! the route with the opening frames ([`OPENING`]) and leaves an
//! [`EventStream`] on the response; the host that owns the connection sends
//! one [`Event::frame`] per event and [`HEARTBEAT_FRAME`] after each
//! [`HEARTBEAT`] of silence. Waiting on an [`EventStream`] is a `poll` with a
//! waker, so no thread blocks per client.
//! A scan that fails [`FAIL_LIMIT`] times in a row ends every stream (the
//! page falls back to its poll), and a baseline that cannot be read refuses
//! the stream with a 503 (#13508).
//! Test: `src/dashboard/serve/events_tests.rs`, `broker_resyncs_a_full_queue`
//! and `broker_scan_reports_changes` (src/dashboard/serve/tests.rs), the
//! `api-events*` goldens of `dashboard_serve_matches_python_goldens`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::ctx::{Ctx, Res};

/// `INTERVAL_S`.
pub const INTERVAL: Duration = Duration::from_millis(500);
/// `HEARTBEAT_S`.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// The comment a silent stream carries every [`HEARTBEAT`].
pub const HEARTBEAT_FRAME: &[u8] = b": hb\n\n";
/// The frames every stream opens with.
pub(crate) const OPENING: &[u8] = b"retry: 3000\n: open\n\n";
/// `QUEUE_MAX`.
pub const QUEUE_MAX: usize = 256;
/// Failed scans in a row that end the streams.
pub(crate) const FAIL_LIMIT: u32 = 4;
/// Reads of a baseline before the stream is refused: a writer may be caught
/// halfway through a file.
const BASELINE_TRIES: u32 = 3;
/// The pause between two baseline reads.
const BASELINE_RETRY: Duration = Duration::from_millis(100);
/// A stamp this young is read again on the next pass: a second write inside
/// one tick of the filesystem's clock leaves the stamp unchanged.
const SETTLE_NS: i128 = 1_000_000_000;

/// The guard of `m`, poisoned or not: every value here stays valid when a
/// holder panics.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One change: collection, document id, version (0 = deleted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Collection, or `*` for a resync.
    pub coll: String,
    /// Document id.
    pub id: String,
    /// New version; 0 when deleted.
    pub version: i64,
}

impl Event {
    fn resync() -> Self {
        Self {
            coll: "*".into(),
            id: String::new(),
            version: 0,
        }
    }

    /// `frame(ev)`: `data: {"coll":..,"id":..,"version":..}` and a blank line.
    pub fn frame(&self) -> Vec<u8> {
        let mut s = String::from("data: {\"coll\":");
        crate::pyval::json_str(&self.coll, true, &mut s);
        s.push_str(",\"id\":");
        crate::pyval::json_str(&self.id, true, &mut s);
        s.push_str(&format!(",\"version\":{}}}\n\n", self.version));
        s.into_bytes()
    }
}

/// What the watcher reads: the store's collections, a change stamp per
/// collection, and the versions in one.
pub trait VersionSource: Send + Sync {
    /// `store.collections()`.
    ///
    /// # Errors
    /// The store could not be listed.
    // #13508: an unlisted store must not read as an empty one.
    fn collections(&self) -> Result<Vec<String>, String>;
    /// `(mtime_ns, size, inode)` of the collection's file or directory.
    fn stamp(&self, coll: &str) -> Option<(i128, u64, u64)>;
    /// `{id: version}`; `Err` for a half-written file (retried next pass).
    ///
    /// # Errors
    /// The collection could not be read.
    fn versions(&self, coll: &str) -> Result<BTreeMap<String, i64>, String>;
    /// Called before the events of `coll` are published. Drops what a read of
    /// `coll` could answer stale, and nothing of another collection.
    // #13508: the page reads once per event, not on a 2 s poll.
    fn refresh(&self, _coll: &str) {}
}

/// One collection as the last pass read it.
struct Seen {
    stamp: Option<(i128, u64, u64)>,
    /// The stamp was older than [`SETTLE_NS`] when it was taken.
    settled: bool,
    versions: BTreeMap<String, i64>,
}

/// What the passes so far have read.
#[derive(Default)]
pub struct ScanState {
    colls: BTreeMap<String, Seen>,
    /// A whole pass succeeded: a collection not seen before is new.
    primed: bool,
    failure: Option<String>,
}

impl ScanState {
    /// The state before the baseline pass.
    pub fn new() -> Self {
        Self::default()
    }

    /// Why the last pass was incomplete; `None` when it read everything.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }
}

/// Why no stream was opened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The store could not be read for the baseline.
    #[error("the store could not be scanned: {0}")]
    Scan(String),
    /// The watcher thread could not start.
    #[error("the watcher thread could not start: {0}")]
    Thread(String),
    /// [`Broker::close`] was called.
    #[error("the server is shutting down")]
    Closed,
}

#[derive(Default)]
struct QueueState {
    items: VecDeque<Event>,
    done: bool,
    waker: Option<Waker>,
}

/// One client's events.
#[derive(Default)]
struct Queue(Mutex<QueueState>);

impl Queue {
    /// Changes the queue, then wakes its reader outside the lock.
    fn change(&self, f: impl FnOnce(&mut QueueState)) {
        let waker = {
            let mut st = lock(&self.0);
            f(&mut st);
            st.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn push(&self, ev: &Event) {
        self.change(|st| {
            if st.items.len() >= QUEUE_MAX {
                st.items.clear();
                st.items.push_back(Event::resync());
            } else {
                st.items.push_back(ev.clone());
            }
        });
    }

    fn finish(&self) {
        self.change(|st| st.done = true);
    }
}

/// One watcher thread's stop flag; a stop ends its sleep at once.
#[derive(Default)]
struct Watch {
    stopped: Mutex<bool>,
    cv: Condvar,
}

impl Watch {
    fn stop(&self) {
        *lock(&self.stopped) = true;
        self.cv.notify_all();
    }

    /// Sleeps up to `d`; `true` when stopped.
    fn wait(&self, d: Duration) -> bool {
        let guard = lock(&self.stopped);
        let (stopped, _) = self
            .cv
            .wait_timeout_while(guard, d, |s| !*s)
            .unwrap_or_else(|p| p.into_inner());
        *stopped
    }
}

#[derive(Default)]
struct Inner {
    subs: Vec<Arc<Queue>>,
    /// The running watcher; `None` while no client is connected.
    watch: Option<Arc<Watch>>,
    closed: bool,
}

/// The broker; cheap to clone.
///
/// Why: one scan of the store serves every open page.
/// What: `inner` is held only for list edits, so dropping an
/// [`EventStream`] on an async worker never waits for a scan; `start`
/// serialises [`Broker::subscribe`], which reads the store.
/// Test: `src/dashboard/serve/events_tests.rs`.
#[derive(Clone)]
pub struct Broker {
    source: Arc<dyn VersionSource>,
    interval: Duration,
    inner: Arc<Mutex<Inner>>,
    start: Arc<Mutex<()>>,
}

/// One client's subscription; dropping it unsubscribes.
pub struct EventStream {
    broker: Broker,
    queue: Arc<Queue>,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream").finish_non_exhaustive()
    }
}

impl EventStream {
    /// The next event; `Ready(None)` when the stream is over.
    ///
    /// What: never blocks. One reader at a time: the last waker given wins.
    /// Test: `broker_resyncs_a_full_queue`, `close_ends_open_streams_and_refuses_new_ones`.
    pub fn poll_event(&self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        let mut st = lock(&self.queue.0);
        if let Some(ev) = st.items.pop_front() {
            return Poll::Ready(Some(ev));
        }
        if st.done {
            return Poll::Ready(None);
        }
        st.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.broker.unsubscribe(&self.queue);
    }
}

/// Ends the streams of a watcher that exits by itself, a panic included: a
/// stream nobody feeds must not stay open (#13508).
struct EndWatch<'a> {
    broker: &'a Broker,
    watch: &'a Arc<Watch>,
}

impl Drop for EndWatch<'_> {
    fn drop(&mut self) {
        self.broker.end(self.watch);
    }
}

impl Broker {
    /// A broker over `source`.
    pub fn new(source: Arc<dyn VersionSource>, interval: Duration) -> Self {
        Self {
            source,
            interval,
            inner: Arc::default(),
            start: Arc::default(),
        }
    }

    /// `subscribe()`: a new queue; reads the baseline and starts the watcher
    /// if none runs. Blocks on the store: call it off the async executor.
    ///
    /// # Errors
    /// The baseline could not be read, the thread could not start, or
    /// [`Broker::close`] was called.
    pub fn subscribe(&self) -> Result<EventStream, StreamError> {
        let _one = lock(&self.start);
        let queue: Arc<Queue> = Arc::default();
        {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return Err(StreamError::Closed);
            }
            if inner.watch.is_some() {
                inner.subs.push(Arc::clone(&queue));
                return Ok(self.stream(queue));
            }
        }
        // Not under `inner`: an unsubscribe must not wait for the store.
        let state = self.baseline()?;
        let mut inner = lock(&self.inner);
        if inner.closed {
            return Err(StreamError::Closed);
        }
        let watch: Arc<Watch> = Arc::default();
        let (me, mine) = (self.clone(), Arc::clone(&watch));
        std::thread::Builder::new()
            .name("dashboard-events".into())
            .spawn(move || me.run(&mine, state))
            .map_err(|e| StreamError::Thread(e.to_string()))?;
        inner.watch = Some(watch);
        inner.subs.push(Arc::clone(&queue));
        Ok(self.stream(queue))
    }

    fn stream(&self, queue: Arc<Queue>) -> EventStream {
        EventStream {
            broker: self.clone(),
            queue,
        }
    }

    fn baseline(&self) -> Result<ScanState, StreamError> {
        let mut state = ScanState::new();
        for attempt in 0..BASELINE_TRIES {
            if attempt > 0 {
                std::thread::sleep(BASELINE_RETRY);
            }
            self.scan(&mut state);
            if state.failure.is_none() {
                return Ok(state);
            }
        }
        Err(StreamError::Scan(state.failure.unwrap_or_default()))
    }

    /// `unsubscribe(q)`: the watcher stops when the last client leaves.
    fn unsubscribe(&self, queue: &Arc<Queue>) {
        let mut inner = lock(&self.inner);
        inner.subs.retain(|q| !Arc::ptr_eq(q, queue));
        if inner.subs.is_empty()
            && let Some(w) = inner.watch.take()
        {
            w.stop();
        }
    }

    /// Ends every stream and refuses new ones: the server is shutting down.
    /// Never blocks on the store.
    pub fn close(&self) {
        let (subs, watch) = {
            let mut inner = lock(&self.inner);
            inner.closed = true;
            (std::mem::take(&mut inner.subs), inner.watch.take())
        };
        if let Some(w) = watch {
            w.stop();
        }
        for q in subs {
            q.finish();
        }
    }

    /// Ends the streams `watch` feeds, unless it was stopped or replaced.
    fn end(&self, watch: &Arc<Watch>) {
        let subs = {
            let mut inner = lock(&self.inner);
            if !inner.watch.as_ref().is_some_and(|w| Arc::ptr_eq(w, watch)) {
                return;
            }
            inner.watch = None;
            std::mem::take(&mut inner.subs)
        };
        for q in subs {
            q.finish();
        }
    }

    /// `count()`.
    pub fn count(&self) -> usize {
        lock(&self.inner).subs.len()
    }

    /// `publish(ev)`: a full queue is emptied and given one resync event.
    pub fn publish(&self, ev: &Event) {
        let subs = lock(&self.inner).subs.clone();
        for q in subs {
            q.push(ev);
        }
    }

    /// `scan(state)`: the events since `state`; updates it.
    ///
    /// What: the first complete pass is the baseline and its events are to be
    /// dropped. After it a new collection reports every document, and one
    /// that is gone reports each as deleted. What could not be read is in
    /// [`ScanState::failure`], keeps its old state and is tried again.
    /// Test: `broker_scan_reports_changes`,
    /// `scan_reports_new_and_vanished_collections`,
    /// `an_unlisted_store_is_a_failure_not_a_deletion`,
    /// `a_second_write_under_one_fresh_stamp_is_reported`.
    pub fn scan(&self, state: &mut ScanState) -> Vec<Event> {
        let mut out = Vec::new();
        state.failure = None;
        let colls = match self.source.collections() {
            Ok(c) => c,
            Err(e) => {
                state.failure = Some(e);
                return out;
            }
        };
        for coll in &colls {
            let stamp = self.source.stamp(coll);
            let seen = state.colls.get(coll);
            if seen.is_some_and(|s| s.settled && s.stamp == stamp) {
                continue;
            }
            // A stamp that cannot be read is never settled.
            let settled = stamp.is_some_and(|s| !(0..=SETTLE_NS).contains(&(now_ns() - s.0)));
            let versions = match self.source.versions(coll) {
                Ok(v) => v,
                Err(e) => {
                    state.failure = Some(format!("{coll}: {e}"));
                    continue;
                }
            };
            match seen {
                Some(s) => diff(coll, &s.versions, &versions, &mut out),
                // #13508: a collection born after the baseline is a change.
                None if state.primed => diff(coll, &BTreeMap::new(), &versions, &mut out),
                None => {}
            }
            let seen = Seen {
                stamp,
                settled,
                versions,
            };
            state.colls.insert(coll.clone(), seen);
        }
        // #13508: the last document's delete unlists its collection.
        state.colls.retain(|coll, seen| {
            let listed = colls.contains(coll);
            if !listed {
                diff(coll, &seen.versions, &BTreeMap::new(), &mut out);
            }
            listed
        });
        state.primed |= state.failure.is_none();
        out
    }

    fn run(&self, watch: &Arc<Watch>, mut state: ScanState) {
        let _end = EndWatch {
            broker: self,
            watch,
        };
        let mut failed = 0;
        while !watch.wait(self.interval) {
            let events = self.scan(&mut state);
            // #13508: the collections that changed, each once.
            let changed: BTreeSet<&str> = events.iter().map(|ev| ev.coll.as_str()).collect();
            for coll in changed {
                self.source.refresh(coll);
            }
            for ev in &events {
                self.publish(ev);
            }
            let Some(why) = state.failure() else {
                failed = 0;
                continue;
            };
            failed += 1;
            if failed == 1 {
                tracing::warn!("dashboard events: a store scan failed: {why}");
            }
            if failed >= FAIL_LIMIT {
                tracing::error!(
                    "dashboard events: {failed} store scans failed in a row, ending the \
                     streams: {why}"
                );
                return;
            }
        }
    }
}

/// The wall clock in nanoseconds, as file stamps are.
fn now_ns() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
}

/// Appends the events that turn `before` into `after`.
fn diff(
    coll: &str,
    before: &BTreeMap<String, i64>,
    after: &BTreeMap<String, i64>,
    out: &mut Vec<Event>,
) {
    let ev = |id: &String, version| Event {
        coll: coll.to_owned(),
        id: id.clone(),
        version,
    };
    let changed = after.iter().filter(|(i, v)| before.get(*i) != Some(*v));
    out.extend(changed.map(|(i, v)| ev(i, *v)));
    let gone = before.keys().filter(|i| !after.contains_key(*i));
    out.extend(gone.map(|i| ev(i, 0)));
}

/// `GET /api/events`: the stream's head and opening frames.
///
/// Why: this crate opens no socket, so it answers the head through the same
/// route table as every other path and hands the open part to the host.
/// What: `GET` subscribes and leaves the [`EventStream`] on the response
/// ([`super::DashResponse::take_events`]); any other method is 405
/// `GET only`; a stream that cannot start is 503 `unavailable` and a warning.
/// Test: the `api-events*` goldens, `a_store_that_cannot_be_scanned_refuses_the_stream`.
// #13508: the route answered 404 until the console could hold the stream.
pub(super) fn stream(cx: &mut Ctx) -> Res {
    if cx.method() != "GET" {
        return cx.err(405, "method_not_allowed", "GET only");
    }
    match cx.st.events.subscribe() {
        Ok(events) => {
            let headers: [(&str, String); 4] = [
                ("Content-Type", "text/event-stream; charset=utf-8".into()),
                ("Cache-Control", "no-store".into()),
                ("X-Accel-Buffering", "no".into()),
                ("Connection", "close".into()),
            ];
            cx.conn.respond(200, &headers, OPENING)?;
            cx.conn.events = Some(events);
            Ok(())
        }
        Err(e) => {
            tracing::warn!("dashboard events: no stream opened: {e}");
            cx.err(503, "unavailable", &format!("no event stream: {e}"))
        }
    }
}
