//! `dashboard_harness.HarnessCache`: one Live snapshot shared by every
//! concurrent page and poll, owned by the server (one per `/api/harness`,
//! `?fast=1` and `/api/fleet`).
//!
//! Why: a harness build can take seconds under host load; Live must never
//! hang on it, and a build that hangs must not freeze the cache (ar-Taf).
//! What: without `swr` an expired [`HarnessCache::get`] rebuilds inline.
//! With `swr` the first get builds inline; later an expired get returns the
//! held snapshot and starts one background rebuild. A rebuild running past
//! [`REFRESH_BOUND`] is abandoned and replaced, unless [`MAX_ABANDONED`]
//! abandoned ones are still alive (then the stale snapshot is served). A
//! request finding data older than [`STALE_S`] waits up to [`WAIT_FRESH`]
//! for the running rebuild (a zero wait never waits). A snapshot older than [`STALE_S`] is served with
//! `meta {age_s, refreshing, cached, stale: true}`. With a path, the last
//! snapshot is persisted and restored once after a restart.
//! Test: `harness_cache_swr_serves_then_refreshes` (src/dashboard/serve/tests.rs).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `CACHE_TTL_S`.
pub const CACHE_TTL: f64 = 4.0;
/// `REFRESH_BOUND_S`.
pub const REFRESH_BOUND: f64 = 60.0;
/// `MAX_ABANDONED`.
pub const MAX_ABANDONED: usize = 2;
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
    abandoned: Vec<Arc<Flag>>,
    capped: bool,
    thread: Option<Arc<Flag>>,
    generation: u64,
    started: f64,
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
                abandoned: Vec::new(),
                capped: false,
                thread: None,
                generation: 0,
                started: 0.0,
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
            let age = ((self.clock)() - at).max(0.0) as i64;
            let m = meta(&[
                ("age_s", int(age)),
                ("refreshing", PyValue::Bool(true)),
                ("cached", PyValue::Bool(true)),
            ]);
            g.val = Some(Arc::new(with_key(v, "meta", m)));
            g.at = at;
        }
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
        if (age as f64) < STALE_S || !matches!(*v, PyValue::Dict(_)) {
            return Some(v);
        }
        let m = meta(&[
            ("age_s", int(age)),
            ("refreshing", PyValue::Bool(g.refreshing)),
            ("cached", PyValue::Bool(true)),
            ("stale", PyValue::Bool(true)),
        ]);
        Some(Arc::new(with_key(&v, "meta", m)))
    }

    fn refresh(&self, build: HarnessBuild, generation: u64, flag: Arc<Flag>) {
        let t0 = std::time::Instant::now();
        match build() {
            Ok(val) => {
                tracing::info!("harness build {:.1}s", t0.elapsed().as_secs_f64());
                let m = meta(&[
                    ("age_s", int(0)),
                    ("refreshing", PyValue::Bool(false)),
                    ("cached", PyValue::Bool(false)),
                ]);
                let val = with_key(&val, "meta", m);
                let mut g = self.lock();
                let newer = match get(&val, "epoch") {
                    Some(PyValue::Int(crate::pyjson_load::PyInt::Small(n))) => {
                        *n as f64 > Self::data_at(&g)
                    }
                    Some(PyValue::Float(f)) => *f > Self::data_at(&g),
                    _ => false,
                };
                if generation == g.generation || newer {
                    g.at = (self.clock)();
                    let at = g.at;
                    g.val = Some(Arc::new(val.clone()));
                    drop(g);
                    self.persist(&val, at);
                }
            }
            Err(e) => tracing::warn!("harness refresh failed: {e}"),
        }
        let mut g = self.lock();
        if generation == g.generation {
            g.refreshing = false;
        }
        drop(g);
        flag.done.store(true, Ordering::SeqCst);
        let _l = flag.lock.lock().unwrap_or_else(|p| p.into_inner());
        flag.cv.notify_all();
    }

    /// The snapshot, built or refreshed as the module doc says.
    ///
    /// # Errors
    /// An inline build failed.
    /// `wait` bounds the wait for a running rebuild of an over-[`STALE_S`]
    /// snapshot (`None`: [`WAIT_FRESH`]; zero serves the last good one at once,
    /// ar-Tcq `?fast=1`).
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
            if t - g.at >= self.ttl && (!g.refreshing || t - g.started >= REFRESH_BOUND) {
                g.abandoned.retain(|f| !f.done.load(Ordering::SeqCst));
                let capped = g.refreshing && g.abandoned.len() >= MAX_ABANDONED;
                if capped != g.capped {
                    tracing::warn!(
                        "harness refresh capped={capped}: {} hung refresh threads alive",
                        g.abandoned.len()
                    );
                    g.capped = capped;
                }
                if !capped {
                    if g.refreshing
                        && let Some(th) = g.thread.take()
                    {
                        g.abandoned.push(th);
                    }
                    g.generation += 1;
                    g.refreshing = true;
                    g.started = t;
                    let flag: Arc<Flag> = Arc::default();
                    g.thread = Some(Arc::clone(&flag));
                    let (me, b, generation) = (self.clone(), Arc::clone(&build), g.generation);
                    std::thread::spawn(move || me.refresh(b, generation, flag));
                }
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
