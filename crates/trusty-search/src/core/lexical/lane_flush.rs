//! When and how a lane writes its recent changes to disk (#14194).
//!
//! Why: a disk commit takes 150 to 800 ms, so saves only touch memory and are
//! written later in one batch. An index without changes must hold no writer.
//! What: one thread per index, only while it has unflushed changes. It flushes
//! at [`FLUSH_CHUNKS`] changes, [`FLUSH_AGE`] after the oldest, or on request.
//! At most [`DISK_WRITERS`] flushes run in the daemon. A failed flush keeps
//! the changes searchable, is shown in status and is tried again.
//! Test: `core::lexical::tests_lane`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError, TryLockError, Weak};
use std::time::Duration;

use super::index::{FlushError, TantivyIndex};
use super::lane::{Inner, LexicalLane};

/// Changed chunks that make a flush due.
const FLUSH_CHUNKS: usize = 1_000;
/// Age of the oldest change that makes a flush due.
const FLUSH_AGE: Duration = Duration::from_secs(60);
/// Unflushed chunks at which the writer itself flushes, so a fast reindex
/// cannot fill memory.
const RELIEF_CHUNKS: usize = 8_000;
const DISK_WRITERS: usize = 2;
const POLL: Duration = Duration::from_millis(200);
/// Pause after a failed flush.
const RETRY: Duration = Duration::from_secs(5);

/// Free places for a disk writer.
static FREE: (Mutex<usize>, Condvar) = (Mutex::new(DISK_WRITERS), Condvar::new());

struct WriterPlace;

impl WriterPlace {
    fn take() -> Self {
        let free = FREE.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut free = FREE
            .1
            .wait_while(free, |n| *n == 0)
            .unwrap_or_else(PoisonError::into_inner);
        *free -= 1;
        Self
    }
}

impl Drop for WriterPlace {
    fn drop(&mut self) {
        *FREE.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        FREE.1.notify_one();
    }
}

impl LexicalLane {
    /// Make sure unflushed changes reach the disk later.
    pub(super) fn start_flusher(self: &Arc<Self>, inner: &mut Inner) {
        let dirty = self.open_engine().is_some_and(|e| e.dirty());
        if inner.flusher_running || !dirty {
            return;
        }
        let lane = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("lexical-flush".to_string())
            .spawn(move || flusher(&lane));
        match spawned {
            Ok(_) => inner.flusher_running = true,
            // The next save tries again; until then the changes are in memory.
            Err(e) => inner.last_error = Some(format!("start the flush thread: {e}")),
        }
    }

    /// One look of the flush thread. `None`: nothing left to do.
    fn flush_if_due(self: &Arc<Self>) -> Option<Duration> {
        let engine = {
            let mut inner = self.lock();
            match self.open_engine().filter(|e| e.dirty()) {
                Some(engine) => engine,
                None => {
                    inner.flusher_running = false;
                    self.flush_now.store(false, Ordering::Relaxed);
                    return None;
                }
            }
        };
        let asked = self.flush_now.load(Ordering::Relaxed);
        if !asked && !engine.flush_due(FLUSH_CHUNKS, FLUSH_AGE) {
            return Some(POLL);
        }
        let _dir = self.dir_lock.lock().unwrap_or_else(PoisonError::into_inner);
        Some(if self.flush_engine(&engine) {
            POLL
        } else {
            RETRY
        })
    }

    /// Flush `engine` if it is still the lane's own. Needs `dir_lock`.
    fn flush_engine(self: &Arc<Self>, engine: &Arc<TantivyIndex>) -> bool {
        if !self.is_current(engine) {
            return true;
        }
        let _place = WriterPlace::take();
        // #14194: after a panic the changes are in no list any more: rebuild.
        let flush = std::panic::AssertUnwindSafe(|| engine.flush());
        let flushed = std::panic::catch_unwind(flush)
            .unwrap_or_else(|_| Err(FlushError::Broken(anyhow::anyhow!("the flush panicked"))));
        match flushed {
            Ok(chunks) => {
                tracing::debug!("index '{}': flushed {chunks} chunks", self.index_id);
                true
            }
            Err(FlushError::Retry(e)) if !self.dir.join("meta.json").exists() => {
                self.distrust::<()>(engine, format!("the files are gone: {e:#}"));
                true
            }
            Err(FlushError::Retry(e)) => {
                tracing::warn!(
                    "index '{}': word index flush failed ({e:#}); the changes stay \
                     searchable and are written again later",
                    self.index_id
                );
                let mut inner = self.lock();
                inner.last_error = Some(format!("flush: {e:#}"));
                // The flush thread may have ended while this flush ran.
                self.start_flusher(&mut inner);
                false
            }
            Err(FlushError::Broken(e)) => {
                self.distrust::<()>(engine, format!("flush: {e:#}"));
                true
            }
        }
    }

    /// Ask for a flush soon: the index is idle or memory is short.
    pub fn flush_soon(&self) {
        if self.open_engine().is_some_and(|e| e.dirty()) {
            self.flush_now.store(true, Ordering::Relaxed);
        }
    }

    /// Write every change now. `true` when the files describe the index.
    pub fn flush_blocking(self: &Arc<Self>) -> bool {
        let _dir = self.dir_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(engine) = self.open_engine() else {
            return false;
        };
        self.flush_engine(&engine) && self.is_current(&engine)
    }

    /// Flush on the writing thread when too much waits in memory. Skipped when
    /// a flush, an open or a rebuild already runs, which also rules out a
    /// deadlock with a rebuild that waits for the caller's change order.
    pub(super) fn relieve(self: &Arc<Self>, engine: &Arc<TantivyIndex>) {
        if engine.unflushed() < RELIEF_CHUNKS {
            return;
        }
        let _dir = match self.dir_lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        self.flush_engine(engine);
    }

    /// `true` while the index holds a Tantivy writer.
    pub fn has_writer(&self) -> bool {
        self.open_engine().is_some_and(|e| e.has_writer())
    }
}

fn flusher(lane: &Weak<LexicalLane>) {
    // A dropped lane ends the thread; unflushed changes then mean a rebuild.
    while let Some(pause) = lane.upgrade().and_then(|l| l.flush_if_due()) {
        std::thread::sleep(pause);
    }
}
