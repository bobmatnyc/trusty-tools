//! Which word index an indexer uses, and the calls that differ (#14194).
//!
//! Why: with `TRUSTY_LEXICAL_ENGINE=tantivy` the in-memory BM25 index is
//! neither built nor held. Keeping the choice here leaves the shipped paths as
//! they are for `memory`, the default.
//! What: [`CodeIndexer::lexical_lane`] is `Some` only with `tantivy`. The lane
//! follows the attached corpus store, so no write path names it.
//! Test: `indexer::tests_word_engine`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::RwLock;

use super::{CodeIndexer, SearchQuery};
use crate::core::bm25::Bm25Truncation;
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::lexical::{LaneStatus, LexicalLane, WordEngine, WordFilter};
use crate::service::storage_layout::StorageLayout;

/// How long one query waits for the files to be opened; a rebuild is never
/// waited for. The same bound as the query's rehydrate wait (#10193).
const OPEN_WAIT: Duration = Duration::from_millis(500);

impl CodeIndexer {
    /// The Tantivy word index, or `None` with the in-memory one.
    pub fn lexical_lane(&self) -> Option<&Arc<LexicalLane>> {
        self.lexical.as_ref()
    }

    pub fn word_engine(&self) -> WordEngine {
        match self.lexical {
            Some(_) => WordEngine::Tantivy,
            None => WordEngine::Memory,
        }
    }

    pub fn lexical_status(&self) -> Option<LaneStatus> {
        self.lexical.as_ref().map(|lane| lane.status())
    }

    /// Install `corpus` and let the word index follow it; returns the store it
    /// replaced.
    ///
    /// Why: a store installed without its lane leaves an open index that hears
    /// of no change, so answers miss new words and match removed ones.
    /// What: the only place that puts a store into `self.corpus`. `None`
    /// installs nothing and leaves the lane as the detach left it.
    /// Test: `a_swap_quarantine_recovery_brings_the_word_index_back`,
    /// `a_boot_quarantine_recovery_opens_the_word_index`.
    pub(super) fn install_corpus(
        &mut self,
        corpus: Option<Arc<CorpusStore>>,
    ) -> Option<Arc<CorpusStore>> {
        let previous = std::mem::replace(&mut self.corpus, corpus);
        self.attach_lexical();
        previous
    }

    /// Let the word index follow the corpus that is attached now.
    ///
    /// Why: from here on the word files are needed. They go to the data dir,
    /// so an index that is not colocated gets them under the same #8438 and
    /// #8499 rules as its other files.
    /// What: a refused data dir leaves the lane failed, with the reason; every
    /// search then reports its word lane degraded.
    /// Test: `guard_refuses_word_files_in_the_repo_unless_colocated`.
    fn attach_lexical(&self) {
        let (Some(lane), Some(corpus)) = (&self.lexical, &self.corpus) else {
            return;
        };
        if self.storage_layout == StorageLayout::DataDir {
            if let Err(e) = StorageLayout::data_dir_target(&self.index_id, &self.root_path) {
                lane.refuse(format!("{e:#}"));
                return;
            }
        }
        lane.attach(corpus);
    }

    /// The word lane of a search, from the engine in use.
    ///
    /// What: `filter` and `prefix` are the same scope, as the predicate the
    /// in-memory index runs and as the normalized prefix Tantivy takes. The
    /// flag is `true` when Tantivy gave no answer to this query, or one that
    /// may hold older words; the in-memory lane reports through
    /// [`Self::lane_degraded`] instead.
    pub(super) async fn word_search(
        &self,
        query: &SearchQuery,
        want: usize,
        filter: Option<&(dyn Fn(&str) -> bool + Send + Sync)>,
        prefix: Option<&str>,
    ) -> Result<(Vec<(String, f32)>, bool)> {
        let Some(lane) = &self.lexical else {
            let hits = self.bm25_search(&query.text, want, filter).await?;
            return Ok((hits, false));
        };
        let scope = WordFilter {
            path_prefix: prefix.map(str::to_string),
            repos: query.repos.clone(),
            shapes: self.chunk_id_shapes(),
        };
        let answer = lane.search(&query.text, scope, want, OPEN_WAIT).await;
        Ok(answer.map_or((Vec::new(), true), |a| (a.hits, a.stale)))
    }

    /// Chunks holding every word of `text`, and the live chunk count.
    pub(super) async fn lexical_containing_all(
        lane: &Arc<LexicalLane>,
        text: &str,
    ) -> Option<(Vec<String>, usize)> {
        let (ids, live) = lane.containing_all(text, OPEN_WAIT).await?;
        Some((ids, usize::try_from(live).unwrap_or(usize::MAX)))
    }

    /// redb did not take `chunks`, so Tantivy still has their older words.
    pub(super) fn mark_words_unsaved(&self, chunks: &[RawChunk]) {
        if let Some(lane) = &self.lexical {
            lane.mark_unsaved(chunks.iter().map(|c| c.id.as_str()));
        }
    }

    /// No worker of the lane holds a corpus store that was taken out or
    /// replaced, after at most `bound`. Always true with the in-memory engine.
    pub(crate) async fn word_readers_gone(lane: Option<Arc<LexicalLane>>, bound: Duration) {
        if let Some(lane) = lane {
            if !lane.readers_gone(bound).await {
                tracing::warn!("the word index still reads the old corpus after {bound:?}");
            }
        }
    }

    /// Tantivy has no corpus cap, so nothing is ever dropped; cap 0 says so.
    pub(super) fn lexical_truncation(&self) -> Option<Bm25Truncation> {
        self.lexical
            .is_some()
            .then(|| Bm25Truncation::from_counts(0, 0, 0))
    }
}

/// Wait until the word index of a loaded corpus can answer (#14194).
///
/// Why: installing the corpus starts the open of the Tantivy files on a thread
/// of its own, so a session warm that ends with the corpus could report an
/// index ready while its word index is still being rebuilt.
/// What: waits for the lane the indexer already has; it makes none. The lock is
/// not held while waiting. `Ok` at once with the in-memory engine, which
/// `warm_corpus` fills, and for an index without a durable corpus. `Err` when a
/// park took the corpus out after it was warmed. The caller owns any deadline.
/// Test: `service::server::tests_14194_joint`,
/// `a_warm_of_an_unloaded_index_does_not_report_its_words_ready_14528`.
pub(crate) async fn warm_words(indexer: &RwLock<CodeIndexer>) -> Result<(), String> {
    let lane = {
        let guard = indexer.read().await;
        // #14528: an unloaded index has no corpus to wait on and cannot answer.
        guard
            .refuse_if_corpus_unloaded()
            .map_err(|e| e.to_string())?;
        guard.lexical.clone().filter(|_| guard.corpus.is_some())
    };
    match lane {
        Some(lane) => lane.settled().await.map_err(|e| format!("word index: {e}")),
        None => Ok(()),
    }
}

#[cfg(test)]
impl CodeIndexer {
    /// Use `lane` as if the daemon's setting had asked for Tantivy.
    #[must_use]
    pub(crate) fn with_lexical_lane(mut self, lane: Arc<LexicalLane>) -> Self {
        self.lexical = Some(lane);
        self.attach_lexical();
        self
    }
}
