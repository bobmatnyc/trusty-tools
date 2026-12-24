//! The port of `dashboard_list_memo.py`'s `ListMemo`: the shared dir-format
//! list read behind `list_docs(shared=True)` (#13585).
//!
//! Why: `GET /api/items` parsed every item file on every poll, so its latency
//! grew with the closed items (#13585, parent #12717). The prototype answers
//! that poll from a memo; this is its port, staleness contract included.
//! What: a per-file parse cache keyed on each file's `(mtime_ns, size,
//! inode)`, and per collection a list memo keyed on the directory's
//! `(mtime_ns, inode)`. A scan stores its list only when the directory had
//! been quiet [`LIST_SETTLE_NS`] when it began (a background scan always
//! stores); a memo answers for at most [`LIST_MAX_AGE_NS`]. Once a memo
//! exists a request answers from it and never scans: a changed, aged or
//! unsettled memo is re-scanned by one background thread (single flight). The
//! store's own writes call [`ListMemo::invalidate`], and the event stream's
//! watcher [`ListMemo::invalidate_coll`] for the collection that changed.
//! Docs are shared through [`Arc`], so a hit copies no document.
//! The background scan holds the store's shared read lock, as the
//! prototype's does; a request's own scan takes none, as the port's plain
//! reads take none (see the parent module).
//! Test: `a_settled_memo_answers_without_a_load`,
//! `a_touched_file_is_the_only_one_reread`, `a_deleted_file_drops_out`,
//! `a_store_write_invalidates_the_memo`, `a_scan_inside_the_settle_window_is_not_kept`,
//! `a_failed_revalidate_keeps_the_last_good_memo`,
//! `a_revalidate_waits_for_a_batch_in_progress`,
//! `repeated_decisions_poll_parses_no_item_file`, `an_add_is_in_the_next_items_list`.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::list::load_doc;
use super::{PyDocOut, PyStoreError, join, listdir};
use crate::dashboard::store::lock;
use crate::pyjson_load::PyValue;

/// A listing is memoised only when the directory had been quiet this long
/// when the scan began (`LIST_SETTLE_NS`).
pub(crate) const LIST_SETTLE_NS: i128 = 2_000_000_000;
/// A memo answers for at most this long: the bound on how stale an in-place
/// hand edit (no directory mtime change) can be (`LIST_MAX_AGE_NS`).
pub(crate) const LIST_MAX_AGE_NS: i128 = 30_000_000_000;

/// A document as the shared read hands it out: read-only, never deep-copied.
pub(crate) type SharedDoc = Arc<PyDocOut>;
/// Nanoseconds since the Unix epoch (`time.time_ns()`), injectable for tests.
pub(crate) type NowNs = Arc<dyn Fn() -> i128 + Send + Sync>;

/// A directory's `(mtime_ns, inode)`.
type DirStamp = (i128, u64);
/// A file's `(mtime_ns, size, inode)`.
type FileSig = (i128, u64, u64);
/// One collection's parse cache: file name to its signature and document.
type FileCache = HashMap<String, (FileSig, Option<SharedDoc>)>;

/// One collection's memoised list (`_lcache[coll]`).
#[derive(Clone)]
struct Memo {
    stamp: DirStamp,
    docs: Arc<[SharedDoc]>,
    begin: i128,
    settled: bool,
    /// #13585: unique per stored list; a response built from `docs` is
    /// current while this memo is.
    generation: u64,
}

/// The memo table and its write generation, under one lock (`_mlock`).
#[derive(Default)]
struct Table {
    wgen: u64,
    /// #13508: the same per collection, for [`ListMemo::invalidate_coll`].
    cgen: HashMap<String, u64>,
    /// The last [`Memo::generation`] handed out; never reused.
    last_generation: u64,
    lists: HashMap<String, Memo>,
}

impl Table {
    /// Moves when `coll`'s memo is invalidated, alone or with every other.
    fn epoch(&self, coll: &str) -> (u64, u64) {
        (self.wgen, self.cgen.get(coll).copied().unwrap_or(0))
    }
}

/// What a shared read finds before any file is parsed.
enum Lookup {
    /// The collection directory does not exist.
    Gone,
    /// A memo answers (a re-scan was started when it is stale).
    Hit(Memo),
    /// No memo: the request scans the directory at `stamp`.
    Miss { cdir: String, stamp: DirStamp },
}

/// The state shared with a background scan.
struct Inner {
    now: NowNs,
    table: Mutex<Table>,
    /// `_llock`: true while a scan runs; `idle` signals its end.
    busy: Mutex<bool>,
    idle: Condvar,
    /// `_fcache`: a scan holding `busy` takes its collection's map out and
    /// puts it back; `forget` drops it when the directory is gone.
    files: Mutex<HashMap<String, FileCache>>,
    /// The last failed background scan's error; cleared by a good one.
    last_error: Mutex<Option<String>>,
    /// #13585: files this memo parsed, so a test sees a background scan's reads.
    #[cfg(test)]
    loads: std::sync::atomic::AtomicUsize,
}

/// Locks `m`; a poisoned lock still holds consistent data (each critical
/// section is a plain insert, remove or swap).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `time.time_ns()`.
fn system_now() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
}

fn mtime_ns(m: &std::fs::Metadata) -> i128 {
    i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
}

/// The claim on `busy`; dropping it ends the scan and wakes a waiter.
struct Token(Arc<Inner>);

impl Drop for Token {
    fn drop(&mut self) {
        *lock(&self.0.busy) = false;
        self.0.idle.notify_all();
    }
}

/// The shared list reads of one `PyStore` (`ListMemo`).
///
/// Thread safety: every lock is held for a map lookup or swap only, never
/// across file IO. The background scan is a one-shot thread that exits when
/// its scan ends; it holds the memo state by `Arc`, so a store dropped
/// mid-scan is freed when that scan finishes.
pub(crate) struct ListMemo {
    inner: Arc<Inner>,
}

impl ListMemo {
    /// A memo reading the time from `now`.
    pub(crate) fn new(now: NowNs) -> Self {
        Self {
            inner: Arc::new(Inner {
                now,
                table: Mutex::default(),
                busy: Mutex::new(false),
                idle: Condvar::new(),
                files: Mutex::default(),
                last_error: Mutex::default(),
                #[cfg(test)]
                loads: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    /// A memo on the system clock.
    pub(crate) fn system() -> Self {
        Self::new(Arc::new(system_now))
    }

    /// Why: the items poll must not parse every file each time (#13585).
    /// What: `ListMemo.docs(coll)`: the collection `<root>/<coll>` in name
    /// order. With a memo, answers from it and, when the directory changed,
    /// the memo aged, or an unsettled memo's window passed, starts one
    /// background re-scan. Without one, scans here (one scan at a time).
    /// Also answers the [`Memo::generation`] the docs came from: `None` when
    /// no memo answered and the scan stored none (#13585: the list route
    /// memoises its response per generation).
    /// Test: `a_settled_memo_answers_without_a_load`,
    /// `a_failed_revalidate_keeps_the_last_good_memo`,
    /// `a_generation_moves_with_the_memo`.
    ///
    /// # Errors
    /// The directory cannot be stat'ed or listed, or a file is unreadable
    /// (only when no memo exists; a background failure keeps the memo).
    pub(crate) fn docs_gen(
        &self,
        root: &str,
        coll: &str,
        wait: Duration,
    ) -> Result<(Vec<SharedDoc>, Option<u64>), PyStoreError> {
        match self.lookup(root, coll, wait)? {
            Lookup::Gone => Ok((Vec::new(), None)),
            Lookup::Hit(memo) => Ok((memo.docs.to_vec(), Some(memo.generation))),
            Lookup::Miss { cdir, stamp } => {
                let _token = self.claim_blocking();
                self.inner.scan(coll, &cdir, stamp, false)
            }
        }
    }

    /// Why: the early ETag check must know the list is unchanged without
    /// parsing a file or copying a doc (#13585).
    /// What: the generation [`Self::docs_gen`] would answer with when a memo
    /// answers, starting the same background re-scan when it is stale;
    /// `None` (no scan) when no memo is held.
    /// Test: `a_generation_moves_with_the_memo`,
    /// `a_failed_scan_keeps_no_generation`.
    ///
    /// # Errors
    /// The directory cannot be stat'ed.
    pub(crate) fn generation(
        &self,
        root: &str,
        coll: &str,
        wait: Duration,
    ) -> Result<Option<u64>, PyStoreError> {
        Ok(match self.lookup(root, coll, wait)? {
            Lookup::Hit(memo) => Some(memo.generation),
            Lookup::Gone | Lookup::Miss { .. } => None,
        })
    }

    /// The memo's clock (`time.time_ns()`).
    pub(crate) fn now_ns(&self) -> i128 {
        (self.inner.now)()
    }

    /// The stat and memo lookup both reads share; a stale memo starts the
    /// background re-scan and still answers.
    fn lookup(&self, root: &str, coll: &str, wait: Duration) -> Result<Lookup, PyStoreError> {
        let cdir = join(root, coll);
        let dst = match std::fs::metadata(&cdir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.inner.forget(coll);
                return Ok(Lookup::Gone);
            }
            Err(e) => return Err(PyStoreError::os(&cdir, &e)),
            Ok(m) => m,
        };
        let stamp = (mtime_ns(&dst), dst.ino());
        let begin = (self.inner.now)();
        let memo = lock(&self.inner.table).lists.get(coll).cloned();
        let Some(memo) = memo else {
            return Ok(Lookup::Miss { cdir, stamp });
        };
        if memo.stamp != stamp
            || begin - memo.begin >= LIST_MAX_AGE_NS
            || (!memo.settled && begin - stamp.0 > LIST_SETTLE_NS)
        {
            self.revalidate_soon(root, coll, wait);
        }
        Ok(Lookup::Hit(memo))
    }

    /// Drops every memoised list: the next shared read scans. A scan running
    /// across this call stores nothing.
    /// Test: `a_store_write_invalidates_the_memo`.
    pub(crate) fn invalidate(&self) {
        let mut t = lock(&self.inner.table);
        t.wgen += 1;
        t.lists.clear();
    }

    /// Why: a change seen in one collection says nothing about the others,
    /// whose memos keep their polls cheap (#13508, #13585).
    /// What: [`Self::invalidate`] for `coll` alone: the other memos stay, and
    /// a scan of another collection running across this call is stored.
    /// Test: `a_change_in_one_collection_keeps_the_others_memo`,
    /// `a_change_in_one_collection_keeps_the_others_scan`.
    pub(crate) fn invalidate_coll(&self, coll: &str) {
        let mut t = lock(&self.inner.table);
        *t.cgen.entry(coll.to_owned()).or_default() += 1;
        t.lists.remove(coll);
    }

    /// Waits until no scan runs (the request path's `_llock.acquire()`).
    fn claim_blocking(&self) -> Token {
        let mut busy = lock(&self.inner.busy);
        while *busy {
            busy = self
                .inner
                .idle
                .wait(busy)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *busy = true;
        Token(Arc::clone(&self.inner))
    }

    /// `_revalidate_soon`: claims `busy` without waiting and starts the
    /// background scan; a running scan already refreshes the memo.
    fn revalidate_soon(&self, root: &str, coll: &str, wait: Duration) {
        let token = {
            let mut busy = lock(&self.inner.busy);
            if *busy {
                return;
            }
            *busy = true;
            Token(Arc::clone(&self.inner))
        };
        let (root, name) = (root.to_owned(), coll.to_owned());
        let spawned = std::thread::Builder::new()
            .name("store-revalidate".into())
            .spawn(move || {
                let inner = Arc::clone(&token.0);
                inner.revalidate(&root, &name, wait);
                drop(token);
            });
        // A failed spawn dropped the closure and with it the token.
        if let Err(e) = spawned {
            self.inner.record(coll, &e.to_string());
        }
    }

    /// The last failed background scan's error, if the latest one failed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_error(&self) -> Option<String> {
        lock(&self.inner.last_error).clone()
    }

    /// Waits for a running background scan to end.
    #[cfg(test)]
    pub(crate) fn wait_idle(&self) {
        drop(self.claim_blocking());
    }

    /// Whether no list is memoised.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.inner.table).lists.is_empty()
    }

    /// Files this memo parsed so far, on any thread.
    #[cfg(test)]
    pub(crate) fn loads(&self) -> usize {
        self.inner.loads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Inner {
    /// The directory is gone: no cache, no memo.
    fn forget(&self, coll: &str) {
        lock(&self.files).remove(coll);
        lock(&self.table).lists.remove(coll);
    }

    /// Logs and keeps a background failure; the old memo stays.
    fn record(&self, coll: &str, err: &str) {
        tracing::warn!("dashboard_list_memo: revalidating {coll} failed: {err}");
        *lock(&self.last_error) = Some(err.to_owned());
    }

    /// `_revalidate`: runs holding `busy`, off the request path. The scan
    /// holds the store's shared read lock (bounded by `wait`), so it never
    /// lists between the files of one batch (#10679). The old memo stays
    /// until the new list is complete; a failure leaves it in place.
    fn revalidate(&self, root: &str, coll: &str, wait: Duration) {
        let cdir = join(root, coll);
        let done = lock::acquire_shared(Path::new(root), wait)
            .map_err(|e| match e {
                crate::dashboard::DashError::Io { path, source } => {
                    PyStoreError::os(&path.to_string_lossy(), &source)
                }
                other => PyStoreError::Unavailable(other.to_string()),
            })
            .and_then(|_read| {
                let dst = std::fs::metadata(&cdir).map_err(|e| PyStoreError::os(&cdir, &e))?;
                self.scan(coll, &cdir, (mtime_ns(&dst), dst.ino()), true)
            });
        match done {
            Ok(_) => *lock(&self.last_error) = None,
            Err(e) => self.record(coll, &e.to_string()),
        }
    }

    /// `_scan`: runs holding `busy`. A settled, current memo answers first.
    /// A request's scan stores its list only when settled, a background one
    /// always; a scan across which `coll` was invalidated stores nothing.
    fn scan(
        &self,
        coll: &str,
        cdir: &str,
        stamp: DirStamp,
        background: bool,
    ) -> Result<(Vec<SharedDoc>, Option<u64>), PyStoreError> {
        let begin = (self.now)();
        let epoch = {
            let t = lock(&self.table);
            if let Some(m) = t.lists.get(coll)
                && m.settled
                && m.stamp == stamp
                && begin - m.begin < LIST_MAX_AGE_NS
            {
                return Ok((m.docs.to_vec(), Some(m.generation)));
            }
            t.epoch(coll)
        };
        let mut names = match std::fs::read_dir(cdir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.forget(coll);
                return Ok((Vec::new(), None));
            }
            _ => listdir(cdir)?,
        };
        names.retain(|n| n.ends_with(".json") && !n.starts_with('.'));
        names.sort();
        let mut cache = lock(&self.files).remove(coll).unwrap_or_default();
        let read = self.read_files(cdir, &names, &mut cache);
        lock(&self.files).insert(coll.to_owned(), cache);
        // #13585: a failed read returns here, before a generation is drawn.
        let out = read?;
        let settled = begin - stamp.0 > LIST_SETTLE_NS;
        let mut t = lock(&self.table);
        let mut stored = None;
        // #13508: only this collection's invalidation discards the scan.
        let current = t.epoch(coll) == epoch;
        if current && (settled || background) {
            t.last_generation += 1;
            let memo = Memo {
                stamp,
                docs: out.clone().into(),
                begin,
                settled,
                generation: t.last_generation,
            };
            stored = Some(memo.generation);
            t.lists.insert(coll.to_owned(), memo);
        } else if current {
            t.lists.remove(coll);
        }
        Ok((out, stored))
    }

    /// The scan's file loop: stats each file BEFORE reading it (a write in
    /// between costs one re-read, never a stale doc) and parses only a file
    /// whose signature moved. Names no longer listed leave the cache.
    fn read_files(
        &self,
        cdir: &str,
        names: &[String],
        cache: &mut FileCache,
    ) -> Result<Vec<SharedDoc>, PyStoreError> {
        let mut out = Vec::with_capacity(names.len());
        let mut seen = HashSet::with_capacity(names.len());
        for n in names {
            let path = join(cdir, n);
            let st = match std::fs::metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(PyStoreError::os(&path, &e)),
                Ok(m) => m,
            };
            let sig = (mtime_ns(&st), st.len(), st.ino());
            let doc = match cache.get(n) {
                Some((s, doc)) if *s == sig => doc.clone(),
                _ => {
                    #[cfg(test)]
                    self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let doc = load_doc(&path)?.map(|(version, data)| {
                        Arc::new(PyDocOut {
                            id: n.strip_suffix(".json").unwrap_or(n).to_owned(),
                            version,
                            data: PyValue::Dict(data),
                        })
                    });
                    cache.insert(n.clone(), (sig, doc.clone()));
                    doc
                }
            };
            seen.insert(n.as_str());
            out.extend(doc);
        }
        cache.retain(|n, _| seen.contains(n.as_str()));
        Ok(out)
    }
}
