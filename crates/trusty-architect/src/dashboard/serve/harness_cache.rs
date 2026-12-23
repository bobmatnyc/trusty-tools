//! `dashboard_harness.HarnessCache`: one Live snapshot shared by every
//! concurrent page and poll, owned by the server (one per `/api/harness`,
//! `?fast=1` and `/api/fleet`).
//!
//! Why: a harness build can take seconds under host load; Live must never
//! hang on it, and a build that hangs must not freeze the cache.
//! What: without `swr` an expired [`HarnessCache::get`] rebuilds inline.
//! With `swr` the first get builds inline; later an expired get returns the
//! held snapshot and starts one background rebuild; no second rebuild starts
//! while one is alive, so builds never stack (#12718). A rebuild that fails,
//! or runs past [`REFRESH_BOUND`], stamps `meta {error, last_ok_epoch,
//! build_s}` on the held snapshot, which stays served. A request finding data
//! older than [`STALE_S`] waits up to [`WAIT_FRESH`] for the running rebuild
//! (a zero wait never waits). A snapshot older than [`STALE_S`] is served with
//! `meta {age_s, refreshing, cached, stale: true}` merged into its meta. With
//! a path, the last snapshot is persisted and restored once after a restart.
//! Test: `harness_cache_swr_serves_then_refreshes`,
//! `harness_cache_failed_rebuild_reports_error_in_meta`,
//! `harness_cache_restores_old_snapshot_as_stale`,
//! `harness_cache_never_stacks_rebuilds`,
//! `harness_cache_recovers_from_a_panicking_build` (src/dashboard/serve/tests.rs).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `CACHE_TTL_S`.
pub const CACHE_TTL: f64 = 4.0;
/// `REFRESH_BOUND_S`: past this a running rebuild is reported overdue.
pub const REFRESH_BOUND: f64 = 60.0;
/// `WAIT_FRESH_S`.
pub const WAIT_FRESH: Duration = Duration::from_secs(8);
/// `STALE_S`.
pub const STALE_S: f64 = 60.0;

/// `with_age(snap, now)`: a copy whose `meta` carries the data's real age
/// (`now - epoch`) and `stale` (age >= [`STALE_S`]); a snapshot without a
/// numeric `epoch` is returned as is.
pub(crate) fn with_age(snap: &PyValue, now: f64) -> PyValue {
    let epoch = match get(snap, "epoch") {
        Some(PyValue::Int(crate::pyjson_load::PyInt::Small(n))) => *n as f64,
        Some(PyValue::Float(f)) => *f,
        _ => return snap.clone(),
    };
    if !matches!(snap, PyValue::Dict(_)) {
        return snap.clone();
    }
    let age = (now - epoch).max(0.0) as i64;
    let mut m = match get(snap, "meta") {
        Some(PyValue::Dict(m)) => m.clone(),
        _ => Vec::new(),
    };
    for (k, v) in [
        ("age_s", int(age)),
        ("stale", PyValue::Bool(age as f64 >= STALE_S)),
    ] {
        match m.iter_mut().find(|(mk, _)| mk == k) {
            Some(slot) => slot.1 = v,
            None => m.push((k.to_owned(), v)),
        }
    }
    with_key(snap, "meta", PyValue::Dict(m))
}

/// The snapshot builder.
pub(crate) type HarnessBuild = Arc<dyn Fn() -> Result<PyValue, String> + Send + Sync>;

#[derive(Default)]
struct Flag {
    done: AtomicBool,
    lock: Mutex<()>,
    cv: Condvar,
}

struct Inner {
    at: f64,
    val: Option<Arc<PyValue>>,
    refreshing: bool,
    thread: Option<Arc<Flag>>,
    started: f64,
    // #12718: the running rebuild is already reported overdue.
    overdue: bool,
    disk_tried: bool,
}

/// The cache. Clone it to share it with its rebuild thread.
#[derive(Clone)]
pub struct HarnessCache {
    ttl: f64,
    swr: bool,
    path: Option<PathBuf>,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    inner: Arc<Mutex<Inner>>,
}

fn meta(pairs: &[(&str, PyValue)]) -> PyValue {
    PyValue::Dict(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

fn int(n: i64) -> PyValue {
    crate::dashboard::serve::page::int(n)
}

/// The message of a caught panic, or a fixed one for a non-string payload.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    let msg = p
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned());
    msg.map_or_else(
        || "harness build panicked".to_owned(),
        |m| format!("harness build panicked: {m}"),
    )
}

/// `v` with `pairs` merged into its `meta`; `None` when nothing changes, or
/// when `v` has no `meta` dict and `create` is false.
fn merged(v: &PyValue, pairs: &[(&str, PyValue)], create: bool) -> Option<PyValue> {
    if !matches!(v, PyValue::Dict(_)) {
        return None;
    }
    let mut m = match get(v, "meta") {
        Some(PyValue::Dict(m)) => m.clone(),
        _ if create => Vec::new(),
        _ => return None,
    };
    let mut changed = false;
    for (k, val) in pairs {
        match m.iter_mut().find(|(mk, _)| mk == k) {
            Some(slot) if slot.1 == *val => continue,
            Some(slot) => slot.1 = val.clone(),
            None => m.push(((*k).to_owned(), val.clone())),
        }
        changed = true;
    }
    changed.then(|| with_key(v, "meta", PyValue::Dict(m)))
}

fn with_key(v: &PyValue, key: &str, val: PyValue) -> PyValue {
    match v {
        PyValue::Dict(p) => {
            let mut p = p.clone();
            match p.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = val,
                None => p.push((key.to_owned(), val)),
            }
            PyValue::Dict(p)
        }
        other => other.clone(),
    }
}

impl HarnessCache {
    /// `HarnessCache(ttl, clock, swr, path)` on the wall clock.
    pub fn new(ttl: f64, swr: bool, path: Option<PathBuf>) -> Self {
        let wall = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64())
        };
        Self::with_clock(ttl, swr, path, Arc::new(wall))
    }

    /// The same with an injected clock (tests).
    pub(crate) fn with_clock(
        ttl: f64,
        swr: bool,
        path: Option<PathBuf>,
        clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    ) -> Self {
        Self {
            ttl,
            swr,
            path,
            clock,
            inner: Arc::new(Mutex::new(Inner {
                at: 0.0,
                val: None,
                refreshing: false,
                thread: None,
                started: 0.0,
                overdue: false,
                disk_tried: false,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn persist(&self, val: &PyValue, at: f64) {
        if let (Some(p), PyValue::Dict(_)) = (&self.path, val) {
            let obj = meta(&[("at", PyValue::Float(at)), ("val", val.clone())]);
            super::diskswr::atomic_write(p, &obj);
        }
    }

    fn load(&self, g: &mut Inner) {
        if g.disk_tried {
            return;
        }
        g.disk_tried = true;
        let Some(p) = &self.path else { return };
        let Ok(d) = std::fs::read_to_string(p).map(|t| crate::pyjson_load::loads(&t)) else {
            return;
        };
        let Ok(d) = d else { return };
        let at = match get(&d, "at") {
            Some(PyValue::Float(f)) => *f,
            Some(PyValue::Int(crate::pyjson_load::PyInt::Small(n))) => *n as f64,
            _ => return,
        };
        if let Some(v @ PyValue::Dict(_)) = get(&d, "val") {
            g.val = Some(Arc::new(v.clone()));
            g.at = at;
            // #12718: `refreshing` is the real state and an old snapshot is
            // `stale`; `g.at` is the persisted time, past the TTL, so the
            // next swr `get` starts its rebuild at once.
            let age = ((self.clock)() - Self::data_at(g)).max(0.0) as i64;
            let m = meta(&[
                ("age_s", int(age)),
                ("refreshing", PyValue::Bool(g.refreshing)),
                ("cached", PyValue::Bool(true)),
                ("stale", PyValue::Bool(age as f64 >= STALE_S)),
            ]);
            g.val = Some(Arc::new(with_key(v, "meta", m)));
        }
    }

    /// Merge `pairs` into the held snapshot's meta (see [`merged`]).
    fn stamp(g: &mut Inner, pairs: &[(&str, PyValue)], create: bool) {
        if let Some(v) = g.val.as_deref().and_then(|v| merged(v, pairs, create)) {
            g.val = Some(Arc::new(v));
        }
    }

    /// #12718: record a failed or overdue rebuild on the held snapshot.
    fn stamp_error(g: &mut Inner, error: &str, build_s: f64) {
        let last_ok = int(Self::data_at(g) as i64);
        let pairs = [
            ("error", PyValue::Str(error.to_owned())),
            ("last_ok_epoch", last_ok),
            ("build_s", PyValue::Float((build_s * 10.0).round() / 10.0)),
            ("refreshing", PyValue::Bool(g.refreshing)),
        ];
        Self::stamp(g, &pairs, true);
    }

    fn data_at(g: &Inner) -> f64 {
        match g.val.as_deref().and_then(|v| get(v, "epoch")) {
            Some(PyValue::Int(crate::pyjson_load::PyInt::Small(n))) => *n as f64,
            Some(PyValue::Float(f)) => *f,
            _ => g.at,
        }
    }

    fn aged(g: &Inner, t: f64) -> Option<Arc<PyValue>> {
        let age = (t - Self::data_at(g)).max(0.0) as i64;
        let v = g.val.clone()?;
        if (age as f64) < STALE_S {
            return Some(v);
        }
        // #12718: merge, so a recorded `error` survives the stale marks.
        let pairs = [
            ("age_s", int(age)),
            ("refreshing", PyValue::Bool(g.refreshing)),
            ("cached", PyValue::Bool(true)),
            ("stale", PyValue::Bool(true)),
        ];
        Some(merged(&v, &pairs, true).map_or(v, Arc::new))
    }

    fn refresh(&self, build: HarnessBuild, flag: Arc<Flag>) {
        let t0 = std::time::Instant::now();
        // #12718: a panicking build must still clear `refreshing` and set the
        // done flag, or no rebuild ever starts again.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build()))
            .unwrap_or_else(|p| Err(panic_text(p.as_ref())));
        let build_s = t0.elapsed().as_secs_f64();
        let mut g = self.lock();
        g.refreshing = false;
        match res {
            Ok(val) => {
                tracing::info!("harness build {build_s:.1}s");
                let m = meta(&[
                    ("age_s", int(0)),
                    ("refreshing", PyValue::Bool(false)),
                    ("cached", PyValue::Bool(false)),
                ]);
                let val = with_key(&val, "meta", m);
                g.at = (self.clock)();
                let at = g.at;
                g.val = Some(Arc::new(val.clone()));
                drop(g);
                self.persist(&val, at);
            }
            Err(e) => {
                // #12718: the page shows the failure, not only a growing age.
                tracing::warn!("harness refresh failed after {build_s:.1}s: {e}");
                Self::stamp_error(&mut g, &e, build_s);
                drop(g);
            }
        }
        flag.done.store(true, Ordering::SeqCst);
        let _l = flag.lock.lock().unwrap_or_else(|p| p.into_inner());
        flag.cv.notify_all();
    }

    /// The snapshot, built or refreshed as the module doc says.
    ///
    /// # Errors
    /// An inline build failed.
    /// `wait` bounds the wait for a running rebuild of an over-[`STALE_S`]
    /// snapshot (`None`: [`WAIT_FRESH`]; zero serves the last good one at once:
    /// `?fast=1`).
    pub(crate) fn get(
        &self,
        build: HarnessBuild,
        wait: Option<Duration>,
    ) -> Result<Arc<PyValue>, String> {
        let wait_for = wait.unwrap_or(WAIT_FRESH);
        let wait = {
            let mut g = self.lock();
            self.load(&mut g);
            let t = (self.clock)();
            if !(self.swr && g.val.is_some()) {
                if g.val.is_none() || t - g.at >= self.ttl {
                    let mut v = build()?;
                    if self.path.is_some() {
                        let m = meta(&[
                            ("age_s", int(0)),
                            ("refreshing", PyValue::Bool(false)),
                            ("cached", PyValue::Bool(false)),
                        ]);
                        v = with_key(&v, "meta", m);
                    }
                    g.val = Some(Arc::new(v.clone()));
                    g.at = t;
                    self.persist(&v, t);
                }
                return g
                    .val
                    .clone()
                    .ok_or_else(|| "harness: no snapshot".to_owned());
            }
            // #12718: one rebuild at a time; an overdue one is reported, never
            // replaced, so slow builds do not stack and slow each other.
            if g.refreshing && !g.overdue && t - g.started >= REFRESH_BOUND {
                let build_s = t - g.started;
                tracing::warn!("harness refresh still running after {build_s:.0}s");
                let e = format!("harness build still running after {REFRESH_BOUND:.0}s");
                Self::stamp_error(&mut g, &e, build_s);
                g.overdue = true;
            }
            if t - g.at >= self.ttl && !g.refreshing {
                g.refreshing = true;
                g.overdue = false;
                g.started = t;
                Self::stamp(&mut g, &[("refreshing", PyValue::Bool(true))], false);
                let flag: Arc<Flag> = Arc::default();
                g.thread = Some(Arc::clone(&flag));
                let (me, b) = (self.clone(), Arc::clone(&build));
                std::thread::spawn(move || me.refresh(b, flag));
            }
            let waiting = !wait_for.is_zero()
                && g.refreshing
                && t - Self::data_at(&g) >= STALE_S
                && t - g.started < REFRESH_BOUND;
            match g.thread.clone().filter(|_| waiting) {
                Some(f) => f,
                None => return Self::aged(&g, t).ok_or_else(|| "harness: no snapshot".to_owned()),
            }
        };
        let deadline = std::time::Instant::now() + wait_for;
        let mut l = wait.lock.lock().unwrap_or_else(|p| p.into_inner());
        while !wait.done.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            l = wait
                .cv
                .wait_timeout(l, left)
                .map(|r| r.0)
                .unwrap_or_else(|p| p.into_inner().0);
        }
        drop(l);
        let g = self.lock();
        Self::aged(&g, (self.clock)()).ok_or_else(|| "harness: no snapshot".to_owned())
    }
}
