//! The SSE broker and `GET /api/events` through [`Dashboard::handle`] (#13508).
//!
//! Every wait is on the stream's own waker or on a condition, bounded by
//! [`LIMIT`]; no test sleeps for a fixed time to let something happen.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::events::{Broker, Event, EventStream, QUEUE_MAX, ScanState, StreamError, VersionSource};
use super::list_memo_tests::{ListViews, items, options};
use super::{DashRequest, DashResponse, Dashboard};
use crate::dashboard::store::py::PyStore;
use crate::pyjson_load::PyValue;

/// The bound on every wait.
const LIMIT: Duration = Duration::from_secs(10);
/// A watcher that never scans by itself while a test runs.
const NEVER: Duration = Duration::from_secs(3600);
const FAST: Duration = Duration::from_millis(5);

type Docs = BTreeMap<String, i64>;
type Colls = BTreeMap<String, (i128, Result<Docs, String>)>;

/// A store in memory: `{coll: (stamp, versions)}`, or why it cannot be listed.
struct Src {
    colls: Mutex<Result<Colls, String>>,
    panics: AtomicBool,
}

impl VersionSource for Src {
    fn collections(&self) -> Result<Vec<String>, String> {
        assert!(!self.panics.load(Ordering::SeqCst), "the source panics");
        let colls = self.colls.lock().expect("lock");
        colls
            .as_ref()
            .map(|c| c.keys().cloned().collect())
            .map_err(Clone::clone)
    }
    fn stamp(&self, coll: &str) -> Option<(i128, u64, u64)> {
        let colls = self.colls.lock().expect("lock");
        Some((colls.as_ref().ok()?.get(coll)?.0, 0, 0))
    }
    fn versions(&self, coll: &str) -> Result<Docs, String> {
        let colls = self.colls.lock().expect("lock");
        colls.as_ref().map_err(Clone::clone)?[coll].1.clone()
    }
}

impl Src {
    /// A store with `items/D01` at version 1.
    fn new() -> Arc<Self> {
        let src = Arc::new(Self {
            colls: Mutex::new(Ok(BTreeMap::new())),
            panics: AtomicBool::new(false),
        });
        src.put("items", 1, &[("D01", 1)]);
        src
    }

    fn put(&self, coll: &str, stamp: i128, docs: &[(&str, i64)]) {
        let docs = docs.iter().map(|(i, v)| ((*i).to_owned(), *v)).collect();
        self.set(coll, stamp, Ok(docs));
    }

    fn set(&self, coll: &str, stamp: i128, docs: Result<Docs, String>) {
        let mut colls = self.colls.lock().expect("lock");
        colls
            .as_mut()
            .expect("a listed store")
            .insert(coll.to_owned(), (stamp, docs));
    }

    fn broker(self: &Arc<Self>, interval: Duration) -> Broker {
        Broker::new(Arc::clone(self) as Arc<dyn VersionSource>, interval)
    }
}

fn ev(coll: &str, id: &str, version: i64) -> Event {
    Event {
        coll: coll.into(),
        id: id.into(),
        version,
    }
}

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// The stream's next event, `None` at its end; parks on the stream's waker.
fn next(stream: &EventStream) -> Option<Event> {
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let end = Instant::now() + LIMIT;
    loop {
        if let Poll::Ready(got) = stream.poll_event(&mut cx) {
            return got;
        }
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the stream neither spoke nor ended");
        std::thread::park_timeout(left);
    }
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(FAST);
    }
}

#[test]
fn scan_reports_new_and_vanished_collections() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let mut st = ScanState::new();
    assert!(b.scan(&mut st).is_empty(), "the baseline");
    src.put("notes", 1, &[("N1", 3)]);
    assert_eq!(b.scan(&mut st), vec![ev("notes", "N1", 3)]);
    if let Ok(colls) = src.colls.lock().expect("lock").as_mut() {
        colls.remove("notes");
    }
    assert_eq!(b.scan(&mut st), vec![ev("notes", "N1", 0)]);
    assert!(b.scan(&mut st).is_empty(), "reported once");
}

#[test]
fn an_unlisted_store_is_a_failure_not_a_deletion() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let mut st = ScanState::new();
    b.scan(&mut st);
    let good = std::mem::replace(&mut *src.colls.lock().expect("lock"), Err("gone".into()));
    assert!(b.scan(&mut st).is_empty(), "no document reads as deleted");
    assert_eq!(st.failure(), Some("gone"));
    *src.colls.lock().expect("lock") = good;
    assert!(b.scan(&mut st).is_empty(), "nothing changed");
    assert_eq!(st.failure(), None);
}

/// Two writes inside one tick of the filesystem's clock share a stamp.
#[test]
fn a_second_write_under_one_fresh_stamp_is_reported() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let mut st = ScanState::new();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock");
    let stamp = i128::try_from(now.as_nanos()).expect("fits");
    src.put("items", stamp, &[("D01", 1)]);
    b.scan(&mut st);
    src.put("items", stamp, &[("D01", 2)]);
    assert_eq!(b.scan(&mut st), vec![ev("items", "D01", 2)]);
}

/// Item 7: a store that stays unreadable ends the stream, so the page knows;
/// a new stream is refused until the store reads again.
#[test]
fn a_failing_scan_ends_the_streams() {
    let src = Src::new();
    let b = src.broker(FAST);
    let stream = b.subscribe().expect("a stream");
    src.set("items", 2, Err("half a file".into()));
    assert_eq!(next(&stream), None, "the stream ends");
    assert_eq!(b.count(), 0);
    let refused = b.subscribe().map(|_| ());
    assert_eq!(
        refused,
        Err(StreamError::Scan("items: half a file".into())),
        "no silent stream over a broken store"
    );
    src.put("items", 3, &[("D01", 2)]);
    let stream = b.subscribe().expect("the store reads again");
    src.put("items", 4, &[("D01", 3)]);
    assert_eq!(next(&stream), Some(ev("items", "D01", 3)));
}

#[test]
fn a_panicking_source_ends_the_streams() {
    let src = Src::new();
    let b = src.broker(FAST);
    let stream = b.subscribe().expect("a stream");
    src.panics.store(true, Ordering::SeqCst);
    assert_eq!(next(&stream), None);
    assert_eq!(b.count(), 0);
}

/// The watcher thread holds the source, so the reference count says when it
/// is gone. The scan interval is an hour: a stop must end the sleep.
#[test]
fn the_last_client_to_leave_stops_the_watcher() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let idle = Arc::strong_count(&src);
    for _ in 0..20 {
        let first = b.subscribe().expect("a stream");
        let second = b.subscribe().expect("a stream");
        assert_eq!(b.count(), 2);
        drop(first);
        assert_eq!(b.count(), 1);
        drop(second);
        assert_eq!(b.count(), 0);
        wait_for("the watcher thread to exit", || {
            Arc::strong_count(&src) == idle
        });
    }
}

#[test]
fn close_ends_open_streams_and_refuses_new_ones() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let idle = Arc::strong_count(&src);
    let stream = b.subscribe().expect("a stream");
    b.close();
    assert_eq!(next(&stream), None);
    assert_eq!(b.subscribe().map(|_| ()), Err(StreamError::Closed));
    drop(stream);
    wait_for("the watcher thread to exit", || {
        Arc::strong_count(&src) == idle
    });
}

/// A client that reads nothing costs the others nothing and finds one resync.
#[test]
fn a_stalled_client_never_holds_up_another() {
    let src = Src::new();
    let b = src.broker(NEVER);
    let stalled = b.subscribe().expect("a stream");
    let live = b.subscribe().expect("a stream");
    let total = i64::try_from(QUEUE_MAX).expect("fits") * 3;
    for v in 1..=total {
        b.publish(&ev("items", "D01", v));
        assert_eq!(next(&live), Some(ev("items", "D01", v)));
    }
    assert_eq!(next(&stalled).map(|e| e.coll), Some("*".into()));
}

/// One `GET /api/events` through the handler.
fn open(dash: &Dashboard) -> DashResponse {
    let req = DashRequest {
        method: "GET".into(),
        target: "/api/events".into(),
        headers: vec![("Host".into(), "127.0.0.1:7890".into())],
    };
    dash.handle(req, Vec::new())
}

fn dashboard(tree: &Path) -> Dashboard {
    items(tree, 1, 0);
    // A directory no route can serve must not break the scan.
    let odd = tree.join("store/not a collection");
    std::fs::create_dir_all(&odd).expect("mkdir");
    std::fs::write(odd.join("x.json"), "{").expect("write");
    Dashboard::new(options(tree), Arc::new(ListViews::default())).expect("handler builds")
}

/// Fails before #13508, where the route answered 404: the real store, a file
/// another process could have written, and the one second the page is promised.
#[test]
fn a_write_wakes_the_stream_the_handler_returns() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dash = dashboard(tmp.path());
    let mut resp = open(&dash);
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(resp.body, b"retry: 3000\n: open\n\n");
    let stream = resp.take_events().expect("an open stream");
    assert_eq!(dash.event_clients(), 1);

    let dir = tmp.path().join("store/items");
    let written = Instant::now();
    std::fs::write(dir.join(".z9.tmp"), r#"{"version": 7, "title": "z"}"#).expect("write");
    std::fs::rename(dir.join(".z9.tmp"), dir.join("z9.json")).expect("rename");
    assert_eq!(next(&stream), Some(ev("items", "z9", 7)));
    let took = written.elapsed();
    assert!(took < Duration::from_secs(1), "the event took {took:?}");

    drop((resp, stream));
    assert_eq!(dash.event_clients(), 0);
}

#[test]
fn a_store_that_cannot_be_scanned_refuses_the_stream() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dash = dashboard(tmp.path());
    std::fs::write(tmp.path().join("store/items/bad.json"), "{\"version\":").expect("write");
    let mut resp = open(&dash);
    let body = String::from_utf8_lossy(&resp.body).into_owned();
    assert_eq!(resp.status, 503, "{body}");
    assert!(body.contains("could not be scanned"), "{body}");
    assert!(resp.take_events().is_none());
    assert_eq!(dash.event_clients(), 0);

    std::fs::remove_dir_all(tmp.path().join("store")).expect("rm");
    assert_eq!(
        open(&dash).status,
        503,
        "a missing store is not an empty one"
    );
}

/// A dashboard over settled `items` and `sessions`, so each list is memoised.
fn two_collections(tree: &Path) -> Dashboard {
    let dash = dashboard(tree);
    let sessions = tree.join("store/sessions");
    std::fs::create_dir_all(&sessions).expect("mkdir");
    std::fs::write(sessions.join("S1.json"), r#"{"version": 1}"#).expect("write");
    settle(&sessions);
    settle(&tree.join("store/items"));
    dash
}

/// Sets `dir`'s mtime a minute back.
fn settle(dir: &Path) {
    let past = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(dir)
        .and_then(|f| f.set_modified(past))
        .expect("set mtime");
}

/// The shared list read of `coll`, as the routes do it.
fn ids(store: &PyStore, coll: &str) -> Vec<String> {
    let (docs, _) = store
        .list_docs_shared_gen(&PyValue::Str(coll.into()), None, None, false, None)
        .expect("a readable collection");
    docs.iter().map(|d| d.id.clone()).collect()
}

/// The generation of `coll`'s memoised list, `None` when none is held.
fn held(store: &PyStore, coll: &str) -> Option<u64> {
    store
        .list_generation(&PyValue::Str(coll.into()))
        .expect("a readable collection")
}

/// `sessions/S2` at version 1, written as another process writes it.
fn write_session(tree: &Path) {
    let dir = tree.join("store/sessions");
    std::fs::write(dir.join(".S2.tmp"), r#"{"version": 1}"#).expect("write");
    std::fs::rename(dir.join(".S2.tmp"), dir.join("S2.json")).expect("rename");
}

/// Fails when a watcher pass drops every memo: `items` then holds none.
#[test]
fn a_change_in_one_collection_keeps_the_others_memo() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dash = two_collections(tmp.path());
    let store = &dash.state.store;
    let stream = open(&dash).take_events().expect("an open stream");
    ids(store, "items");
    assert_eq!(ids(store, "sessions"), ["S1"]);
    let items = held(store, "items");
    assert!(items.is_some(), "a settled list is memoised");
    assert!(held(store, "sessions").is_some());

    write_session(tmp.path());
    assert_eq!(next(&stream), Some(ev("sessions", "S2", 1)));
    assert_eq!(ids(store, "sessions"), ["S1", "S2"], "a stale answer");
    assert_eq!(held(store, "items"), items, "the items memo was dropped");
}

/// Fails when a watcher pass discards every scan in progress: the `items`
/// scan, held at a document that is a pipe, then stores nothing.
#[test]
fn a_change_in_one_collection_keeps_the_others_scan() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dash = two_collections(tmp.path());
    let store = &dash.state.store;
    // A linked document changes without a trace in the directory's stamp, so
    // the watcher does not read `items` again.
    let doc = tmp.path().join("linked.json");
    std::fs::write(&doc, r#"{"version": 1}"#).expect("write");
    let items = tmp.path().join("store/items");
    std::os::unix::fs::symlink(&doc, items.join("linked.json")).expect("symlink");
    settle(&items);
    let stream = open(&dash).take_events().expect("an open stream");

    let pipe = tmp.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.expect("run mkfifo").success());
    std::fs::rename(&pipe, &doc).expect("rename");
    store.invalidate();
    assert_eq!(ids(store, "sessions"), ["S1"]);
    assert!(held(store, "sessions").is_some());

    std::thread::scope(|s| {
        let scan = s.spawn(|| ids(store, "items"));
        // Opening the pipe succeeds once the scan is reading it.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(std::fs::OpenOptions::new().write(true).open(doc)));
        let opened = rx.recv_timeout(LIMIT).expect("the scan reads the pipe");
        let mut writer = opened.expect("open the pipe");
        write_session(tmp.path());
        wait_for("the watcher to drop the sessions memo", || {
            held(store, "sessions").is_none()
        });
        writer.write_all(br#"{"version": 2}"#).expect("write");
        drop(writer);
        let read = scan.join().expect("the scan");
        assert!(read.contains(&"linked".to_owned()), "{read:?}");
    });
    assert!(held(store, "items").is_some(), "the items scan was dropped");
    assert_eq!(next(&stream), Some(ev("sessions", "S2", 1)));
    assert_eq!(ids(store, "sessions"), ["S1", "S2"], "a stale answer");
}
