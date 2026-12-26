//! The change number redb carries for the Tantivy word index (#14194).
//!
//! Why: the word index is a second set of files. After a kill it may describe
//! an older state than redb, and chunk ids are line positions, so counts cannot
//! show an edited chunk. A number written in the same transaction as every
//! chunk change can.
//! What: [`ChangeStamp`] in `_meta`; [`stamp_change`], which every store method
//! that changes chunks calls inside its transaction; and [`ChangeOrder`], the
//! per-store lock that hands each committed change to the word index in commit
//! order. It is written with either word engine, so a daemon that ran on
//! `memory` for a while is noticed after a switch back.
//! Test: `core::lexical::tests_lane::every_chunk_write_reaches_the_word_index`.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, WriteTransaction};

use super::store_impl::CorpusStore;
use super::tables::CHUNKS_TABLE;
use crate::core::chunker::RawChunk;
use crate::core::indexer::CodeIndexer;
use crate::core::lexical::{Changes, LexicalLane};
use crate::core::migration::META_TABLE;

const META_KEY_CHANGE: &str = "lexical_change";
/// The stamp of the corpus a staging corpus was copied from.
const META_KEY_ORIGIN: &str = "lexical_origin";

/// Which state of which corpus: the corpus id, a number that goes up by one
/// with each change, and a random part, so a restored redb backup that reaches
/// the same number again is still seen as different.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeStamp {
    corpus: u128,
    number: u64,
    nonce: u64,
}

impl ChangeStamp {
    /// The stamp of a new corpus that has had no change.
    pub(crate) fn first() -> Self {
        Self {
            corpus: uuid::Uuid::new_v4().as_u128(),
            number: 0,
            nonce: 0,
        }
    }

    /// The stamp of the change after this one.
    pub(crate) fn next(self) -> Self {
        Self {
            number: self.number.wrapping_add(1),
            nonce: uuid::Uuid::new_v4().as_u64_pair().1,
            ..self
        }
    }

    /// `true` when this corpus has had no chunk change yet.
    pub(crate) fn is_first(self) -> bool {
        self.number == 0
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[..16].copy_from_slice(&self.corpus.to_le_bytes());
        out[16..24].copy_from_slice(&self.number.to_le_bytes());
        out[24..].copy_from_slice(&self.nonce.to_le_bytes());
        out
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let part = |r: std::ops::Range<usize>| bytes.get(r);
        (bytes.len() == 32).then_some(())?;
        Some(Self {
            corpus: u128::from_le_bytes(part(0..16)?.try_into().ok()?),
            number: u64::from_le_bytes(part(16..24)?.try_into().ok()?),
            nonce: u64::from_le_bytes(part(24..32)?.try_into().ok()?),
        })
    }
}

impl fmt::Display for ChangeStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:032x}/{}/{:016x}",
            self.corpus, self.number, self.nonce
        )
    }
}

/// One committed step: the stamp before (if any) and after.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChangeStep {
    pub(crate) before: Option<ChangeStamp>,
    pub(crate) after: ChangeStamp,
}

/// Move the stamp inside `txn`. An unreadable stamp counts as none, which
/// starts a new corpus id and so forces a rebuild of the word index.
pub(super) fn stamp_change(txn: &WriteTransaction) -> Result<ChangeStep> {
    let mut meta = txn.open_table(META_TABLE).context("open _meta table")?;
    let before = meta
        .get(META_KEY_CHANGE)
        .context("read the change stamp")?
        .and_then(|v| ChangeStamp::from_bytes(v.value()));
    let after = before.unwrap_or_else(ChangeStamp::first).next();
    meta.insert(META_KEY_CHANGE, after.to_bytes().as_slice())
        .context("write the change stamp")?;
    Ok(ChangeStep { before, after })
}

/// [`stamp_change`] when a row changed; `None` leaves the number as it is.
pub(super) fn stamp_if_changed(
    txn: &WriteTransaction,
    changed: &[&RawChunk],
) -> Result<Option<ChangeStep>> {
    match changed {
        [] => Ok(None),
        _ => stamp_change(txn).map(Some),
    }
}

/// Write `chunks` and return those whose stored bytes were different.
///
/// Why: every stop writes all resident chunks again. Counted as changes, they
/// would send the whole word index to disk, or make the next start rebuild it.
/// Test: `core::lexical::tests_lane::writing_the_same_rows_again_changes_nothing`.
pub(super) fn insert_chunks<'c>(
    table: &mut redb::Table<'_, &'static str, &'static [u8]>,
    chunks: &'c [RawChunk],
) -> Result<Vec<&'c RawChunk>> {
    let mut changed = Vec::new();
    for chunk in chunks {
        let bytes =
            serde_json::to_vec(chunk).with_context(|| format!("serialize chunk {}", chunk.id))?;
        let before = table
            .insert(chunk.id.as_str(), bytes.as_slice())
            .with_context(|| format!("insert chunk {}", chunk.id))?;
        if before.is_none_or(|b| b.value() != bytes.as_slice()) {
            changed.push(chunk);
        }
    }
    Ok(changed)
}

/// Give a staging corpus its own identity and record what it was copied from.
///
/// Why: an incremental reindex starts from an exact copy, so the word index of
/// the live corpus is right for it too and need not be rebuilt.
pub(super) fn stamp_copy(txn: &WriteTransaction, source: Option<&[u8]>) -> Result<()> {
    let mut meta = txn.open_table(META_TABLE).context("open _meta table")?;
    meta.insert(META_KEY_CHANGE, ChangeStamp::first().to_bytes().as_slice())
        .context("write the change stamp")?;
    if let Some(origin) = source {
        meta.insert(META_KEY_ORIGIN, origin)
            .context("write the origin stamp")?;
    }
    Ok(())
}

/// The change key, for [`CorpusStore::copy_all_from`] to read at the source.
pub(super) const SOURCE_KEY: &str = META_KEY_CHANGE;

/// Per-store lock over "commit a chunk change, then tell the word index".
#[derive(Default)]
pub(super) struct ChangeSink(Mutex<Option<Arc<LexicalLane>>>);

/// Held by a store method from before its transaction until the change is told.
pub(super) struct ChangeOrder<'a>(MutexGuard<'a, Option<Arc<LexicalLane>>>);

impl ChangeOrder<'_> {
    fn tell(&self, store: &CorpusStore, step: ChangeStep, changes: impl FnOnce() -> Changes) {
        if let Some(lane) = self.0.as_ref() {
            lane.apply(store, step, changes());
        }
    }

    /// `written` are in redb now; `changed` of them were different before.
    pub(super) fn upserted(
        &self,
        store: &CorpusStore,
        step: Option<ChangeStep>,
        changed: &[&RawChunk],
        written: &[RawChunk],
    ) {
        if let Some(step) = step {
            self.moved(store, step, &[], changed);
        }
        self.saved(written.iter().map(|c| c.id.as_str()));
    }

    /// redb holds what the indexer last sent for `ids`.
    pub(super) fn saved<'i>(&self, ids: impl Iterator<Item = &'i str>) {
        if let Some(lane) = self.0.as_ref() {
            lane.saved(ids);
        }
    }

    /// `ids` were deleted, then `chunks` inserted.
    pub(super) fn moved(
        &self,
        store: &CorpusStore,
        step: ChangeStep,
        ids: &[String],
        chunks: &[&RawChunk],
    ) {
        self.tell(store, step, || {
            let mut out: Changes = ids.iter().map(|id| (id.clone(), None)).collect();
            let text = |c: &&RawChunk| (c.id.clone(), Some(CodeIndexer::bm25_doc_text(c)));
            out.extend(chunks.iter().map(text));
            out
        });
    }

    /// Every chunk was deleted.
    pub(super) fn cleared(&self, store: &CorpusStore) {
        if let Some(lane) = self.0.as_ref() {
            lane.corpus_cleared(store);
        }
    }
}

/// The corpus state the word index is compared with.
pub(crate) struct ChangeState {
    pub(crate) stamp: ChangeStamp,
    /// What a staging corpus was copied from.
    pub(crate) origin: Option<ChangeStamp>,
    pub(crate) rows: u64,
}

impl CorpusStore {
    pub(super) fn change_order(&self) -> ChangeOrder<'_> {
        // The guarded value is one `Option`; a panic cannot leave it half set.
        ChangeOrder(self.changes.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Send later chunk changes of this store to `lane`.
    pub(crate) fn bind_lexical(&self, lane: Arc<LexicalLane>) {
        *self.changes.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(lane);
    }

    /// Stop telling a lane, as if this store had been opened by itself.
    #[cfg(test)]
    pub(crate) fn unbind_lexical(&self) {
        *self.changes.0.lock().unwrap() = None;
    }

    /// Run `f` with the current change state while no chunk change can land.
    ///
    /// Lock order: this lock, then the lane's own locks. `f` must not write
    /// chunks to this store.
    pub(crate) fn with_change_state<T>(&self, f: impl FnOnce(ChangeState) -> T) -> Result<T> {
        let _order = self.change_order();
        let state = self.read_or_create_change_state()?;
        Ok(f(state))
    }

    fn read_or_create_change_state(&self) -> Result<ChangeState> {
        let txn = self.db.begin_read().context("begin change state txn")?;
        let rows = txn
            .open_table(CHUNKS_TABLE)?
            .len()
            .context("count chunks")?;
        let meta = txn.open_table(META_TABLE).context("open _meta table")?;
        let read = |key: &str| -> Result<Option<ChangeStamp>> {
            let row = meta.get(key).with_context(|| format!("read {key}"))?;
            Ok(row.and_then(|v| ChangeStamp::from_bytes(v.value())))
        };
        let origin = read(META_KEY_ORIGIN)?;
        let stamp = match read(META_KEY_CHANGE)? {
            Some(stamp) => stamp,
            None => {
                let stamp = ChangeStamp::first();
                let txn = self.db.begin_write().context("begin change stamp txn")?;
                txn.open_table(META_TABLE)?
                    .insert(META_KEY_CHANGE, stamp.to_bytes().as_slice())?;
                txn.commit().context("commit change stamp txn")?;
                stamp
            }
        };
        Ok(ChangeState {
            stamp,
            origin,
            rows,
        })
    }

    /// The next `limit` rows after `after`, as word-index documents, and how
    /// many of them could not be decoded.
    ///
    /// Why: a rebuild reads a page at a time, so it holds neither the whole
    /// corpus in memory nor this store open while it writes.
    pub(crate) fn lexical_page(&self, after: Option<&str>, limit: usize) -> Result<LexicalPage> {
        use std::ops::Bound;
        let txn = self.db.begin_read().context("begin lexical page txn")?;
        let table = txn.open_table(CHUNKS_TABLE)?;
        let start = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut page = LexicalPage::default();
        for entry in table
            .range::<&str>((start, Bound::Unbounded))
            .context("range chunks")?
            .take(limit)
        {
            let (key, value) = entry.context("read chunk row")?;
            page.last = Some(key.value().to_string());
            match serde_json::from_slice::<RawChunk>(value.value()) {
                Ok(c) => page
                    .docs
                    .push((key.value().to_string(), CodeIndexer::bm25_doc_text(&c))),
                Err(e) => {
                    tracing::warn!("corpus: corrupt chunk row '{}' ({e})", key.value());
                    page.unreadable += 1;
                }
            }
        }
        Ok(page)
    }
}

/// One page of [`CorpusStore::lexical_page`].
#[derive(Default)]
pub(crate) struct LexicalPage {
    pub(crate) docs: Vec<(String, String)>,
    pub(crate) unreadable: u64,
    /// Key of the last row read; `None` when the scan is over.
    pub(crate) last: Option<String>,
}
