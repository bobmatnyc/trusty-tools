//! Unit tests of the state the server owns: the media and viz caches, the
//! harness cache and the SSE broker.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use super::events::{Broker, Event, ScanState, VersionSource};
use super::{DiskSwr, HarnessCache, SwrCache};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{dumps, get};

fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

#[test]
fn swr_cache_serves_stale_and_invalidates() {
    let c: SwrCache<String, i64> = SwrCache::new(Duration::ZERO);
    let n = Arc::new(AtomicUsize::new(0));
    let build = |n: Arc<AtomicUsize>| move || Ok(n.fetch_add(1, Ordering::SeqCst) as i64);
    assert_eq!(c.get("k".into(), build(Arc::clone(&n))), Ok(0));
    // Stale at once (ttl 0): the old value comes back and one rebuild starts.
    assert_eq!(c.get("k".into(), build(Arc::clone(&n))), Ok(0));
    for _ in 0..200 {
        if n.load(Ordering::SeqCst) == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(n.load(Ordering::SeqCst), 2, "one background rebuild");
    c.invalidate();
    let got = c.get("k".into(), build(Arc::clone(&n)));
    assert_eq!(got, Ok(2), "after invalidate the next get builds inline");
    let failed: SwrCache<String, i64> = SwrCache::new(Duration::from_secs(30));
    assert!(failed.get("x".into(), || Err("boom".into())).is_err());
}

#[test]
fn disk_swr_builds_serves_and_persists() {
    let dir = tempfile::tempdir().expect("tempdir");
    let c = DiskSwr::with_times(Some(dir.path().to_owned()), 1000.0, 1000.0);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let compute: super::Compute = Arc::new(move |prev| {
        seen.lock().expect("lock").push(prev.is_some());
        Ok((PyValue::Dict(vec![("rows".into(), int(3))]), int(9)))
    });
    let schema = int(1);
    let v = c
        .get("viz/7", &schema, Arc::clone(&compute), true, None)
        .expect("built");
    assert_eq!(get(&v, "rows"), Some(&int(3)));
    let meta = get(&v, "meta").expect("meta");
    assert_eq!(get(meta, "cached"), Some(&PyValue::Bool(true)));
    assert_eq!(
        *calls.lock().expect("lock"),
        vec![false],
        "first build is full"
    );
    assert!(
        dir.path().join("viz_7.json").is_file(),
        "persisted under a safe name"
    );
    // A new cache over the same directory serves the persisted entry.
    let again = DiskSwr::with_times(Some(dir.path().to_owned()), 1000.0, 1000.0);
    let v = again
        .get("viz/7", &schema, compute, false, None)
        .expect("from disk");
    assert_eq!(get(&v, "rows"), Some(&int(3)));
    // A placeholder is served while a first build runs.
    let slow: super::Compute = Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(50));
        Ok((PyValue::List(Vec::new()), PyValue::Null))
    });
    let ph = PyValue::Dict(vec![("rows".into(), int(0))]);
    let v = DiskSwr::new(None)
        .get("t", &schema, slow, false, Some(&ph))
        .expect("placeholder");
    assert_eq!(
        dumps(&v, None, true),
        r#"{"rows": 0, "meta": {"age_s": null, "refreshing": true, "cached": false}}"#
    );
}

#[test]
fn harness_cache_swr_serves_then_refreshes() {
    let now = Arc::new(Mutex::new(1000.0_f64));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().expect("lock"))
    };
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let n = Arc::new(AtomicUsize::new(0));
    let build: super::harness_cache::HarnessBuild = {
        let n = Arc::clone(&n);
        let now = Arc::clone(&now);
        Arc::new(move || {
            let k = n.fetch_add(1, Ordering::SeqCst) as i64;
            let epoch = *now.lock().expect("lock") as i64;
            Ok(PyValue::Dict(vec![
                ("k".into(), int(k)),
                ("epoch".into(), int(epoch)),
            ]))
        })
    };
    let first = c.get(Arc::clone(&build), None).expect("inline build");
    assert_eq!(get(&first, "k"), Some(&int(0)));
    assert_eq!(
        get(&first, "meta"),
        None,
        "an inline build without a path carries no meta"
    );
    *now.lock().expect("lock") = 1010.0;
    let stale = c.get(Arc::clone(&build), None).expect("served stale");
    assert_eq!(
        get(&stale, "k"),
        Some(&int(0)),
        "expired: the held snapshot first"
    );
    for _ in 0..200 {
        let v = c.get(Arc::clone(&build), None).expect("get");
        if get(&v, "k") == Some(&int(1)) {
            assert_eq!(
                get(get(&v, "meta").expect("meta"), "cached"),
                Some(&PyValue::Bool(false))
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the background refresh never landed");
}

#[test]
fn harness_cache_marks_old_snapshots_stale() {
    let now = Arc::new(Mutex::new(5000.0_f64));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().expect("lock"))
    };
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let hang: super::harness_cache::HarnessBuild = Arc::new(|| {
        std::thread::sleep(Duration::from_millis(30));
        Err("hung".into())
    });
    let ok: super::harness_cache::HarnessBuild =
        Arc::new(|| Ok(PyValue::Dict(vec![("epoch".into(), int(5000))])));
    c.get(ok, None).expect("first");
    *now.lock().expect("lock") = 5100.0;
    let v = c.get(hang, None).expect("stale snapshot");
    let meta = get(&v, "meta").expect("meta");
    assert_eq!(get(meta, "stale"), Some(&PyValue::Bool(true)));
    assert_eq!(get(meta, "age_s"), Some(&int(100)));
}

struct Versions(Mutex<BTreeMap<String, i64>>, Mutex<i128>);

impl VersionSource for Versions {
    fn collections(&self) -> Result<Vec<String>, String> {
        Ok(vec!["items".into()])
    }
    fn stamp(&self, _coll: &str) -> Option<(i128, u64, u64)> {
        Some((*self.1.lock().expect("lock"), 0, 0))
    }
    fn versions(&self, _coll: &str) -> Result<BTreeMap<String, i64>, String> {
        Ok(self.0.lock().expect("lock").clone())
    }
}

#[test]
fn broker_scan_reports_changes() {
    let src = Arc::new(Versions(
        Mutex::new(BTreeMap::from([("D01".into(), 1), ("D02".into(), 1)])),
        Mutex::new(1),
    ));
    let b = Broker::new(
        Arc::clone(&src) as Arc<dyn VersionSource>,
        Duration::from_millis(10),
    );
    let mut st = ScanState::new();
    assert!(b.scan(&mut st).is_empty(), "the first pass is the baseline");
    assert!(b.scan(&mut st).is_empty(), "same stamp: nothing read");
    *src.0.lock().expect("lock") = BTreeMap::from([("D01".into(), 2), ("D03".into(), 1)]);
    *src.1.lock().expect("lock") = 2;
    let evs = b.scan(&mut st);
    let ev = |id: &str, v| Event {
        coll: "items".into(),
        id: id.into(),
        version: v,
    };
    assert_eq!(evs, vec![ev("D01", 2), ev("D03", 1), ev("D02", 0)]);
    assert_eq!(
        ev("D01", 2).frame(),
        b"data: {\"coll\":\"items\",\"id\":\"D01\",\"version\":2}\n\n"
    );
}

#[test]
fn broker_resyncs_a_full_queue() {
    let src = Arc::new(Versions(Mutex::new(BTreeMap::new()), Mutex::new(0)));
    let b = Broker::new(src, Duration::from_millis(10));
    let sub = b.subscribe().expect("a stream");
    assert_eq!(b.count(), 1);
    for i in 0..=super::events::QUEUE_MAX {
        b.publish(&Event {
            coll: "c".into(),
            id: i.to_string(),
            version: 1,
        });
    }
    // #13508: the stream is polled; nothing blocks on it.
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(Some(first)) = sub.poll_event(&mut cx) else {
        panic!("an event");
    };
    assert_eq!(first.coll, "*", "a full queue becomes one resync event");
    assert_eq!(sub.poll_event(&mut cx), Poll::Pending);
    drop(sub);
    assert_eq!(b.count(), 0);
}

#[test]
fn with_age_and_zero_wait_serve_the_last_good_map() {
    use super::harness_cache::with_age;
    let snap = PyValue::Dict(vec![("epoch".into(), int(100))]);
    assert_eq!(
        dumps(&with_age(&snap, 190.0), None, true),
        r#"{"epoch": 100, "meta": {"age_s": 90, "stale": true}}"#
    );
    assert_eq!(with_age(&int(3), 1.0), int(3));
    let now = Arc::new(Mutex::new(0.0_f64));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().expect("lock"))
    };
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let ok: super::harness_cache::HarnessBuild =
        Arc::new(|| Ok(PyValue::Dict(vec![("epoch".into(), int(0))])));
    c.get(ok, None).expect("first");
    *now.lock().expect("lock") = 500.0;
    let slow: super::harness_cache::HarnessBuild = Arc::new(|| {
        std::thread::sleep(Duration::from_millis(400));
        Ok(PyValue::Dict(vec![("epoch".into(), int(500))]))
    });
    let t0 = std::time::Instant::now();
    let v = c.get(slow, Some(Duration::ZERO)).expect("served at once");
    assert!(
        t0.elapsed() < Duration::from_millis(300),
        "a zero wait never waits"
    );
    assert_eq!(get(&v, "epoch"), Some(&int(0)), "the last good map");
}

/// A clock the test moves by hand.
fn hand_clock(start: f64) -> (Arc<Mutex<f64>>, Arc<dyn Fn() -> f64 + Send + Sync>) {
    let now = Arc::new(Mutex::new(start));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().expect("lock")) as Arc<dyn Fn() -> f64 + Send + Sync>
    };
    (now, clock)
}

/// A build that counts its calls and blocks until the test releases it,
/// then fails with `boom`.
fn gated_boom() -> (
    super::harness_cache::HarnessBuild,
    Arc<AtomicUsize>,
    std::sync::mpsc::Sender<()>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = Mutex::new(rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&calls);
    let build: super::harness_cache::HarnessBuild = Arc::new(move || {
        n.fetch_add(1, Ordering::SeqCst);
        let _ = rx
            .lock()
            .expect("lock")
            .recv_timeout(Duration::from_secs(5));
        Err("boom".into())
    });
    (build, calls, tx)
}

fn wait_calls(calls: &AtomicUsize, want: usize) {
    for _ in 0..200 {
        if calls.load(Ordering::SeqCst) >= want {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the rebuild never started");
}

// #12718: a failed rebuild names its error in the served meta and the last
// good snapshot stays served.
#[test]
fn harness_cache_failed_rebuild_reports_error_in_meta() {
    let (now, clock) = hand_clock(5000.0);
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let ok: super::harness_cache::HarnessBuild = Arc::new(|| {
        Ok(PyValue::Dict(vec![
            ("epoch".into(), int(5000)),
            ("k".into(), int(7)),
        ]))
    });
    c.get(ok, None).expect("first");
    *now.lock().expect("lock") = 5100.0;
    let boom: super::harness_cache::HarnessBuild = Arc::new(|| Err("boom".into()));
    let v = c.get(boom, None).expect("the old snapshot");
    assert_eq!(get(&v, "k"), Some(&int(7)), "the last good snapshot");
    let meta = get(&v, "meta").expect("meta");
    assert_eq!(get(meta, "error"), Some(&PyValue::Str("boom".into())));
    assert_eq!(get(meta, "last_ok_epoch"), Some(&int(5000)));
    assert!(
        matches!(get(meta, "build_s"), Some(PyValue::Float(_))),
        "build_s: {:?}",
        get(meta, "build_s")
    );
    assert_eq!(get(meta, "refreshing"), Some(&PyValue::Bool(false)));
}

// #12718: a restored snapshot 2000 minutes old is stale, starts a rebuild at
// once, and its `refreshing` follows the real build.
#[test]
fn harness_cache_restores_old_snapshot_as_stale() {
    let t = 1_000_000.0;
    let old = t - 2000.0 * 60.0;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("harness.json");
    let snap = PyValue::Dict(vec![
        ("at".into(), PyValue::Float(old)),
        (
            "val".into(),
            PyValue::Dict(vec![
                ("epoch".into(), int(old as i64)),
                ("k".into(), PyValue::Str("disk".into())),
                (
                    "meta".into(),
                    PyValue::Dict(vec![("refreshing".into(), PyValue::Bool(false))]),
                ),
            ]),
        ),
    ]);
    std::fs::write(&path, crate::pyval::dumps_compact(&snap)).expect("write");
    let (_now, clock) = hand_clock(t);
    let c = HarnessCache::with_clock(4.0, true, Some(path), clock);
    let (build, calls, release) = gated_boom();
    let v = c
        .get(Arc::clone(&build), Some(Duration::ZERO))
        .expect("restored");
    assert_eq!(get(&v, "k"), Some(&PyValue::Str("disk".into())));
    let meta = get(&v, "meta").expect("meta");
    assert_eq!(get(meta, "stale"), Some(&PyValue::Bool(true)));
    assert_eq!(get(meta, "refreshing"), Some(&PyValue::Bool(true)));
    wait_calls(&calls, 1);
    // Release once this `get` waits on the running build, so it starts none.
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        release.send(()).expect("release");
    });
    let v = c.get(build, None).expect("after the failed rebuild");
    releaser.join().expect("releaser");
    let meta = get(&v, "meta").expect("meta");
    assert_eq!(get(meta, "stale"), Some(&PyValue::Bool(true)));
    assert_eq!(get(meta, "refreshing"), Some(&PyValue::Bool(false)));
    assert_eq!(get(meta, "error"), Some(&PyValue::Str("boom".into())));
    assert_eq!(get(meta, "last_ok_epoch"), Some(&int(old as i64)));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one rebuild, not two");
}

// #12718: an overdue rebuild is reported, never replaced by a second one.
#[test]
fn harness_cache_never_stacks_rebuilds() {
    let (now, clock) = hand_clock(0.0);
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let ok: super::harness_cache::HarnessBuild =
        Arc::new(|| Ok(PyValue::Dict(vec![("epoch".into(), int(0))])));
    c.get(ok, None).expect("first");
    *now.lock().expect("lock") = 10.0;
    let (build, calls, release) = gated_boom();
    c.get(Arc::clone(&build), Some(Duration::ZERO))
        .expect("held snapshot");
    wait_calls(&calls, 1);
    *now.lock().expect("lock") = 200.0;
    let v = c
        .get(Arc::clone(&build), Some(Duration::ZERO))
        .expect("held snapshot");
    let meta = get(&v, "meta").expect("meta");
    assert!(
        matches!(get(meta, "error"), Some(PyValue::Str(e)) if e.contains("still running")),
        "overdue: {meta:?}"
    );
    assert_eq!(get(meta, "last_ok_epoch"), Some(&int(0)));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "no replacement build");
    release.send(()).expect("release");
}

// #12718: the build gets open tasks, done tasks and open blockers, cut to
// the fields it reads.
#[test]
fn harness_items_keep_only_what_the_build_reads() {
    use super::live::harness_items;
    let s = |v: &str| PyValue::Str(v.into());
    let row = |kind: &str, status: &str, blocks: bool| {
        PyValue::Dict(vec![
            ("id".into(), s("I1")),
            ("kind".into(), s(kind)),
            ("status".into(), s(status)),
            ("blocks_session".into(), PyValue::Bool(blocks)),
            ("session".into(), s("pm")),
            ("title".into(), s("t")),
            ("body".into(), s("large text")),
        ])
    };
    let out = harness_items(vec![
        row("task", "open", false),
        row("task", "done", false),
        row("task", "closed", false),
        row("note", "open", true),
        row("note", "open", false),
    ]);
    assert_eq!(out.len(), 3, "{out:?}");
    assert!(out.iter().all(|i| get(i, "body").is_none()));
    assert_eq!(get(&out[2], "kind"), Some(&s("note")));
    assert_eq!(
        harness_items(vec![row("note", "open", false)]),
        vec![PyValue::Dict(Vec::new())],
        "a non-empty collection stays non-empty"
    );
    assert!(harness_items(Vec::new()).is_empty());
}

// #12718: a panicking build ends its refresh, names the panic and lets the
// next request rebuild.
#[test]
fn harness_cache_recovers_from_a_panicking_build() {
    let (now, clock) = hand_clock(5000.0);
    let c = HarnessCache::with_clock(4.0, true, None, clock);
    let ok = |epoch: i64| -> super::harness_cache::HarnessBuild {
        Arc::new(move || {
            Ok(PyValue::Dict(vec![
                ("epoch".into(), int(epoch)),
                ("k".into(), int(epoch)),
            ]))
        })
    };
    c.get(ok(5000), None).expect("first");
    *now.lock().expect("lock") = 5100.0;
    // `resume_unwind` skips the panic hook, so the runner prints nothing.
    let panics: super::harness_cache::HarnessBuild =
        Arc::new(|| std::panic::resume_unwind(Box::new("kaboom")));
    let short = Some(Duration::from_millis(500));
    let v = c.get(panics, short).expect("the old snapshot");
    assert_eq!(get(&v, "k"), Some(&int(5000)), "the last good snapshot");
    let meta = get(&v, "meta").expect("meta");
    assert!(
        matches!(get(meta, "error"), Some(PyValue::Str(e)) if e.contains("kaboom")),
        "error: {meta:?}"
    );
    assert_eq!(get(meta, "refreshing"), Some(&PyValue::Bool(false)));
    let v = c.get(ok(5100), short).expect("rebuilt");
    assert_eq!(get(&v, "k"), Some(&int(5100)), "a new rebuild ran");
}
