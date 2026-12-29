//! The life of one index's Tantivy word index (#14194).
//!
//! Why: the files are a second store beside redb. They must be opened, checked,
//! rebuilt, followed across a reindex swap and closed without an error or a
//! wrong result ever reaching a query.
//! What: [`LexicalLane`]. [`LexicalLane::attach`] ties it to a corpus store,
//! which then reports each committed chunk change through
//! [`LexicalLane::apply`]. While the files are opened or rebuilt (`lane_open`)
//! changes wait in a queue and queries go without the word lane.
//! Locks, in the order they are taken: `dir_lock`, the corpus store's change
//! order, `inner`, then the engine's own.
//! Test: `core::lexical::tests_lane`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::index::TantivyIndex;
use super::{Changes, WordFilter};
use crate::core::corpus::{ChangeStamp, ChangeState, ChangeStep, CorpusStore};

/// Pause before a failed open or rebuild is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// Where the lane is; `as_str` is what status shows.
///
/// Ordered from best to worst, so `max` over indexes gives the daemon's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LaneState {
    Ready,
    /// No corpus attached, or nothing has asked for the index yet.
    Closed,
    Opening,
    Rebuilding,
    Failed,
}

impl LaneState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Opening => "opening",
            Self::Rebuilding => "rebuilding",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// What status reports about the lane.
#[derive(Clone, Debug)]
pub struct LaneStatus {
    pub state: LaneState,
    /// Live chunks in the index, when it is open.
    pub chunks: Option<u64>,
    /// Chunks changed since the last disk commit.
    pub pending: usize,
    /// Why the last rebuild ran, if one did in this process.
    pub rebuild_reason: Option<String>,
    pub last_error: Option<String>,
}

/// One answer of the word lane.
#[derive(Clone, Debug, PartialEq)]
pub struct WordAnswer {
    pub hits: Vec<(String, f32)>,
    /// redb refused a newer text of some chunk, so older words may have matched.
    pub stale: bool,
}

pub(super) struct Inner {
    pub(super) corpus: Weak<CorpusStore>,
    /// Goes up when the current work or index is no longer wanted.
    pub(super) epoch: u64,
    /// The redb change the queue starts from, once a worker has read it.
    pub(super) base: Option<ChangeStamp>,
    pub(super) queued: Changes,
    pub(super) queued_to: Option<ChangeStamp>,
    pub(super) flusher_running: bool,
    pub(super) rebuild_reason: Option<String>,
    pub(super) last_error: Option<String>,
    retry_at: Option<Instant>,
}

/// Chunks whose newest text redb refused, so the index may hold older words.
#[derive(Default)]
struct Unsaved {
    now: BTreeSet<String>,
    /// Marked before the running forced reindex, which writes every chunk that
    /// still exists: over when it finishes.
    before: BTreeSet<String>,
}

/// One index's word index and its life cycle.
pub struct LexicalLane {
    pub(super) index_id: String,
    pub(super) dir: PathBuf,
    pub(super) inner: Mutex<Inner>,
    /// The open index; written only while `inner` is held.
    pub(super) engine: RwLock<Option<Arc<TantivyIndex>>>,
    pub(super) state: watch::Sender<LaneState>,
    /// Held by whoever writes files: a flush, an open or a rebuild. There is
    /// one lock per directory in this process, whichever lane uses it.
    pub(super) dir_lock: Arc<Mutex<()>>,
    pub(super) flush_now: AtomicBool,
    /// The index was deleted with its data: this lane never opens again.
    retired: AtomicBool,
    unsaved: Mutex<Unsaved>,
    /// Held while a worker of this lane has the corpus store open.
    pub(super) reading: Mutex<()>,
    #[cfg(test)]
    pub(super) on_read: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl LexicalLane {
    /// A closed lane whose files belong in `dir`. Touches no file.
    pub fn new(index_id: impl Into<String>, dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            dir_lock: super::owner::dir_lock(&dir),
            index_id: index_id.into(),
            dir,
            inner: Mutex::new(Inner {
                corpus: Weak::new(),
                epoch: 0,
                base: None,
                queued: Changes::new(),
                queued_to: None,
                flusher_running: false,
                rebuild_reason: None,
                last_error: None,
                retry_at: None,
            }),
            engine: RwLock::new(None),
            state: watch::Sender::new(LaneState::Closed),
            flush_now: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            unsaved: Mutex::default(),
            reading: Mutex::default(),
            #[cfg(test)]
            on_read: Mutex::default(),
        })
    }

    /// The lane the daemon's setting asks for: `None` with `memory`. Creates
    /// no file and no directory.
    pub(crate) fn from_setting(index_id: &str) -> Option<Arc<Self>> {
        #[cfg(test)]
        let on = TANTIVY_IDS
            .lock()
            .is_ok_and(|ids| ids.iter().any(|i| i == index_id));
        #[cfg(not(test))]
        let on = false;
        if !on && super::word_engine() == super::WordEngine::Memory {
            return None;
        }
        // #14194: only the path; `attach` is where the files are first needed.
        match crate::service::persistence::index_data_dir_path(index_id) {
            Ok(dir) => Some(Self::new(index_id, super::owner::word_dir(&dir, index_id))),
            Err(e) => {
                tracing::error!(
                    "index '{index_id}': no data directory for the Tantivy word index \
                     ({e:#}); using the in-memory one"
                );
                None
            }
        }
    }

    /// Every update of `Inner` leaves it usable, so a poisoned lock is read on.
    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn open_engine(&self) -> Option<Arc<TantivyIndex>> {
        let engine = self.engine.read();
        engine.unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) fn set_engine(&self, _held: &mut Inner, engine: Option<Arc<TantivyIndex>>) {
        let mut slot = self.engine.write().unwrap_or_else(PoisonError::into_inner);
        *slot = engine;
    }

    /// Follow `corpus` from now on.
    ///
    /// What: keeps the open index when it already describes `corpus`: the same
    /// store opened again, an exact copy of it (incremental reindex), or a new
    /// empty one (forced reindex, where the old chunks stay findable until the
    /// swap, as with `memory`). Otherwise the files are checked, and rebuilt if
    /// they do not match, on a thread of their own.
    pub fn attach(self: &Arc<Self>, corpus: &Arc<CorpusStore>) {
        // #14194: a relocated index gets a new lane while the old one still
        // serves. The old one stops first; `dir_lock` waits for its last flush.
        if self.retired.load(Ordering::SeqCst) {
            return;
        }
        super::owner::claim(self, true);
        corpus.bind_lexical(Arc::clone(self));
        let followed = corpus.with_change_state(|now| {
            let mut inner = self.lock();
            inner.corpus = Arc::downgrade(corpus);
            self.follow_or_reopen(&mut inner, &now);
        });
        if let Err(e) = followed {
            let mut inner = self.lock();
            inner.corpus = Arc::downgrade(corpus);
            self.fail(&mut inner, format!("read the change number: {e:#}"));
        }
    }

    fn follow_or_reopen(self: &Arc<Self>, inner: &mut Inner, now: &ChangeState) {
        if let Some(engine) = self.open_engine() {
            let at = engine.stamp();
            if at == now.stamp {
                if !engine.complete() {
                    // The forced reindex that began with an empty corpus is over.
                    self.spawn(inner, "lexical-finish", Self::finish_reindex);
                }
                return;
            }
            if now.origin == Some(at) && now.stamp.is_first() && engine.complete() {
                engine.follow(now.stamp, true);
                self.start_flusher(inner);
                return;
            }
            if now.stamp.is_first() && now.rows == 0 {
                engine.follow(now.stamp, false);
                let mut unsaved = self.unsaved();
                let marked = std::mem::take(&mut unsaved.now);
                unsaved.before.extend(marked);
                drop(unsaved);
                self.start_flusher(inner);
                return;
            }
        }
        self.reopen(inner, false);
    }

    /// Stop what runs, then open the files again, or rebuild when `rebuild`.
    pub(super) fn reopen(self: &Arc<Self>, inner: &mut Inner, rebuild: bool) {
        self.close(inner);
        // #14194: never beside another lane that has the directory now.
        // Read under `inner`, which [`Self::retire`] takes after it sets it.
        if self.retired.load(Ordering::SeqCst) || !super::owner::claim(self, false) {
            return;
        }
        self.state.send_replace(LaneState::Opening);
        self.spawn(inner, "lexical-open", move |lane, epoch| {
            lane.open_or_rebuild(epoch, rebuild)
        });
    }

    fn close(&self, inner: &mut Inner) {
        inner.epoch += 1;
        inner.base = None;
        inner.queued.clear();
        inner.queued_to = None;
        inner.retry_at = None;
        self.set_engine(inner, None);
        self.state.send_replace(LaneState::Closed);
    }

    /// Run `work` on its own thread; an error or a panic fails the lane.
    fn spawn(
        self: &Arc<Self>,
        inner: &mut Inner,
        name: &str,
        work: impl FnOnce(&Arc<Self>, u64) -> anyhow::Result<()> + Send + 'static,
    ) {
        let lane = Arc::clone(self);
        let epoch = inner.epoch;
        let spawned = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let run = std::panic::AssertUnwindSafe(|| work(&lane, epoch));
                let failure = match std::panic::catch_unwind(run) {
                    Ok(Ok(())) => return,
                    Ok(Err(e)) => format!("{e:#}"),
                    Err(_) => "the word index worker panicked".to_string(),
                };
                let mut inner = lane.lock();
                if inner.epoch == epoch {
                    lane.fail(&mut inner, failure);
                }
            });
        if let Err(e) = spawned {
            self.fail(inner, format!("start the word index worker: {e}"));
        }
    }

    /// Give up for now; the next query or write after a pause tries again.
    fn fail(&self, inner: &mut Inner, reason: String) {
        tracing::warn!(
            "index '{}': Tantivy word index unavailable ({reason}); search answers from \
             the other lanes, retry in {} s",
            self.index_id,
            RETRY_AFTER.as_secs()
        );
        self.close(inner);
        inner.last_error = Some(reason);
        inner.retry_at = Some(Instant::now() + RETRY_AFTER);
        self.state.send_replace(LaneState::Failed);
    }

    /// Start opening unless the lane is open, at work, or in its retry pause.
    fn open_if_due(self: &Arc<Self>, inner: &mut Inner) {
        let waiting = inner.retry_at.is_some_and(|t| Instant::now() < t);
        let state = *self.state.borrow();
        let idle = matches!(state, LaneState::Closed | LaneState::Failed);
        if idle && !waiting && inner.corpus.strong_count() > 0 {
            self.reopen(inner, false);
        }
    }

    /// The index can no longer be trusted: drop it and rebuild from redb.
    pub(super) fn rebuild(self: &Arc<Self>, inner: &mut Inner, reason: String) {
        tracing::warn!(
            "index '{}': rebuilding the Tantivy word index: {reason}",
            self.index_id
        );
        inner.rebuild_reason = Some(reason);
        self.reopen(inner, true);
    }

    /// `store` committed `changes`. Called under its change order lock.
    pub(crate) fn apply(self: &Arc<Self>, store: &CorpusStore, step: ChangeStep, changes: Changes) {
        let mut inner = self.lock();
        // A store that was swapped out may still finish a write.
        if !std::ptr::eq(inner.corpus.as_ptr(), store) {
            return;
        }
        if let Some(engine) = self.open_engine() {
            let ids: Vec<String> = changes.keys().cloned().collect();
            // A panic half way leaves the index half changed: rebuild as well.
            let save = std::panic::AssertUnwindSafe(|| engine.save(changes, step.after));
            match std::panic::catch_unwind(save) {
                Ok(Ok(())) => self.start_flusher(&mut inner),
                Ok(Err(e)) => self.rebuild(&mut inner, format!("save: {e:#}")),
                Err(_) => self.rebuild(&mut inner, "a save panicked".to_string()),
            }
            self.saved(ids.iter().map(String::as_str));
            drop(inner);
            self.relieve(&engine);
            return;
        }
        self.open_if_due(&mut inner);
        if matches!(*self.state.borrow(), LaneState::Failed | LaneState::Closed) {
            // Nothing will drain a queue; the next open sees the newer stamp.
            return;
        }
        if inner.base.is_none() {
            inner.base = step.before;
        }
        self.saved(changes.keys().map(String::as_str));
        inner.queued.extend(changes);
        inner.queued_to = Some(step.after);
    }

    /// `store` lost every chunk. Called under its change order lock.
    pub(crate) fn corpus_cleared(self: &Arc<Self>, store: &CorpusStore) {
        let mut inner = self.lock();
        if std::ptr::eq(inner.corpus.as_ptr(), store) {
            self.rebuild(&mut inner, "the corpus was cleared".to_string());
        }
    }

    /// The open index, waiting at most `budget` for the files to be opened.
    /// Never waits for a rebuild.
    async fn ready(self: &Arc<Self>, budget: Duration) -> Option<Arc<TantivyIndex>> {
        if let Some(engine) = self.open_engine() {
            return Some(engine);
        }
        let mut state = self.state.subscribe();
        if matches!(self.state(), LaneState::Closed | LaneState::Failed) {
            self.open_if_due(&mut self.lock());
        }
        let opened = state.wait_for(|s| *s != LaneState::Opening);
        // Both outcomes end in the same question: is it open now?
        drop(tokio::time::timeout(budget, opened).await);
        self.open_engine()
    }

    /// Wait until the lane is ready, however long an open or a rebuild takes;
    /// `Err` when it failed or was closed.
    ///
    /// Why: a session warm is over only when a search would get word hits.
    /// What: starts an open that is due, as a query does, and waits for it. A
    /// failure keeps no retry pause: the next search tries at once, as it would
    /// without the warm.
    /// Test: `service::server::tests_14194_joint`.
    pub(crate) async fn settled(self: &Arc<Self>) -> Result<(), String> {
        let mut state = self.state.subscribe();
        self.open_if_due(&mut self.lock());
        loop {
            let busy = |s: &LaneState| matches!(s, LaneState::Opening | LaneState::Rebuilding);
            drop(state.wait_for(|s| !busy(s)).await);
            // A reopen passes through `Closed`; only the state seen under the
            // lock counts.
            let mut inner = self.lock();
            let now = *self.state.borrow();
            match now {
                LaneState::Ready => return Ok(()),
                LaneState::Opening | LaneState::Rebuilding => {}
                LaneState::Closed => return Err("closed before it was ready".to_string()),
                LaneState::Failed => {
                    inner.retry_at = None;
                    let why = inner.last_error.clone();
                    return Err(why.unwrap_or_else(|| "it could not be opened".to_string()));
                }
            }
        }
    }

    /// Run `query` off the async threads. `None` means the word lane has no
    /// answer now, which the caller reports with its own answer; never an error.
    async fn ask<T: Send + 'static>(
        self: &Arc<Self>,
        budget: Duration,
        query: impl FnOnce(&TantivyIndex) -> anyhow::Result<T> + Send + 'static,
    ) -> Option<T> {
        let engine = self.ready(budget).await;
        match engine {
            Some(engine) => {
                let used = Arc::clone(&engine);
                match tokio::task::spawn_blocking(move || query(&used)).await {
                    Ok(Ok(answer)) => Some(answer),
                    Ok(Err(e)) => self.distrust(&engine, format!("query: {e:#}")),
                    Err(e) => self.distrust(&engine, format!("query: {e}")),
                }
            }
            None => None,
        }
    }

    /// Rebuild after a failed read, unless `engine` was already replaced.
    pub(super) fn distrust<T>(
        self: &Arc<Self>,
        engine: &Arc<TantivyIndex>,
        why: String,
    ) -> Option<T> {
        let mut inner = self.lock();
        if self.is_current(engine) {
            self.rebuild(&mut inner, why);
        }
        None
    }

    pub(super) fn is_current(&self, engine: &Arc<TantivyIndex>) -> bool {
        self.open_engine().is_some_and(|e| Arc::ptr_eq(&e, engine))
    }

    /// The best `k` chunks holding a word of `text`, in a fixed order, and
    /// whether some of them may have been matched by older words. `None`: no
    /// answer from this lane.
    pub async fn search(
        self: &Arc<Self>,
        text: &str,
        filter: WordFilter,
        k: usize,
        budget: Duration,
    ) -> Option<WordAnswer> {
        let text = text.to_string();
        let before = self.may_be_stale();
        let hits = self
            .ask(budget, move |index| index.search(&text, &filter, k))
            .await?;
        Some(WordAnswer {
            hits,
            stale: before || self.may_be_stale(),
        })
    }

    /// Chunks holding every word of `text`, and the live chunk count. `None`
    /// also when no word of `text` is indexed or older words may match: the
    /// caller then scans.
    pub async fn containing_all(
        self: &Arc<Self>,
        text: &str,
        budget: Duration,
    ) -> Option<(Vec<String>, u64)> {
        let text = text.to_string();
        let ids = self
            .ask(budget, move |index| index.containing_all(&text))
            .await
            .flatten();
        ids.filter(|_| !self.may_be_stale())
    }

    pub fn state(&self) -> LaneState {
        *self.state.borrow()
    }

    pub fn status(&self) -> LaneStatus {
        let engine = self.open_engine();
        let (rebuild_reason, last_error) = {
            let inner = self.lock();
            (inner.rebuild_reason.clone(), inner.last_error.clone())
        };
        LaneStatus {
            state: *self.state.borrow(),
            chunks: engine.as_ref().map(|e| e.live()),
            pending: engine.as_ref().map_or(0, |e| e.unflushed()),
            rebuild_reason,
            last_error,
        }
    }

    /// The index was deleted or parked: drop everything, keep nothing running.
    pub(crate) fn discard(&self) {
        let mut inner = self.lock();
        inner.corpus = Weak::new();
        self.close(&mut inner);
        drop(inner);
        super::owner::release(self);
    }

    /// Close for good. A handle that a park detached can attach a corpus again
    /// after its index was deleted, and must not write the files back.
    pub(super) fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
        self.discard();
    }

    /// The files must not be made, for `reason`: no query and no write tries
    /// again; the next [`Self::attach`] does.
    pub(crate) fn refuse(&self, reason: String) {
        tracing::error!(
            "index '{}': no Tantivy word index: {reason}; search answers from the other \
             lanes and reports the word lane degraded",
            self.index_id
        );
        self.discard();
        self.lock().last_error = Some(reason);
        self.state.send_replace(LaneState::Failed);
    }

    /// Another lane took over this one's directory. It opens again only when
    /// that lane is gone.
    pub(super) fn give_way(&self) {
        self.close(&mut self.lock());
    }

    /// The corpus is being taken out of the indexer. The index stays open; no
    /// worker reads the store from now on, except one that holds it already
    /// (see [`Self::readers_gone`]).
    pub(crate) fn detach(&self) {
        self.lock().corpus = Weak::new();
    }

    /// Wait, at most `bound`, until no worker holds a store this lane was
    /// detached or moved away from. `false` when the time ran out.
    ///
    /// Why: a reindex renames the corpus file and opens it again, which fails
    /// while redb still has it open for one page of a rebuild.
    pub(crate) async fn readers_gone(self: &Arc<Self>, bound: Duration) -> bool {
        let lane = Arc::clone(self);
        let quiet = tokio::task::spawn_blocking(move || {
            drop(lane.reading.lock().unwrap_or_else(PoisonError::into_inner));
        });
        matches!(tokio::time::timeout(bound, quiet).await, Ok(Ok(())))
    }

    /// redb refused the newest text of `ids`; answers may hold older words.
    pub(crate) fn mark_unsaved<'i>(&self, ids: impl Iterator<Item = &'i str>) {
        self.unsaved().now.extend(ids.map(str::to_string));
    }

    fn unsaved(&self) -> MutexGuard<'_, Unsaved> {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A forced reindex finished: what was refused before it no longer counts.
    pub(super) fn reindexed(&self) {
        self.unsaved().before.clear();
    }

    /// redb holds the newest text of `ids`, or they are deleted.
    pub(crate) fn saved<'i>(&self, ids: impl Iterator<Item = &'i str>) {
        let mut unsaved = self.unsaved();
        if unsaved.now.is_empty() && unsaved.before.is_empty() {
            return;
        }
        for id in ids {
            unsaved.now.remove(id);
            unsaved.before.remove(id);
        }
    }

    pub(super) fn may_be_stale(&self) -> bool {
        let unsaved = self.unsaved();
        !unsaved.now.is_empty() || !unsaved.before.is_empty()
    }

    /// Wait until no thread of a discarded lane writes files any more.
    pub(crate) fn wait_for_writers(&self) {
        drop(self.dir_lock.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// Indexes that use Tantivy in a test. The setting is process-wide, so setting
/// it for real would switch every test that runs beside this one.
#[cfg(test)]
pub(crate) static TANTIVY_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(test)]
impl LexicalLane {
    /// Rebuild although nothing is wrong.
    pub(crate) fn rebuild_now(self: &Arc<Self>) {
        self.rebuild(&mut self.lock(), "a test asked".to_string());
    }

    /// Run `hook` whenever a rebuild has read a page and still has the store.
    pub(crate) fn on_page_read(&self, hook: impl Fn() + Send + 'static) {
        *self.on_read.lock().unwrap() = Some(Box::new(hook));
    }

    pub(super) fn skip_retry_pause(&self) {
        self.lock().retry_at = None;
    }
}
