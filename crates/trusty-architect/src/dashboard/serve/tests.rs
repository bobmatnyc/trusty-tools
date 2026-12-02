//! Unit tests of the state the server owns: the media and viz caches, the
//! harness cache and the SSE broker.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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
    fn collections(&self) -> Vec<String> {
        vec!["items".into()]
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
    let sub = b.subscribe();
    assert_eq!(b.count(), 1);
    for i in 0..=super::events::QUEUE_MAX {
        b.publish(&Event {
            coll: "c".into(),
            id: i.to_string(),
            version: 1,
        });
    }
    let first = b.next(&sub, Duration::from_millis(10)).expect("an event");
    assert_eq!(first.coll, "*", "a full queue becomes one resync event");
    assert_eq!(b.next(&sub, Duration::from_millis(10)), None);
    b.unsubscribe(&sub);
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
