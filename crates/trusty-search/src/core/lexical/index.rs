//! The Tantivy word index: mapped files plus one small index in memory.
//!
//! Why: a disk commit is too slow for each saved file, and an index that lives
//! only in memory is what this replaces (#14194).
//! What: [`TantivyIndex::save`] writes to the in-memory part only; the disk
//! versions of changed chunks are hidden at once. [`TantivyIndex::flush`]
//! writes the changes to disk while saves go on. A query reads one
//! [`Snapshot`]; saves and flushes swap it whole. `stamp` is the redb change
//! the index has reached; each disk commit records the one it covers.
//! Test: `core::lexical::tests`.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tantivy::index::SegmentComponent;
use tantivy::merge_policy::LogMergePolicy;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy};

use super::hidden::HiddenDocs;
use super::schema::{register, schema, CommitRecord, Fields};
use super::snapshot::Snapshot;
use super::{Changes, WordFilter};
use crate::core::corpus::ChangeStamp;

/// Tantivy's minimum writer budget; used by the recent part and by a flush.
const SMALL_WRITER_BYTES: usize = 15_000_000;
/// Writer budget of a full build.
const BUILD_WRITER_BYTES: usize = 64_000_000;
/// Merge a segment once this share of it is deleted.
const DELETED_SHARE: f32 = 0.3;

fn new_writer(index: &Index, bytes: usize) -> Result<IndexWriter> {
    let writer: IndexWriter = index.writer_with_num_threads(1, bytes)?;
    let mut policy = LogMergePolicy::default();
    policy.set_del_docs_ratio_before_merge(DELETED_SHARE);
    writer.set_merge_policy(Box::new(policy));
    Ok(writer)
}

fn new_reader(index: &Index) -> Result<IndexReader> {
    let builder = index.reader_builder();
    // Manual: no watcher thread per index.
    Ok(builder.reload_policy(ReloadPolicy::Manual).try_into()?)
}

fn commit(writer: &mut IndexWriter, record: &CommitRecord) -> Result<()> {
    let mut prepared = writer.prepare_commit()?;
    prepared.set_payload(&record.to_payload()?);
    prepared.commit()?;
    Ok(())
}

/// The in-memory part. It exists only while there are unflushed changes.
struct Recent {
    writer: IndexWriter,
    reader: IndexReader,
}

impl Recent {
    fn new() -> Result<Self> {
        let index = Index::create_in_ram(schema());
        register(&index);
        Ok(Self {
            writer: new_writer(&index, SMALL_WRITER_BYTES)?,
            reader: new_reader(&index)?,
        })
    }

    fn apply(&mut self, fields: &Fields, changes: &Changes) -> Result<()> {
        fields.apply(&self.writer, changes)?;
        self.writer.commit()?;
        self.reader.reload()?;
        Ok(())
    }
}

struct State {
    recent: Option<Recent>,
    /// Changed since the last flush started.
    pending: Changes,
    /// Being written to disk now.
    flushing: Arc<Changes>,
    hidden: HiddenDocs,
    /// The redb change this index has reached.
    stamp: ChangeStamp,
    /// `false` while the index may hold chunks its corpus does not.
    complete: bool,
    /// The stamp or completeness moved without a chunk change.
    record_moved: bool,
    oldest: Option<Instant>,
    /// redb rows that could not be decoded when the index was built.
    unreadable: u64,
}

/// Points of a flush where saves and queries must still be right.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FlushStage {
    /// The changes are taken; the disk does not have them.
    BeforeCommit,
    /// The disk has them; queries do not read them there yet.
    AfterCommit,
}

#[cfg(test)]
type StageHook = Box<dyn Fn(FlushStage) -> Result<()> + Send>;

/// Why a flush did not finish.
pub(super) enum FlushError {
    /// Nothing reached the disk; the changes are still pending and searchable.
    Retry(anyhow::Error),
    /// The index can no longer be trusted and must be rebuilt.
    Broken(anyhow::Error),
}

/// Why the files on disk cannot be served.
pub(super) struct Reject {
    pub(super) reason: String,
    /// The files are damaged, not just out of date.
    pub(super) damaged: bool,
}

/// Disk part, recent part, and the snapshot queries read.
pub(super) struct TantivyIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
    snapshot: RwLock<Arc<Snapshot>>,
    state: Mutex<State>,
    flush_lock: Mutex<()>,
    /// Lets a test hold or fail a flush at a known stage.
    #[cfg(test)]
    pub(super) on_flush: Mutex<Option<StageHook>>,
}

/// A new index being written; [`Builder::finish`] makes it openable.
pub(super) struct Builder {
    writer: IndexWriter,
    fields: Fields,
    docs: u64,
}

impl Builder {
    /// Start a new index in `dir`, which must exist and be empty.
    pub(super) fn create(dir: &Path) -> Result<Self> {
        let index = Index::create_in_dir(dir, schema())?;
        register(&index);
        Ok(Self {
            fields: Fields::of(&index.schema())?,
            writer: new_writer(&index, BUILD_WRITER_BYTES)?,
            docs: 0,
        })
    }

    pub(super) fn add(&mut self, id: &str, text: &str) -> Result<()> {
        self.docs += 1;
        self.fields.add(&self.writer, id, text)
    }

    /// Commit everything as the state of redb at `stamp`.
    pub(super) fn finish(mut self, stamp: &ChangeStamp, unreadable: u64) -> Result<()> {
        let record = CommitRecord::new(stamp, self.docs, unreadable, true);
        commit(&mut self.writer, &record)?;
        self.writer.wait_merging_threads()?;
        Ok(())
    }
}

impl TantivyIndex {
    /// Open the files in `dir` if they are whole and describe `expected`.
    ///
    /// What: checks that every file a segment names is there with its
    /// checksum, then the commit record, then the live chunk count against the
    /// record and, when given, against redb's `rows`.
    pub(super) fn open(
        dir: &Path,
        expected: &ChangeStamp,
        rows: Option<u64>,
    ) -> Result<Self, Reject> {
        let damaged = |e: anyhow::Error| Reject {
            reason: format!("unreadable files: {e:#}"),
            damaged: true,
        };
        let stale = |reason: String| Reject {
            reason,
            damaged: false,
        };
        if !dir.join("meta.json").is_file() {
            return Err(stale("no index files".to_string()));
        }
        let (index, record) = Self::read_checked(dir).map_err(damaged)?;
        record.check(expected).map_err(stale)?;
        let live = record.live;
        if rows.is_some_and(|rows| rows != live + record.unreadable) {
            tracing::error!(
                ?rows,
                live,
                "lexical: change numbers match but chunk counts differ; this is a defect"
            );
            return Err(stale("chunk counts differ at the same change".to_string()));
        }
        let this = Self::serve(index, *expected, record.unreadable).map_err(damaged)?;
        let found = this.live();
        if found != live {
            let e = anyhow::anyhow!("{found} live chunks, the commit record says {live}");
            return Err(damaged(e));
        }
        Ok(this)
    }

    fn read_checked(dir: &Path) -> Result<(Index, CommitRecord)> {
        let index = Index::open_in_dir(dir)?;
        let metas = index.load_metas()?;
        // Tantivy also lists the deletes file of a segment that has none. Every
        // other listed file must be there; a reader opens without some of them.
        let no_deletes: Vec<_> = metas
            .segments
            .iter()
            .filter(|s| !s.has_deletes())
            .map(|s| s.relative_path(SegmentComponent::Delete))
            .collect();
        for file in metas.list_segment_files() {
            if no_deletes.contains(&file) {
                continue;
            }
            let whole = index
                .directory()
                .validate_checksum(&file)
                .with_context(|| format!("check {}", file.display()))?;
            anyhow::ensure!(whole, "checksum of {} differs", file.display());
        }
        let payload = metas.payload.context("no commit record")?;
        let record = serde_json::from_str(&payload).context("decode the commit record")?;
        Ok((index, record))
    }

    fn serve(index: Index, stamp: ChangeStamp, unreadable: u64) -> Result<Self> {
        register(&index);
        let reader = new_reader(&index)?;
        let fields = Fields::of(&index.schema())?;
        let snapshot = Snapshot {
            fields,
            disk: reader.searcher(),
            recent: None,
            hidden: HiddenDocs::default(),
        };
        Ok(Self {
            fields,
            index,
            reader,
            snapshot: RwLock::new(Arc::new(snapshot)),
            state: Mutex::new(State {
                recent: None,
                pending: Changes::new(),
                flushing: Arc::default(),
                hidden: HiddenDocs::default(),
                stamp,
                complete: true,
                record_moved: false,
                oldest: None,
                unreadable,
            }),
            flush_lock: Mutex::default(),
            #[cfg(test)]
            on_flush: Mutex::default(),
        })
    }

    /// A panic while the lock was held ends in a rebuild by the lane, so the
    /// value is only ever read again on that way.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> Arc<Snapshot> {
        let snapshot = self.snapshot.read();
        Arc::clone(&snapshot.unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn stamp(&self) -> ChangeStamp {
        self.lock().stamp
    }

    pub(super) fn complete(&self) -> bool {
        self.lock().complete
    }

    /// Chunks changed since the last disk commit.
    pub(super) fn unflushed(&self) -> usize {
        let state = self.lock();
        state.pending.len() + state.flushing.len()
    }

    /// `true` when changes are not on disk yet, also while a flush writes them:
    /// it can fail and give them back.
    pub(super) fn dirty(&self) -> bool {
        let state = self.lock();
        !state.pending.is_empty() || !state.flushing.is_empty() || state.record_moved
    }

    /// `true` when `chunks` changes wait, or the oldest waits for `age`.
    pub(super) fn flush_due(&self, chunks: usize, age: Duration) -> bool {
        let state = self.lock();
        state.pending.len() >= chunks || state.oldest.is_some_and(|t| t.elapsed() >= age)
    }

    pub(super) fn live(&self) -> u64 {
        self.current().live()
    }

    pub(super) fn has_writer(&self) -> bool {
        self.lock().recent.is_some()
    }

    /// The index now follows the corpus at `stamp`; its chunks do not change.
    pub(super) fn follow(&self, stamp: ChangeStamp, complete: bool) {
        let mut state = self.lock();
        state.stamp = stamp;
        state.complete = complete;
        state.record_moved = true;
        state.oldest.get_or_insert_with(Instant::now);
    }

    /// Apply `changes`, visible to the next query, as redb change `stamp`.
    ///
    /// On an error the in-memory part may hold half of them: rebuild.
    pub(super) fn save(&self, changes: Changes, stamp: ChangeStamp) -> Result<()> {
        let mut state = self.lock();
        if !changes.is_empty() {
            let mut recent = match state.recent.take() {
                Some(recent) => recent,
                None => Recent::new()?,
            };
            recent.apply(&self.fields, &changes)?;
            state.recent = Some(recent);
            // #14194: only this save's ids are looked up; queries reuse the list.
            let disk = self.current();
            state.hidden = state
                .hidden
                .with(&disk.disk, &self.fields, changes.keys())?;
            state.pending.extend(changes);
        }
        state.stamp = stamp;
        state.record_moved = true;
        state.oldest.get_or_insert_with(Instant::now);
        let disk = self.current().disk.clone();
        self.publish(&state, disk);
        Ok(())
    }

    fn publish(&self, state: &State, disk: tantivy::Searcher) {
        let next = Arc::new(Snapshot {
            fields: self.fields,
            disk,
            recent: state.recent.as_ref().map(|r| r.reader.searcher()),
            hidden: state.hidden.clone(),
        });
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = next;
    }

    /// Read the disk part again and hide what has changed since its commit.
    fn reload(&self, state: &mut State) -> Result<()> {
        self.reader.reload()?;
        let disk = self.reader.searcher();
        let changed = state.flushing.keys().chain(state.pending.keys());
        state.hidden = HiddenDocs::default().with(&disk, &self.fields, changed)?;
        self.publish(state, disk);
        Ok(())
    }

    #[cfg(test)]
    fn reached(&self, stage: FlushStage) -> Result<()> {
        let hook = self.on_flush.lock().unwrap_or_else(PoisonError::into_inner);
        hook.as_ref().map_or(Ok(()), |f| f(stage))
    }

    /// Write every pending change to disk. Saves continue meanwhile.
    pub(super) fn flush(&self) -> Result<usize, FlushError> {
        let _one = self
            .flush_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (batch, record) = {
            let mut state = self.lock();
            if state.pending.is_empty() && !state.record_moved {
                return Ok(0);
            }
            let live = self.live();
            let record = CommitRecord::new(&state.stamp, live, state.unreadable, state.complete);
            state.flushing = Arc::new(std::mem::take(&mut state.pending));
            state.record_moved = false;
            state.oldest = None;
            (Arc::clone(&state.flushing), record)
        };
        let writer = self.commit_to_disk(&batch, &record).map_err(|e| {
            let mut state = self.lock();
            let newer = std::mem::take(&mut state.pending);
            state.pending = (*batch).clone();
            state.pending.extend(newer);
            state.flushing = Arc::default();
            state.record_moved = true;
            state.oldest = Some(Instant::now());
            FlushError::Retry(e)
        })?;
        self.after_commit(writer).map_err(FlushError::Broken)?;
        Ok(batch.len())
    }

    /// Switch queries to the committed files, then again after merges.
    fn after_commit(&self, writer: IndexWriter) -> Result<()> {
        #[cfg(test)]
        self.reached(FlushStage::AfterCommit)?;
        let old = {
            let mut state = self.lock();
            // Changes saved during the flush move to a new in-memory part.
            let next = if state.pending.is_empty() {
                None
            } else {
                let mut r = Recent::new()?;
                r.apply(&self.fields, &state.pending)?;
                Some(r)
            };
            let old = std::mem::replace(&mut state.recent, next);
            state.flushing = Arc::default();
            self.reload(&mut state)?;
            old
        };
        drop(old);
        writer.wait_merging_threads()?;
        self.reload(&mut self.lock())
    }

    fn commit_to_disk(&self, batch: &Changes, record: &CommitRecord) -> Result<IndexWriter> {
        #[cfg(test)]
        self.reached(FlushStage::BeforeCommit)?;
        let mut writer = new_writer(&self.index, SMALL_WRITER_BYTES)?;
        self.fields.apply(&writer, batch)?;
        commit(&mut writer, record)?;
        Ok(writer)
    }

    /// The best `k` chunks for `text`, best first, equal scores by chunk id.
    pub(super) fn search(
        &self,
        text: &str,
        filter: &WordFilter,
        k: usize,
    ) -> Result<Vec<(String, f32)>> {
        self.current().search(text, filter, k)
    }

    /// Chunks holding every word of `text`, and the live chunk count.
    pub(super) fn containing_all(&self, text: &str) -> Result<Option<(Vec<String>, u64)>> {
        let snapshot = self.current();
        let ids = snapshot.containing_all(text)?;
        Ok(ids.map(|ids| (ids.into_iter().collect(), snapshot.live())))
    }

    /// Every live chunk id.
    pub(super) fn all_ids(&self) -> Result<std::collections::BTreeSet<String>> {
        self.current().all_ids()
    }

    #[cfg(test)]
    pub(super) fn matching(
        &self,
        text: &str,
        filter: &WordFilter,
    ) -> Result<std::collections::BTreeSet<String>> {
        self.current().matching(text, filter)
    }
}
