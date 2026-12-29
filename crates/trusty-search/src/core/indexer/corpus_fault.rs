//! The durable-corpus read fault: one shared record of the last failed read of
//! an index's redb corpus, and the error every reader raises from it (#5917).
//!
//! Why: a corpus that OPENS cleanly and then goes bad — redb's "Previous I/O
//! error occurred" state, which fails every later read for the process's
//! lifetime — passes #4087's open-time guard. Each reader then absorbed the
//! failure on its own: the detached rehydrate logged a `warn` and left the
//! in-memory maps empty, and `fetch_chunks_for_ids` logged a `warn` and fell
//! back to those same empty maps. A search over an index holding 85,269 chunks
//! therefore returned `results: []` at HTTP 200 with `bm25_lane_degraded: true`
//! — a total outage rendered as "nothing matched".
//!
//! What: [`CorpusReadFault`], an `Arc`-shared cell every corpus reader writes
//! to (the detached rehydrate task holds only `Arc` clones of the index's
//! state, so a plain field on `CodeIndexer` cannot reach it), plus
//! [`CorpusReadUnavailable`], the typed error the search path raises so
//! `service::server::search` can render it as `503 index_corpus_unavailable`
//! rather than a bare 500. The record is self-healing: any successful durable
//! read clears it, so a single transient failure cannot wedge an index into
//! permanent refusal.
//!
//! Test: `core::indexer::tests::corpus_fault`.

use std::sync::atomic::Ordering;
use std::sync::Mutex;

use super::CodeIndexer;

/// Test seam: index ids whose next load from redb fails although the corpus
/// opened. A real file fails that way only on an I/O error.
#[cfg(test)]
pub(crate) static TEST_FAIL_NEXT_LOAD: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The durable corpus opened, then failed a read (#5917).
///
/// Why: the search path must raise something the HTTP layer can recognise. A
/// bare `anyhow::Error` reached `search_report` as `500 internal search
/// error`, which names neither the index nor the fault; a typed error lets the
/// handler downcast and answer with the same `503 index_corpus_unavailable`
/// contract `GET /indexes/:id/chunks` already uses for this state.
/// What: carries the index it is about and the underlying fault text. The
/// `Display` body is the message the caller reads, so it states both.
/// Test: `search_over_an_unreadable_corpus_is_an_error_not_an_empty_result_set`.
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': the durable corpus could not be read ({detail}) — answering \
     from the in-memory view would report an unreadable corpus as an empty one \
     (#5917). Retry once the read recovers; redb's \"Previous I/O error occurred\" \
     state clears on daemon restart."
)]
pub struct CorpusReadUnavailable {
    /// The index whose corpus could not be read.
    pub index_id: String,
    /// The underlying fault, as reported by the failing read.
    pub detail: String,
}

/// Shared record of the most recent durable-corpus read failure for one index.
///
/// Why: the failure is discovered in three places that cannot see each other —
/// the detached rehydrate task, the query-time point-read, and the cursor
/// enumeration — and is consumed in a fourth (the tail of
/// `CodeIndexer::search_with_drops`, which must refuse rather than return the
/// empty lanes that failure produced). One `Arc`-shared cell is what connects
/// them; `lane_degraded` is the same pattern for the "still rehydrating" state
/// this one deliberately does NOT cover.
/// What: a `Mutex<Option<String>>` holding the last fault text, or `None` when
/// the corpus last read cleanly. Every critical section is a single move, never
/// held across an await.
/// Test: `core::indexer::tests::corpus_fault`.
#[derive(Debug, Default)]
pub(crate) struct CorpusReadFault {
    // `record` and `clear` are last-writer-wins against each other: a clear
    // racing a just-recorded fault can mask it until the next failed read, and
    // a rehydrate that fails past the corpus's first rows can record after a
    // search's tail check (`refuse_if_corpus_unread`) already passed. Both
    // windows lose one query's refusal, never a wrong result. See #5917.
    last: Mutex<Option<String>>,
}

impl CorpusReadFault {
    /// Record a failed durable read, replacing any earlier fault.
    ///
    /// `detail` is the full `{err:#}` chain of the failing read; the caller
    /// formats it so this type never depends on `anyhow`.
    pub(crate) fn record(&self, detail: impl Into<String>) {
        *self.lock() = Some(detail.into());
    }

    /// Clear the fault after a durable read succeeded.
    ///
    /// Why: without this a single transient failure would refuse every later
    /// search forever, because the recorded fault outlives the condition that
    /// caused it. Any successful read is proof the corpus answers again.
    pub(crate) fn clear(&self) {
        *self.lock() = None;
    }

    /// The last recorded fault, or `None` when the corpus last read cleanly.
    pub(crate) fn detail(&self) -> Option<String> {
        self.lock().clone()
    }

    /// The typed error for `index_id`, or `None` when there is no fault.
    pub(crate) fn error(&self, index_id: &str) -> Option<CorpusReadUnavailable> {
        self.detail().map(|detail| CorpusReadUnavailable {
            index_id: index_id.to_string(),
            detail,
        })
    }

    /// Poison-tolerant lock: a panic in one of the single-move critical
    /// sections above cannot leave the record inconsistent, so recovering the
    /// inner value is correct and keeps a poisoned mutex from turning a
    /// corpus fault into a daemon-wide one.
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.last.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl CodeIndexer {
    /// Mark an index whose corpus opened and then failed its load (#5917).
    ///
    /// Why: the load after a park or a restart left the maps empty with nothing
    /// recorded, so a word-only search read nothing and answered `200` empty.
    /// What: records the fault and marks both maps evicted. Readers then treat
    /// the index as any unreadable one: the next query reloads it, and a reload
    /// that succeeds clears the fault. Writes nothing to the corpus (#8134).
    /// Test: `a_failed_load_after_a_park_is_never_an_empty_page`,
    /// `a_failed_load_at_start_is_never_an_empty_page`,
    /// `a_failed_load_ends_when_the_corpus_reads_again`.
    pub(crate) fn mark_corpus_load_failed(&self, detail: String) {
        self.corpus_read_fault.record(detail);
        // The load stopped before it loaded the symbol graph.
        self.mark_symbol_graph_lost();
        // Flags and generation change together, as for an eviction (#3683).
        let mut generation = self
            .rehydrate_generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.chunks_evicted.store(true, Ordering::Relaxed);
        self.bm25_entities_evicted.store(true, Ordering::Relaxed);
        *generation += 1;
    }

    /// Refuse a search page the durable corpus cannot vouch for (#5917).
    ///
    /// Why: a query waits only briefly for a rehydrate. One still running when
    /// the wait ends has recorded no fault yet, so an empty page used to go out
    /// as `200` over a corpus that could not be read.
    /// What: raises the recorded fault. When `page_is_empty` and the corpus is
    /// still evicted, no lane has read it, so this reads its first rows
    /// (`CorpusStore::check_readable`): a failure is recorded and raised; a
    /// success lets the empty page out, flagged degraded by its lanes, so a
    /// healthy slow rehydrate answers as #10193 requires. A passed check never
    /// clears a recorded fault: it proves less than the read that failed.
    /// Test: `a_search_during_a_reload_of_an_unreadable_corpus_is_refused`,
    /// `a_semantic_search_during_a_reload_of_an_unreadable_corpus_is_refused`,
    /// `a_search_during_a_slow_healthy_reload_answers_empty_and_degraded`.
    pub(super) async fn refuse_if_corpus_unread(&self, page_is_empty: bool) -> anyhow::Result<()> {
        if self.corpus_read_fault.detail().is_none() && page_is_empty && self.corpus_evicted() {
            if let Some(corpus) = self.corpus.clone() {
                let failed =
                    match tokio::task::spawn_blocking(move || corpus.check_readable()).await {
                        Ok(Ok(())) => None,
                        Ok(Err(e)) => Some(format!("corpus check failed: {e:#}")),
                        Err(e) => Some(format!("corpus check task panicked: {e}")),
                    };
                if let Some(detail) = failed {
                    tracing::warn!("index '{}': {detail}", self.index_id);
                    self.corpus_read_fault.record(detail);
                }
            }
        }
        // Read last: the rehydrate may have failed while the check ran.
        match self.corpus_read_fault.error(&self.index_id) {
            Some(err) => Err(anyhow::Error::new(err)),
            None => Ok(()),
        }
    }
}
