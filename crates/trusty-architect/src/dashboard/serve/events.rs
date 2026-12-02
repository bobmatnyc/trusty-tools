//! `dashboard_events`: the SSE `Broker` the server owns and the
//! `GET /api/events` stream.
//!
//! Why: a write by any process must reach open pages within a second
//! without the 2 s poll (ar-T76).
//! What: [`Broker`] keeps one bounded queue per client; a full queue is
//! replaced by one resync event (`{"coll": "*"}`), so a slow client never
//! blocks the others. While any client is connected one watcher thread
//! stats each collection every [`INTERVAL`] through a [`VersionSource`] and
//! publishes `{coll, id, version}` per changed document (version 0 =
//! deleted); the first pass is the baseline. [`stream`] writes the headers,
//! `retry: 3000` and `: open`, then one `data:` frame per event or a `: hb`
//! comment every [`HEARTBEAT`], until the client goes away.
//! Test: `api-events` (tests/dashboard_serve_parity.rs),
//! `broker_resyncs_a_full_queue` and `broker_scan_reports_changes`
//! (src/dashboard/serve/tests.rs).

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// `INTERVAL_S`.
pub const INTERVAL: Duration = Duration::from_millis(500);
/// `HEARTBEAT_S`.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// `QUEUE_MAX`.
pub const QUEUE_MAX: usize = 256;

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
    fn collections(&self) -> Vec<String>;
    /// `(mtime_ns, size, inode)` of the collection's file or directory.
    fn stamp(&self, coll: &str) -> Option<(i128, u64, u64)>;
    /// `{id: version}`; `Err` for a half-written file (retried next pass).
    ///
    /// # Errors
    /// The collection could not be read.
    fn versions(&self, coll: &str) -> Result<BTreeMap<String, i64>, String>;
}

/// The scan state: `{coll: (stamp, {id: version})}`.
pub type ScanState = BTreeMap<String, (Option<(i128, u64, u64)>, BTreeMap<String, i64>)>;

#[derive(Default)]
struct Queue {
    items: Mutex<VecDeque<Event>>,
    cv: Condvar,
}

/// The broker; cheap to clone.
#[derive(Clone)]
pub struct Broker {
    source: Arc<dyn VersionSource>,
    interval: Duration,
    subs: Arc<Mutex<Vec<Arc<Queue>>>>,
    stop: Arc<Mutex<Arc<AtomicBool>>>,
}

/// A subscription; dropping it does not unsubscribe (call [`Broker::unsubscribe`]).
pub struct Subscription(Arc<Queue>);

impl Broker {
    /// A broker over `source`.
    pub fn new(source: Arc<dyn VersionSource>, interval: Duration) -> Self {
        Self {
            source,
            interval,
            subs: Arc::default(),
            stop: Arc::new(Mutex::new(Arc::new(AtomicBool::new(true)))),
        }
    }

    /// `subscribe()`: a new queue; starts the watcher if none runs.
    pub fn subscribe(&self) -> Subscription {
        let q: Arc<Queue> = Arc::default();
        let mut subs = self.subs.lock().unwrap_or_else(|p| p.into_inner());
        subs.push(Arc::clone(&q));
        let mut stop = self.stop.lock().unwrap_or_else(|p| p.into_inner());
        if stop.load(Ordering::SeqCst) {
            let flag = Arc::new(AtomicBool::new(false));
            *stop = Arc::clone(&flag);
            let me = self.clone();
            std::thread::spawn(move || me.run(&flag));
        }
        Subscription(q)
    }

    /// `unsubscribe(q)`: the watcher stops when the last client leaves.
    pub fn unsubscribe(&self, sub: &Subscription) {
        let mut subs = self.subs.lock().unwrap_or_else(|p| p.into_inner());
        subs.retain(|q| !Arc::ptr_eq(q, &sub.0));
        if subs.is_empty() {
            let stop = self.stop.lock().unwrap_or_else(|p| p.into_inner());
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// `count()`.
    pub fn count(&self) -> usize {
        self.subs.lock().map_or(0, |s| s.len())
    }

    /// `publish(ev)`: a full queue is emptied and given one resync event.
    pub fn publish(&self, ev: &Event) {
        let subs = self.subs.lock().map(|s| s.clone()).unwrap_or_default();
        for q in subs {
            let mut items = q.items.lock().unwrap_or_else(|p| p.into_inner());
            if items.len() >= QUEUE_MAX {
                items.clear();
                items.push_back(Event::resync());
            } else {
                items.push_back(ev.clone());
            }
            q.cv.notify_all();
        }
    }

    /// `scan(state)`: the events since `state`; updates it.
    pub fn scan(&self, state: &mut ScanState) -> Vec<Event> {
        let mut out = Vec::new();
        for coll in self.source.collections() {
            let stamp = self.source.stamp(&coll);
            let old = state.get(&coll);
            if old.is_some_and(|o| o.0 == stamp) {
                continue;
            }
            let Ok(cur) = self.source.versions(&coll) else {
                continue;
            };
            if let Some((_, before)) = old {
                for (i, v) in &cur {
                    if before.get(i) != Some(v) {
                        out.push(Event {
                            coll: coll.clone(),
                            id: i.clone(),
                            version: *v,
                        });
                    }
                }
                for i in before.keys().filter(|i| !cur.contains_key(*i)) {
                    out.push(Event {
                        coll: coll.clone(),
                        id: i.clone(),
                        version: 0,
                    });
                }
            }
            state.insert(coll, (stamp, cur));
        }
        out
    }

    fn run(&self, stop: &AtomicBool) {
        let mut state = ScanState::new();
        self.scan(&mut state);
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(self.interval);
            if stop.load(Ordering::SeqCst) {
                break;
            }
            for ev in self.scan(&mut state) {
                self.publish(&ev);
            }
        }
    }

    /// The next event for `sub`, or `None` after `timeout`.
    pub fn next(&self, sub: &Subscription, timeout: Duration) -> Option<Event> {
        let q = &sub.0;
        let mut items = q.items.lock().unwrap_or_else(|p| p.into_inner());
        if items.is_empty() {
            items =
                q.cv.wait_timeout(items, timeout)
                    .map(|r| r.0)
                    .unwrap_or_else(|p| p.into_inner().0);
        }
        items.pop_front()
    }
}

/// `stream(handler, broker)`: serves one client until it disconnects;
/// always unsubscribes. `head` is the status line with `Server` and `Date`.
pub(crate) fn stream(w: &mut impl Write, head: String, broker: &Broker, heartbeat: Duration) {
    let sub = broker.subscribe();
    let res = (|| -> io::Result<()> {
        let mut h = head;
        h.push_str("Content-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n");
        w.write_all(h.as_bytes())?;
        w.write_all(b"retry: 3000\n: open\n\n")?;
        w.flush()?;
        loop {
            let data = broker
                .next(&sub, heartbeat)
                .map_or_else(|| b": hb\n\n".to_vec(), |ev| ev.frame());
            w.write_all(&data)?;
            w.flush()?;
        }
    })();
    if let Err(e) = res {
        tracing::debug!("events client left: {e}");
    }
    broker.unsubscribe(&sub);
}
