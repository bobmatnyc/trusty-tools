//! The refresh pool: `fetch_all`, `_refresh`, `_store`, `_ttl` and `merge_runs`.
//!
//! Why: the Build view must answer at once while gh is slow; the script
//! serves the cache and refreshes expired repos in the background
//! (stale-while-revalidate), one failing repo never stopping the rest.
//! What: [`RefreshPool`] owns what the script keeps in module globals
//! (`_rate`, `_gql`, `_repo_cache`, `_errors`, `_state`, `_persist`, `_live`).
//! Test: `refresh_matches_python_goldens` (cases `multi`, `ttl_expiry`,
//! `fallback`, `backoff`, `raises`), `fetch_all_serves_the_cache_while_a_refresh_runs`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use super::super::{as_f64, dict, g, int, list, s_of};
use super::{CACHE_DONE_S, CACHE_S, KEEP_RUNS, POOL, RefreshRig};
use crate::Clock;
use crate::pyjson_load::PyValue;
use crate::pystr::py_repr;
use crate::pyval::{dumps, py_str, truthy};

/// One repo's fetch: `(repo, runs, prs, extra)` without the repo.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    pub(crate) runs: PyValue,
    pub(crate) prs: PyValue,
    pub(crate) extra: PyValue,
}

impl Fetched {
    /// `json.dumps([repo, runs, prs, extra])`.
    pub fn to_json(&self, repo: &str) -> String {
        let row = [
            PyValue::Str(repo.to_owned()),
            self.runs.clone(),
            self.prs.clone(),
            self.extra.clone(),
        ];
        dumps(&PyValue::List(row.to_vec()), None, true)
    }
}

/// A repo fetch: `Ok`, or the `repr` of what it raised.
pub type FetchOne = Arc<dyn Fn(&str) -> Result<Fetched, String> + Send + Sync>;

/// The options of [`RefreshPool::fetch_all`] (`now`, `fetch_one`, `wait`, `cache_dir`).
#[derive(Clone, Default)]
pub struct FetchOpts {
    /// The time to judge freshness by; the clock when `None`.
    pub now: Option<f64>,
    /// The per-repo fetch; [`RefreshPool::fetch_with_prior`] when `None`.
    pub fetch_one: Option<FetchOne>,
    /// Join the refresh before answering.
    pub wait: bool,
    /// The directory holding `build-repos.json`; `None` keeps the last one given.
    pub cache_dir: Option<PathBuf>,
}

/// `fetch_all`'s `(rows, meta)`.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchAll {
    pub(crate) rows: PyValue,
    pub(crate) meta: PyValue,
}

impl FetchAll {
    /// `json.dumps(rows)`: `[[repo, runs, prs, extra], ...]`.
    pub fn rows_json(&self) -> String {
        dumps(&self.rows, None, true)
    }

    /// `json.dumps(meta)`: `{refreshing, done, total, stale, age_s, errors}`.
    pub fn meta_json(&self) -> String {
        dumps(&self.meta, None, true)
    }
}

/// Whether the last refresh's cache write landed. The script only logs a
/// failed write; this keeps the failure visible to the caller (#12471).
#[derive(Debug, Clone, PartialEq)]
pub enum PersistStatus {
    /// No refresh has finished with a cache directory set.
    NotConfigured,
    /// The file was replaced; `at` is the clock time of the write.
    Saved {
        /// The clock time of the write.
        at: f64,
    },
    /// The write failed; the file on disk is the previous one (or absent).
    Failed(String),
}

/// One cached repo: `(fetched_at, runs, prs, extra)` as stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row(pub(crate) [PyValue; 4]);

impl Row {
    pub(crate) fn runs(&self) -> &PyValue {
        &self.0[1]
    }
}

pub(crate) struct State {
    pub(crate) rate_until: f64,
    pub(crate) gql_calls: Vec<PyValue>,
    pub(crate) gql_run: usize,
    pub(crate) cache: Vec<(String, Row)>,
    pub(crate) errors: Vec<(String, String)>,
    pub(crate) persist_dir: Option<PathBuf>,
    pub(crate) loaded: Option<PathBuf>,
    pub(crate) refreshing: bool,
    pub(crate) done: i64,
    pub(crate) total: i64,
    pub(crate) live_at: f64,
    pub(crate) live: Vec<String>,
    pub(crate) persist: PersistStatus,
}

impl State {
    pub(crate) fn row(&self, repo: &str) -> Option<&Row> {
        self.cache
            .iter()
            .find(|(r, _)| r == repo)
            .map(|(_, row)| row)
    }

    pub(crate) fn put(&mut self, repo: &str, row: Row) {
        match self.cache.iter_mut().find(|(r, _)| r == repo) {
            Some(slot) => slot.1 = row,
            None => self.cache.push((repo.to_owned(), row)),
        }
    }

    fn set_error(&mut self, repo: &str, text: Option<String>) {
        let at = self.errors.iter().position(|(r, _)| r == repo);
        match (at, text) {
            (Some(i), Some(t)) => self.errors[i].1 = t,
            (None, Some(t)) => self.errors.push((repo.to_owned(), t)),
            (Some(i), None) => {
                self.errors.remove(i);
            }
            (None, None) => {}
        }
    }
}

pub(crate) struct Inner {
    state: Mutex<State>,
    pub(crate) gh: Arc<dyn super::GhRunner>,
    clock: Arc<dyn Clock + Send + Sync>,
    pub(crate) rig: RefreshRig,
    workers: usize,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    // Every mutation leaves a whole value, so a poisoned guard is still usable.
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> f64 {
        self.clock.now_unix()
    }

    pub(crate) fn is_priority(&self, repo: &str) -> bool {
        self.rig.priority.iter().any(|p| p == repo)
    }
}

fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `_ttl(runs)`: [`CACHE_S`] while any run is unfinished, else [`CACHE_DONE_S`].
pub(crate) fn ttl(runs: &PyValue) -> f64 {
    let open = list(runs)
        .iter()
        .any(|r| s_of(g(r, "status")) != Some("completed"));
    if open { CACHE_S } else { CACHE_DONE_S }
}

/// Python `==` between two JSON values (an int equals the same float).
pub(crate) fn py_eq(a: &PyValue, b: &PyValue) -> bool {
    match (as_f64(a), as_f64(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// `merge_runs(old, new)`: every new run, then the old runs (by `databaseId`)
/// the new page lacks, newest `createdAt` first, at most [`KEEP_RUNS`].
pub(crate) fn merge_runs(old: &PyValue, new: &PyValue) -> PyValue {
    let new = list(new);
    let seen: Vec<&PyValue> = new.iter().map(|r| g(r, "databaseId")).collect();
    let mut merged = new.to_vec();
    merged.extend(
        list(old)
            .iter()
            .filter(|r| !seen.iter().any(|s| py_eq(s, g(r, "databaseId"))))
            .cloned(),
    );
    let key = |r: &PyValue| s_of(g(r, "createdAt")).unwrap_or("").to_owned();
    merged.sort_by_key(|r| std::cmp::Reverse(key(r)));
    merged.truncate(KEEP_RUNS);
    PyValue::List(merged)
}

/// The refresh pool. Cloning shares the pool.
///
/// Why: one pool per process holds the cache, the backoff and the budget.
/// What: see the module doc; nothing calls gh, tmux or git but the
/// injected runners, and nothing is written outside the caller's cache dir.
/// Test: `refresh_matches_python_goldens`.
#[derive(Clone)]
pub struct RefreshPool(pub(crate) Arc<Inner>);

impl RefreshPool {
    /// A pool with an empty cache and [`POOL`] workers.
    pub fn new(
        rig: RefreshRig,
        gh: Arc<dyn super::GhRunner>,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Self {
        Self::with_workers(rig, gh, clock, POOL)
    }

    /// A pool with `workers` refresh workers (at least one).
    pub fn with_workers(
        rig: RefreshRig,
        gh: Arc<dyn super::GhRunner>,
        clock: Arc<dyn Clock + Send + Sync>,
        workers: usize,
    ) -> Self {
        let state = State {
            rate_until: 0.0,
            gql_calls: Vec::new(),
            gql_run: 0,
            cache: Vec::new(),
            errors: Vec::new(),
            persist_dir: None,
            loaded: None,
            refreshing: false,
            done: 0,
            total: 0,
            live_at: 0.0,
            live: Vec::new(),
            persist: PersistStatus::NotConfigured,
        };
        Self(Arc::new(Inner {
            state: Mutex::new(state),
            gh,
            clock,
            rig,
            workers: workers.max(1),
            thread: Mutex::new(None),
        }))
    }

    /// `backing_off(now)`: true while a rate-limit reset lies ahead (clock when `None`).
    pub fn backing_off(&self, now: Option<f64>) -> bool {
        self.0.backing_off(now.unwrap_or_else(|| self.0.now()))
    }

    /// `gql_room(now)`: GraphQL calls still allowed.
    pub fn gql_room(&self, now: f64) -> usize {
        self.0.gql_room(now)
    }

    /// `gql_spend(now)`: takes one GraphQL call; `false` when none is left.
    pub fn gql_spend(&self, now: f64) -> bool {
        self.0.gql_spend(now)
    }

    /// The outcome of the last cache write.
    pub fn persist_status(&self) -> PersistStatus {
        self.0.lock().persist.clone()
    }

    /// `fetch_with_prior(repo)`: `fetch_repo` with the cached extra as prior.
    ///
    /// # Errors
    /// The `repr` of what the script raises on a gh reply of the wrong shape.
    pub fn fetch_with_prior(&self, repo: &str) -> Result<Fetched, String> {
        let prior = self.0.lock().row(repo).map(|r| r.0[3].clone());
        self.0
            .fetch_repo(repo, prior.as_ref().unwrap_or(&PyValue::Null))
    }

    /// `_store(repo, got)`: merges one fetch into the cache; a failed call
    /// (empty rows) keeps the cached runs and PRs.
    fn store(&self, repo: &str, got: Fetched) {
        let now = self.0.now();
        let mut st = self.0.lock();
        let old = st.row(repo).cloned();
        let runs = match &old {
            Some(o) => merge_runs(o.runs(), &got.runs),
            None => got.runs,
        };
        let prs = match (&old, truthy(&got.prs)) {
            (Some(o), false) => o.0[2].clone(),
            _ => got.prs,
        };
        let extra = if truthy(&got.extra) {
            got.extra
        } else {
            PyValue::Dict(Vec::new())
        };
        let errs: Vec<String> = list(g(&extra, "errors")).iter().map(py_str).collect();
        st.put(repo, Row([PyValue::Float(now), runs, prs, extra]));
        st.set_error(
            repo,
            (!errs.is_empty()).then(|| chars(&errs.join("; "), 300)),
        );
    }

    /// `_refresh`'s per-repo error arm: record it, keep the rows, stamp the time.
    fn store_failure(&self, repo: &str, e: &str) {
        tracing::warn!(target: "build", "refresh of {repo} failed: {e}");
        let now = self.0.now();
        let mut st = self.0.lock();
        st.set_error(repo, Some(chars(e, 300)));
        let row = match st.row(repo) {
            Some(Row([_, runs, prs, extra])) => Row([
                PyValue::Float(now),
                runs.clone(),
                prs.clone(),
                extra.clone(),
            ]),
            None => Row([
                PyValue::Float(now),
                PyValue::List(Vec::new()),
                PyValue::List(Vec::new()),
                dict(vec![(
                    "errors",
                    PyValue::List(vec![PyValue::Str(chars(e, 200))]),
                )]),
            ]),
        };
        st.put(repo, row);
    }

    /// `_refresh(repos, fetch_one)` on the pool's workers, then the cache write.
    fn refresh(&self, repos: Vec<String>, fetch_one: FetchOne) {
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..self.0.workers.min(repos.len()) {
                s.spawn(|| {
                    while let Some(repo) = repos.get(next.fetch_add(1, Ordering::SeqCst)) {
                        match catch_unwind(AssertUnwindSafe(|| fetch_one(repo))) {
                            Ok(Ok(got)) => self.store(repo, got),
                            Ok(Err(e)) => self.store_failure(repo, &e),
                            Err(p) => {
                                let why = p
                                    .downcast_ref::<&str>()
                                    .map(|s| (*s).to_owned())
                                    .or_else(|| p.downcast_ref::<String>().cloned())
                                    .unwrap_or_default();
                                self.store_failure(
                                    repo,
                                    &format!("PanicException({})", py_repr(&why)),
                                );
                            }
                        }
                        self.0.lock().done += 1;
                    }
                });
            }
        });
        self.0.lock().refreshing = false;
        self.0.save_persisted();
    }

    /// `fetch_all(repos, now, fetch_one, wait, cache_dir)`: the cached rows for
    /// `repos` at once, with expired or missing repos refreshed in the background.
    ///
    /// Why: the Build view answers immediately; see the module doc.
    /// What: loads `build-repos.json` once per cache dir; starts one refresh
    /// (unless one runs or a rate-limit backoff holds); `wait` joins it and
    /// answers again. `meta` is `{refreshing, done, total, stale, age_s, errors}`.
    /// Test: `refresh_matches_python_goldens`,
    /// `fetch_all_serves_the_cache_while_a_refresh_runs`.
    pub fn fetch_all(&self, repos: &[String], opts: FetchOpts) -> FetchAll {
        let now = opts.now.unwrap_or_else(|| self.0.now());
        // `cache_dir or _persist["dir"]`: an empty path counts as unset.
        let cache_dir = opts.cache_dir.clone().filter(|d| !d.as_os_str().is_empty());
        if cache_dir.is_some() {
            self.0.lock().persist_dir.clone_from(&cache_dir);
        }
        self.0.load_persisted(cache_dir.as_deref());
        let backing = self.0.backing_off(now);
        let todo: Vec<String> = {
            let mut st = self.0.lock();
            let mut todo: Vec<String> = repos
                .iter()
                .filter(|r| {
                    st.row(r).is_none_or(|row| {
                        as_f64(&row.0[0]).is_none_or(|at| now - at >= ttl(row.runs()))
                    })
                })
                .cloned()
                .collect();
            if backing {
                todo.clear();
            }
            if !todo.is_empty() && !st.refreshing {
                st.refreshing = true;
                st.done = 0;
                st.total = todo.len() as i64;
                st.gql_run = 0;
                let me = self.clone();
                let work = todo.clone();
                let fetch_one = opts.fetch_one.clone().unwrap_or_else(|| {
                    let pool = self.clone();
                    Arc::new(move |r: &str| pool.fetch_with_prior(r))
                });
                let handle = std::thread::spawn(move || me.refresh(work, fetch_one));
                *self.0.thread.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
            }
            todo
        };
        if opts.wait {
            let handle = self
                .0
                .thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(h) = handle {
                // A panicking refresh thread already recorded per-repo failures.
                let _ = h.join();
            }
            return self.fetch_all(
                repos,
                FetchOpts {
                    wait: false,
                    now: Some(now),
                    ..opts
                },
            );
        }
        let st = self.0.lock();
        let mut rows = Vec::new();
        let mut age: Option<f64> = None;
        let mut errors: Vec<(String, PyValue)> = Vec::new();
        for r in repos {
            if let Some(row) = st.row(r) {
                let mut items = vec![PyValue::Str(r.clone())];
                items.extend(row.0[1..].iter().cloned());
                rows.push(PyValue::List(items));
                let a = as_f64(&row.0[0]).map_or(f64::NAN, |at| now - at);
                age = Some(age.map_or(a, |m| if a > m { a } else { m }));
            }
            if let Some((_, e)) = st.errors.iter().find(|(k, _)| k == r)
                && !errors.iter().any(|(k, _)| k == r)
            {
                errors.push((r.clone(), PyValue::Str(e.clone())));
            }
        }
        let meta = dict(vec![
            ("refreshing", PyValue::Bool(st.refreshing)),
            ("done", int(Some(st.done))),
            ("total", int(Some(st.total))),
            (
                "stale",
                PyValue::Bool(!todo.is_empty() || now < st.rate_until),
            ),
            ("age_s", int(age.map(|a| (a.trunc() as i64).max(0)))),
            ("errors", PyValue::Dict(errors)),
        ]);
        FetchAll {
            rows: PyValue::List(rows),
            meta,
        }
    }
}
