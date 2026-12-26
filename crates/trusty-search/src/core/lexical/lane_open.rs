//! Opening, checking and rebuilding the files of a lane (#14194).
//!
//! Why: redb is the source of truth. Files that are missing, damaged or behind
//! are replaced from it, never repaired and never reported to a user.
//! What: [`LexicalLane::open_or_rebuild`] runs on its own thread. A rebuild
//! reads redb in pages into `lexical.building` and swaps the directory in when
//! it is whole. Chunks changed meanwhile wait in the lane's queue and are
//! applied before the first query. [`LexicalLane::finish_reindex`] drops the
//! chunks a forced reindex left behind.
//! Test: `core::lexical::tests_lane`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use anyhow::{Context, Result};

use super::index::{Builder, TantivyIndex};
use super::lane::{LaneState, LexicalLane};
use super::Changes;
use crate::core::corpus::{ChangeStamp, CorpusStore};

/// Rows a rebuild reads per redb transaction.
const PAGE: usize = 1_000;

/// One rebuild runs at a time in the daemon.
static REBUILD: Mutex<()> = Mutex::new(());

/// Let every rebuild wait in its queue, as behind another index's long one,
/// until the returned sender is dropped.
#[cfg(test)]
pub(crate) fn hold_rebuilds() -> std::sync::mpsc::Sender<()> {
    let (free, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _queue = REBUILD.lock().unwrap_or_else(PoisonError::into_inner);
        held.send(()).unwrap();
        let _ = wait.recv();
    });
    is_held.recv().unwrap();
    free
}

impl LexicalLane {
    /// Bring the lane to `Ready`. Returns early when `epoch` is over.
    pub(super) fn open_or_rebuild(self: &Arc<Self>, epoch: u64, rebuild: bool) -> Result<()> {
        if !rebuild {
            let _dir = self.dir_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some((stamp, rows)) = self.begin(epoch, false)? else {
                return Ok(());
            };
            match TantivyIndex::open(&self.dir, &stamp, rows) {
                Ok(index) => return self.go_live(epoch, index),
                Err(reject) => {
                    tracing::info!(
                        "index '{}': rebuilding the Tantivy word index: {}",
                        self.index_id,
                        reject.reason
                    );
                    if reject.damaged {
                        set_aside(&self.dir)?;
                    }
                    let mut inner = self.lock();
                    if inner.epoch != epoch {
                        return Ok(());
                    }
                    inner.rebuild_reason = Some(reject.reason);
                }
            }
        }
        {
            let inner = self.lock();
            if inner.epoch != epoch {
                return Ok(());
            }
            self.state.send_replace(LaneState::Rebuilding);
        }
        // The queue for a rebuild is waited in without `dir_lock`, so a park or
        // a delete never waits for another index's rebuild.
        let _one = REBUILD.lock().unwrap_or_else(PoisonError::into_inner);
        let _dir = self.dir_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((stamp, _)) = self.begin(epoch, true)? else {
            return Ok(());
        };
        let started = Instant::now();
        let Some(docs) = self.build_files(epoch, &stamp)? else {
            return Ok(());
        };
        let index = TantivyIndex::open(&self.dir, &stamp, None)
            .map_err(|r| anyhow::anyhow!("open the rebuilt index: {}", r.reason))?;
        tracing::info!(
            "index '{}': Tantivy word index rebuilt from redb, {docs} chunks in {} ms",
            self.index_id,
            started.elapsed().as_millis()
        );
        self.go_live(epoch, index)
    }

    /// The change the files must match, and redb's row count when nothing has
    /// changed since. `current` starts the queue again from redb as it is now.
    /// `None` when `epoch` is over or the corpus is gone.
    fn begin(&self, epoch: u64, current: bool) -> Result<Option<(ChangeStamp, Option<u64>)>> {
        let _reading = self.start_reading();
        let Some(corpus) = self.corpus_of(epoch) else {
            return Ok(None);
        };
        corpus.with_change_state(|now| {
            let mut inner = self.lock();
            if inner.epoch != epoch {
                return None;
            }
            if current {
                inner.queued.clear();
                inner.queued_to = None;
                inner.base = None;
            }
            match inner.base {
                Some(base) => Some((base, None)),
                None => {
                    inner.base = Some(now.stamp);
                    Some((now.stamp, Some(now.rows)))
                }
            }
        })
    }

    /// Must be held, and taken first, while a worker has the corpus store:
    /// [`Self::readers_gone`] waits for it.
    fn start_reading(&self) -> MutexGuard<'_, ()> {
        self.reading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The corpus while `epoch` lasts. Kept only briefly: a park or a swap
    /// waits until every reference to the store is gone.
    fn corpus_of(&self, epoch: u64) -> Option<Arc<CorpusStore>> {
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return None;
        }
        let corpus = inner.corpus.upgrade();
        if corpus.is_none() && self.open_engine().is_none() {
            // Detached. The next attach, query or write starts again.
            inner.base = None;
            inner.queued.clear();
            inner.queued_to = None;
            self.state.send_replace(LaneState::Closed);
        }
        corpus
    }

    /// Write redb's chunks to new files and swap them in.
    fn build_files(&self, epoch: u64, stamp: &ChangeStamp) -> Result<Option<u64>> {
        let building = sibling(&self.dir, "building");
        remove_dir(&building)?;
        std::fs::create_dir_all(&building)
            .with_context(|| format!("create {}", building.display()))?;
        let mut builder = Builder::create(&building)?;
        let (mut last, mut docs, mut unreadable) = (None::<String>, 0u64, 0u64);
        loop {
            let reading = self.start_reading();
            let Some(corpus) = self.corpus_of(epoch) else {
                drop(builder);
                remove_dir(&building)?;
                return Ok(None);
            };
            let page = corpus.lexical_page(last.as_deref(), PAGE)?;
            #[cfg(test)]
            if let Some(hook) = &*self.on_read.lock().unwrap_or_else(PoisonError::into_inner) {
                hook();
            }
            drop(corpus);
            drop(reading);
            for (id, text) in &page.docs {
                builder.add(id, text)?;
            }
            docs += page.docs.len() as u64;
            unreadable += page.unreadable;
            match page.last {
                Some(key) => last = Some(key),
                None => break,
            }
        }
        builder.finish(stamp, unreadable)?;
        // The inner lock keeps a delete from racing the swap.
        let inner = self.lock();
        if inner.epoch != epoch {
            drop(inner);
            remove_dir(&building)?;
            return Ok(None);
        }
        remove_dir(&self.dir)?;
        std::fs::rename(&building, &self.dir)
            .with_context(|| format!("swap in {}", self.dir.display()))?;
        Ok(Some(docs))
    }

    /// Apply what changed meanwhile, then let queries in.
    fn go_live(self: &Arc<Self>, epoch: u64, index: TantivyIndex) -> Result<()> {
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return Ok(());
        }
        let queued = std::mem::take(&mut inner.queued);
        if let Some(stamp) = inner.queued_to.take() {
            index.save(queued, stamp)?;
        }
        inner.base = None;
        inner.last_error = None;
        self.set_engine(&mut inner, Some(Arc::new(index)));
        self.state.send_replace(LaneState::Ready);
        self.start_flusher(&mut inner);
        Ok(())
    }

    /// Drop the chunks the new corpus of a forced reindex does not hold.
    ///
    /// Why: during that reindex the index keeps the old chunks beside the new
    /// ones, as the in-memory one does.
    /// What: under the store's change order, so no chunk written meanwhile is
    /// taken for a left-over. A chunk missing from the index means it followed
    /// the reindex wrongly; it is then rebuilt.
    pub(super) fn finish_reindex(self: &Arc<Self>, epoch: u64) -> Result<()> {
        let _reading = self.start_reading();
        let (Some(corpus), Some(engine)) = (self.corpus_of(epoch), self.open_engine()) else {
            return Ok(());
        };
        corpus.with_change_state(|now| -> Result<()> {
            let kept = corpus.list_chunk_ids()?;
            let held = engine.all_ids()?;
            let extra: Changes = held
                .iter()
                .filter(|id| !kept.contains(*id))
                .map(|id| (id.clone(), None))
                .collect();
            let mut inner = self.lock();
            if inner.epoch != epoch || !self.is_current(&engine) {
                return Ok(());
            }
            if held.len() - extra.len() != kept.len() {
                self.rebuild(&mut inner, "chunks missing after a reindex".to_string());
                return Ok(());
            }
            engine.save(extra, now.stamp)?;
            self.reindexed();
            engine.follow(now.stamp, true);
            self.start_flusher(&mut inner);
            Ok(())
        })?
    }
}

/// `<dir>.<suffix>` beside the live directory.
pub(super) fn sibling(dir: &Path, suffix: &str) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    dir.with_file_name(name)
}

/// Keep the newest damaged files for a look, and only those.
fn set_aside(dir: &Path) -> Result<()> {
    let damaged = sibling(dir, "damaged");
    remove_dir(&damaged)?;
    std::fs::rename(dir, &damaged)
        .with_context(|| format!("move damaged files to {}", damaged.display()))
}

fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}
