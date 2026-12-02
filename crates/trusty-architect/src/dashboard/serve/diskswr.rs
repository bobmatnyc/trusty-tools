//! `viz_cache.DiskSwr`: the Visualize views' persistent, incrementally
//! updated result cache, owned by the server and passed to the viz view.
//!
//! Why: a restart left every viz endpoint cold (1 s for `/api/viz`, 30 s for
//! the Tasks scan); the last result is served at once and refreshed behind it.
//! What: [`DiskSwr::get`] serves the entry for a name (memory, else
//! `<dir>/<name>.json` with the same schema) with `meta {age_s, refreshing,
//! cached[, done, total]}`; an entry older than the TTL is refreshed on one
//! thread per name; `compute(prev)` gets the last payload and cursor unless
//! a full rebuild is due (first build, schema change, or the last full build
//! older than `full_s`). With no entry it builds inline, or serves the
//! placeholder while a thread builds. A failed refresh keeps the last value.
//! Files are written atomically (`atomic_write`) with compact separators.
//! Test: `disk_swr_builds_serves_and_persists` (src/dashboard/serve/tests.rs).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `compute(prev) -> (payload, cursor)`; `prev` is `(payload, cursor)`.
pub(crate) type Compute =
    Arc<dyn Fn(Option<(PyValue, PyValue)>) -> Result<(PyValue, PyValue), String> + Send + Sync>;

#[derive(Clone)]
struct Entry {
    schema: PyValue,
    payload: PyValue,
    cursor: PyValue,
    at: f64,
    full_at: f64,
}

type Done = Arc<(Mutex<bool>, Condvar)>;

#[derive(Default)]
struct State {
    mem: HashMap<String, Entry>,
    busy: HashMap<String, Done>,
    progress: HashMap<String, (i64, i64)>,
}

/// The cache. Clone it to share it.
#[derive(Clone)]
pub struct DiskSwr {
    dir: Option<PathBuf>,
    ttl: f64,
    full_s: f64,
    state: Arc<Mutex<State>>,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn num(v: Option<&PyValue>) -> Option<f64> {
    match v? {
        PyValue::Int(crate::pyjson_load::PyInt::Small(n)) => Some(*n as f64),
        PyValue::Float(f) => Some(*f),
        _ => None,
    }
}

fn dict(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `atomic_write(path, obj)`: JSON through `<path>.<pid>.tmp` and a rename;
/// a failure is logged, never raised.
pub(crate) fn atomic_write(path: &std::path::Path, obj: &PyValue) {
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    let res = (|| {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&tmp, crate::pyval::dumps_compact(obj))?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        tracing::warn!("viz cache: write of {} failed: {e}", path.display());
        let _ = std::fs::remove_file(&tmp);
    }
}

impl DiskSwr {
    /// `DiskSwr(directory, ttl=20, full_s=900)`; `None` keeps memory only.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self::with_times(dir, 20.0, 900.0)
    }

    /// A cache with its own TTL and full-rebuild age, seconds.
    pub fn with_times(dir: Option<PathBuf>, ttl: f64, full_s: f64) -> Self {
        Self {
            dir,
            ttl,
            full_s,
            state: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn path(&self, name: &str) -> Option<PathBuf> {
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.as_ref().map(|d| d.join(format!("{safe}.json")))
    }

    /// `progress(name, done, total)`: published in the meta block while busy.
    pub fn progress(&self, name: &str, done: i64, total: i64) {
        self.lock().progress.insert(name.to_owned(), (done, total));
    }

    fn entry(&self, st: &mut State, name: &str, schema: &PyValue) -> Option<Entry> {
        if !st.mem.contains_key(name)
            && let Some(p) = self.path(name)
            && let Ok(text) = std::fs::read_to_string(p)
            && let Ok(d) = crate::pyjson_load::loads(&text)
            && let (Some(payload), Some(at)) = (get(&d, "payload"), num(get(&d, "at")))
        {
            st.mem.insert(
                name.to_owned(),
                Entry {
                    schema: get(&d, "schema").cloned().unwrap_or(PyValue::Null),
                    payload: payload.clone(),
                    cursor: get(&d, "cursor").cloned().unwrap_or(PyValue::Null),
                    at,
                    full_at: num(get(&d, "full_at")).unwrap_or(at),
                },
            );
        }
        st.mem.get(name).filter(|e| e.schema == *schema).cloned()
    }

    fn serve(&self, st: &State, name: &str, e: &Entry) -> PyValue {
        let busy = st.busy.contains_key(name);
        let mut meta = vec![
            (
                "age_s".to_owned(),
                crate::dashboard::serve::page::int(((now() - e.at).max(0.0)) as i64),
            ),
            ("refreshing".to_owned(), PyValue::Bool(busy)),
            ("cached".to_owned(), PyValue::Bool(true)),
        ];
        if let Some((done, total)) = st.progress.get(name)
            && busy
            && *total != 0
        {
            meta.push(("done".into(), crate::dashboard::serve::page::int(*done)));
            meta.push(("total".into(), crate::dashboard::serve::page::int(*total)));
        }
        match &e.payload {
            PyValue::Dict(p) => {
                let mut base = match get(&e.payload, "meta") {
                    Some(PyValue::Dict(m)) => m.clone(),
                    _ => Vec::new(),
                };
                for (k, v) in meta {
                    match base.iter_mut().find(|(bk, _)| *bk == k) {
                        Some(slot) => slot.1 = v,
                        None => base.push((k, v)),
                    }
                }
                let mut out = p.clone();
                match out.iter_mut().find(|(k, _)| k == "meta") {
                    Some(slot) => slot.1 = PyValue::Dict(base),
                    None => out.push(("meta".into(), PyValue::Dict(base))),
                }
                PyValue::Dict(out)
            }
            p => dict(vec![("data", p.clone()), ("meta", PyValue::Dict(meta))]),
        }
    }

    fn run(
        &self,
        name: String,
        schema: PyValue,
        compute: Compute,
        prev: Option<(PyValue, PyValue)>,
        full: bool,
        done: Done,
    ) {
        match compute(prev) {
            Ok((payload, cursor)) => {
                let t = now();
                let full_at = if full {
                    t
                } else {
                    self.lock().mem.get(&name).map_or(t, |e| e.full_at)
                };
                let e = Entry {
                    schema,
                    payload,
                    cursor,
                    at: t,
                    full_at,
                };
                self.lock().mem.insert(name.clone(), e.clone());
                if let Some(p) = self.path(&name) {
                    let obj = dict(vec![
                        ("schema", e.schema),
                        ("payload", e.payload),
                        ("cursor", e.cursor),
                        ("at", PyValue::Float(e.at)),
                        ("full_at", PyValue::Float(e.full_at)),
                    ]);
                    atomic_write(&p, &obj);
                }
            }
            Err(ex) => tracing::warn!("viz cache: refresh of {name} failed: {ex}"),
        }
        let mut st = self.lock();
        st.busy.remove(&name);
        st.progress.remove(&name);
        drop(st);
        let (m, cv) = &*done;
        *m.lock().unwrap_or_else(|p| p.into_inner()) = true;
        cv.notify_all();
    }

    /// `get(name, schema, compute, wait, placeholder)`.
    ///
    /// # Errors
    /// A first build (inline, or joined with `wait`) that failed.
    pub(crate) fn get(
        &self,
        name: &str,
        schema: &PyValue,
        compute: Compute,
        wait: bool,
        placeholder: Option<&PyValue>,
    ) -> Result<PyValue, String> {
        let pending = {
            let mut st = self.lock();
            let e = self.entry(&mut st, name, schema);
            let mut t = st.busy.get(name).cloned();
            if t.is_none() {
                let start = match &e {
                    Some(e) if now() - e.at >= self.ttl => {
                        let full = now() - e.full_at >= self.full_s;
                        Some((
                            if full {
                                None
                            } else {
                                Some((e.payload.clone(), e.cursor.clone()))
                            },
                            full,
                        ))
                    }
                    Some(_) => None,
                    None => Some((None, true)),
                };
                if let Some((prev, full)) = start {
                    let done: Done = Arc::default();
                    st.busy.insert(name.to_owned(), Arc::clone(&done));
                    let (me, n, s, c, d) = (
                        self.clone(),
                        name.to_owned(),
                        schema.clone(),
                        Arc::clone(&compute),
                        Arc::clone(&done),
                    );
                    std::thread::spawn(move || me.run(n, s, c, prev, full, d));
                    t = Some(done);
                }
            }
            if let Some(e) = &e
                && !wait
            {
                return Ok(self.serve(&st, name, e));
            }
            if e.is_none()
                && !wait
                && let Some(PyValue::Dict(p)) = placeholder
            {
                let mut m = match get(placeholder.unwrap_or(&PyValue::Null), "meta") {
                    Some(PyValue::Dict(m)) => m.clone(),
                    _ => Vec::new(),
                };
                for (k, v) in [
                    ("age_s", PyValue::Null),
                    ("refreshing", PyValue::Bool(true)),
                    ("cached", PyValue::Bool(false)),
                ] {
                    match m.iter_mut().find(|(mk, _)| mk == k) {
                        Some(slot) => slot.1 = v,
                        None => m.push((k.into(), v)),
                    }
                }
                let mut out = p.clone();
                match out.iter_mut().find(|(k, _)| k == "meta") {
                    Some(slot) => slot.1 = PyValue::Dict(m),
                    None => out.push(("meta".into(), PyValue::Dict(m))),
                }
                return Ok(PyValue::Dict(out));
            }
            t
        };
        if let Some(done) = pending {
            let (m, cv) = &*done;
            let mut g = m.lock().unwrap_or_else(|p| p.into_inner());
            while !*g {
                g = cv.wait(g).unwrap_or_else(|p| p.into_inner());
            }
        }
        let mut st = self.lock();
        match self.entry(&mut st, name, schema) {
            Some(e) => Ok(self.serve(&st, name, &e)),
            None => Err(format!("viz cache: first build of {name} failed")),
        }
    }
}
