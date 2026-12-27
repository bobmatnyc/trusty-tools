//! Per-query accounting of the rows a search retrieved and then discarded.
//!
//! Why: the search pipeline drops candidates in four places after fusion, and
//! each drop shortened the `results` array with no count, no flag, and nothing
//! in `meta`. A `top_k: 10` request returning 3 rows was byte-identical whether
//! 3 chunks matched or 7 were deleted on the way out — which is how #2203
//! presented, as "search is broken", while the corpus was intact and readable.
//! The drops themselves are often correct; being unable to tell them apart from
//! a genuine result count is the defect.
//! What: [`SearchDrops`], a plain per-query tally threaded out of
//! [`crate::core::indexer::CodeIndexer::search_with_drops`] and published as
//! the search response's `meta.dropped` block. One field per drop site, so the
//! reason travels with the count.
//! Test: `search_handler_meta_reports_rows_dropped_when_the_corpus_has_no_matching_row`
//! and `search_handler_meta_reports_rows_dropped_by_the_mode_and_docstring_filters`
//! in `service::server::tests_search`.

use std::future::Future;
use std::time::{Duration, Instant};

use super::embed_degrade::PrecomputedQueryVector;
use super::timings::fetch_scoped;
use super::SearchOutcome;
use crate::core::indexer::{CodeIndexer, SearchQuery};

/// #14411: how long, and how often, a search waits for replacements to end.
const SETTLE_WAIT: Duration = Duration::from_secs(1);
const SETTLE_REPEATS: usize = 3;

/// How many candidates a single search discarded after fusion, and where.
///
/// Why: see the module docs — a caller must be able to distinguish "3 results
/// because 3 matched" from "3 results because 7 were dropped, and here is
/// why". Each field names one drop site rather than summing them, because the
/// remedy differs: `unresolved_corpus` means the corpus could not be read and
/// is a fault, while the filter counts are the requested `mode` doing its job.
/// What: a `Copy` tally, `Serialize`d straight into the response `meta` block.
/// `#[non_exhaustive]` so a future drop site is an additive change.
/// Test: see the module docs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct SearchDrops {
    /// Fused ids with no row in the corpus, dropped at materialisation.
    /// Non-zero means the chunk was removed while the query ran, or the symbol
    /// graph has not followed a save yet (#14411).
    pub unresolved_corpus: usize,
    /// Chunks deleted because their file type is outside the requested
    /// [`crate::core::indexer::SearchMode`].
    pub mode_filtered: usize,
    /// Docstring chunks deleted by `Code` mode's chunk-type filter.
    pub docstring_filtered: usize,
    /// Chunks deleted because `exclude_archived` was set and they carry a
    /// strong archive signal.
    pub archived: usize,
    /// Chunks deleted by the HTTP layer's out-of-root post-filter (#541).
    /// Filled in by `service::server::search::search_report`, which owns that
    /// filter; always `0` on the indexer's own return. Non-zero also sets the
    /// existing `meta.stale_index_root` boolean, which this counts.
    pub out_of_root: usize,
    /// #14411: files were still being replaced when the search stopped waiting,
    /// so this answer can miss them. Not a count; `total` leaves it out.
    /// #13905: also set while a file's last write to redb is refused, until a
    /// later write lands or the file is removed.
    pub index_changing: bool,
}

impl SearchDrops {
    /// Total rows discarded across every site.
    pub fn total(&self) -> usize {
        self.unresolved_corpus
            + self.mode_filtered
            + self.docstring_filtered
            + self.archived
            + self.out_of_root
    }
}

impl CodeIndexer {
    /// One pass of the pipeline, with no wait for a running replacement (#14411).
    /// Typeahead and the UI chat use it: they need the word-lane flag (#14194).
    pub(crate) async fn search_once(
        &self,
        query: &SearchQuery,
        query_vector: Option<PrecomputedQueryVector<'_>>,
    ) -> anyhow::Result<SearchOutcome> {
        // #10193: one short rehydrate wait per query, shared by every lane.
        let search = fetch_scoped(self.run_search(query, query_vector)); // #11964
        self.with_query_rehydrate_deadline(search).await
    }

    /// Run `pass`, again if a replacement of stored entries overlapped it.
    ///
    /// Why: between a file's delete and its commit no search finds it (#14411).
    /// What: waits until none runs, runs `pass`, and returns its answer if none
    /// has begun since. Past [`SETTLE_REPEATS`] or [`SETTLE_WAIT`] the answer
    /// carries `index_changing` instead. A file redb refused sets the mark with
    /// no wait: only a retry ends that state (#13905).
    /// Test: `a_search_during_a_save_still_finds_the_file`,
    /// `a_save_that_begins_and_ends_within_a_search_is_noticed`,
    /// `the_limit_marks_the_answer_and_no_ended_save_leaves_a_mark`,
    /// `a_refused_write_after_the_delete_marks_searches_until_a_rescan_lands_it`.
    pub(super) async fn search_settled<F>(
        &self,
        pass: impl Fn() -> F,
    ) -> anyhow::Result<SearchOutcome>
    where
        F: Future<Output = anyhow::Result<SearchOutcome>>,
    {
        let deadline = Instant::now() + SETTLE_WAIT;
        let mut repeats = 0;
        loop {
            while self.replacements_settled().is_none() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let before = self.replacements_settled();
            let mut outcome = pass().await?;
            outcome.dropped.index_changing |= self.has_unsaved_files();
            if before.is_some() && self.replacements_settled() == before {
                return Ok(outcome);
            }
            if repeats == SETTLE_REPEATS || Instant::now() >= deadline {
                outcome.dropped.index_changing = true;
                return Ok(outcome);
            }
            repeats += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::indexer::{SearchStage, TEST_FAIL_CHUNK_DELETE};
    use crate::core::{corpus::CorpusStore, embed::MockEmbedder, store::UsearchStore};
    use std::{future::poll_fn, pin::Pin, sync::Arc, task::Poll};

    const NEW: &str = "\n\n\nfn zebra() {}\n";

    async fn indexed(id: &str) -> (CodeIndexer, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let corpus = CorpusStore::open(&dir.path().join("index.redb")).expect("corpus");
        let store = Arc::new(UsearchStore::new(32).expect("store"));
        let mut idx = CodeIndexer::new(id, "/tmp/settle-5264")
            .with_components(Arc::new(MockEmbedder::new(32)), store);
        idx.set_corpus_store(Arc::new(corpus));
        let saved = idx.index_file("src/a.rs", "fn zebra() {}\n").await;
        saved.expect("first save");
        (idx, dir)
    }

    fn query() -> SearchQuery {
        SearchQuery {
            text: "zebra".into(),
            stage: Some(SearchStage::Lexical),
            ..Default::default()
        }
    }

    async fn pending<F: Future>(mut fut: Pin<&mut F>) -> bool {
        poll_fn(|cx| Poll::Ready(fut.as_mut().poll(cx).is_pending())).await
    }

    /// Drive `save` until the old chunk is gone and the new one not committed.
    async fn run_into_gap<F: Future>(idx: &CodeIndexer, mut save: Pin<&mut F>) {
        while idx.chunk_count() > 0 {
            assert!(pending(save.as_mut()).await, "the save has no gap");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test]
    // #11445: reaches the index-identity file; see IDENTITY_REACHING.
    #[serial_test::parallel]
    async fn a_search_during_a_save_still_finds_the_file() {
        let (idx, _dir) = indexed("settle-pause").await;
        let mut save = Box::pin(idx.index_file("src/a.rs", NEW));
        run_into_gap(&idx, save.as_mut()).await;
        let q = query();
        let mut search = Box::pin(idx.search_with_drops(&q));
        let early = tokio::time::timeout(Duration::from_millis(200), &mut search).await;
        let hits = match early {
            Ok(answered_in_the_gap) => answered_in_the_gap,
            Err(_) => tokio::join!(search, save).0,
        };
        assert_eq!(hits.expect("search").0.len(), 1, "the file was lost");
    }

    #[tokio::test]
    #[serial_test::parallel]
    async fn a_save_that_begins_and_ends_within_a_search_is_noticed() {
        let (idx, _dir) = indexed("settle-within").await;
        let q = query();
        let mut search = Box::pin(idx.search_with_drops(&q));
        // The lanes have ranked the old chunk; its redb read is under way.
        assert!(pending(search.as_mut()).await, "the search did not pause");
        idx.index_file("src/a.rs", NEW).await.expect("second save");
        let (hits, _) = search.await.expect("search");
        let lines: Vec<usize> = hits.iter().map(|c| c.start_line).collect();
        assert_eq!(lines, [4], "answered from the old state");
    }

    #[tokio::test]
    #[serial_test::parallel]
    async fn the_limit_marks_the_answer_and_no_ended_save_leaves_a_mark() {
        let (idx, _dir) = indexed("settle-limit").await;
        let faults = || TEST_FAIL_CHUNK_DELETE.lock().expect("faults");
        faults().push("settle-limit".into());
        let failed = idx.index_file("src/a.rs", NEW).await;
        faults().retain(|id| id != "settle-limit");
        assert!(failed.is_err() && idx.replacements_settled().is_some());

        let mut save = Box::pin(idx.index_file("src/a.rs", NEW));
        run_into_gap(&idx, save.as_mut()).await;
        let (_, dropped) = idx.search_with_drops(&query()).await.expect("search");
        assert!(dropped.index_changing, "a short answer without a mark");
        let second = idx.mark_replacing(&["x".to_string()]);
        drop(save);
        assert_eq!(idx.replacements_settled(), None, "the second still runs");
        drop(second);
        let (_, dropped) = idx.search_with_drops(&query()).await.expect("search");
        assert!(!dropped.index_changing, "a cancelled save left a mark");
    }
}
