//! Read an idle mmap-view HNSW snapshot ahead of its first query (#10193).
//!
//! Why: an index served from an mmap view (#709) leaves residency to the OS
//! page cache. After an hour or more without a query, the graph pages are
//! cold, and the first query's traversal takes one random page fault per
//! graph node: up to 34 s measured on a 208k-chunk index. A sequential read
//! of the same file fills the page cache at disk speed instead.
//! What: [`CodeIndexer::touch_and_prefault`] stamps the idle clock. On the
//! first non-lexical search after a load, or when the index had been idle for
//! [`HNSW_PREFAULT_IDLE_AFTER`] or longer, and its store is a view, it reads
//! the snapshot file once on the blocking pool, detached, while the query goes
//! on to embed. [`PrefaultGate`] lets at most one read run per index. A failed
//! read is logged and never fails the query.
//! Test: `gate_admits_one_prefault_at_a_time`,
//! `read_sequential_reads_the_whole_file`,
//! `an_idle_view_store_prefaults_once_per_idle_query`,
//! `the_first_search_after_a_load_prefaults_exactly_once_10193`,
//! `a_lexical_query_leaves_the_first_prefault_to_the_vector_query_10193` in
//! `indexer::tests::cold_hnsw_10193`.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{CodeIndexer, SearchQuery, SearchStage};

/// Idle time after which a query reads a view store's snapshot ahead.
///
/// Why: the #10193 cause report measured traverse p95 at 1.5 s under 5 min
/// of idle and 7.3 s at 30-60 min, so pages start to go cold within minutes.
/// The idle clock is the index's own (`CodeIndexer::idle_duration`): queries,
/// ingest, grep and chunk listing all stamp it.
pub(crate) const HNSW_PREFAULT_IDLE_AFTER: Duration = Duration::from_secs(5 * 60);

/// Read buffer size for the sequential prefault read.
const PREFAULT_CHUNK_BYTES: usize = 1 << 20;

/// At most one prefault per index at a time (#10193).
///
/// Why: two idle queries arriving together, or a slow disk that outlasts the
/// idle threshold, must not stack reads of the same file.
/// What: `running` is claimed by [`Self::try_begin`] and released when the
/// returned [`PrefaultTicket`] drops; `started` counts reads that began;
/// `first_done` is set by the first search that claims the gate.
/// Test: `gate_admits_one_prefault_at_a_time`.
#[derive(Debug, Default)]
pub(crate) struct PrefaultGate {
    running: AtomicBool,
    started: AtomicU64,
    /// #10193: `false` until a non-lexical search of this indexer claimed the
    /// gate. A load builds a new indexer, so each load owes one read.
    first_done: AtomicBool,
}

impl PrefaultGate {
    /// Claim the gate; `None` while another prefault holds it.
    pub(crate) fn try_begin(self: &Arc<Self>) -> Option<PrefaultTicket> {
        self.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| PrefaultTicket(Arc::clone(self)))
    }

    /// `true` until a search claimed this indexer's first prefault (#10193).
    fn first_owed(&self) -> bool {
        !self.first_done.load(Ordering::Acquire)
    }

    /// How many prefault reads began on this index.
    #[cfg(test)]
    pub(crate) fn started(&self) -> u64 {
        self.started.load(Ordering::Acquire)
    }

    /// `true` while a prefault holds the gate.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

/// Holds [`PrefaultGate`] until dropped, on every exit path of the read.
#[derive(Debug)]
pub(crate) struct PrefaultTicket(Arc<PrefaultGate>);

impl PrefaultTicket {
    /// Record that the read itself began.
    fn mark_started(&self) {
        self.0.started.fetch_add(1, Ordering::AcqRel);
    }

    /// Take the first-search prefault; `true` for one caller per indexer.
    fn take_first(&self) -> bool {
        !self.0.first_done.swap(true, Ordering::AcqRel)
    }
}

impl Drop for PrefaultTicket {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

/// Read `path` front to back and discard the bytes; returns the byte count.
///
/// Why: a sequential read lets the kernel read ahead in large requests, and
/// the pages it caches are the ones the mmap view maps.
/// Test: `read_sequential_reads_the_whole_file`.
pub(crate) fn read_sequential(path: &Path) -> std::io::Result<u64> {
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; PREFAULT_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => total = total.saturating_add(n as u64),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

impl CodeIndexer {
    /// Stamp the idle clock for a query, and start a prefault when the index
    /// was idle long enough or was just loaded (#10193).
    ///
    /// Why: see the module doc. The prefault has to start before the embed,
    /// so the two overlap. A restore stamps the idle clock, so the idle time
    /// says nothing about the pages of an index nobody has searched yet.
    /// What: swaps "now" into the idle clock and reads the previous stamp, so
    /// of two queries racing on one idle index only the first sees the idle
    /// time. For a lexical-pinned query, on a deleted index, with the vector
    /// lane blocked or with no store, it does nothing more, and the first
    /// prefault stays owed. Below [`HNSW_PREFAULT_IDLE_AFTER`] only the first
    /// search that gets here goes on.
    /// Otherwise it claims [`PrefaultGate`] and spawns a task that asks the
    /// store for its view file (`None` for a heap graph: no read) and reads it
    /// on the blocking pool. The query never waits on that task.
    /// Test: `an_idle_view_store_prefaults_once_per_idle_query`,
    /// `the_first_search_after_a_load_prefaults_exactly_once_10193`,
    /// `a_lexical_query_leaves_the_first_prefault_to_the_vector_query_10193`.
    pub(crate) fn touch_and_prefault(&self, query: &SearchQuery) {
        let now_ms = u64::try_from(self.created_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last = self.last_activity_ms.swap(now_ms, Ordering::Relaxed);
        let idle = Duration::from_millis(now_ms.saturating_sub(last));
        let lexical_only = matches!(query.stage, Some(SearchStage::Lexical));
        let skip = lexical_only || self.deleted || self.vector_gate.is_blocked();
        let idle_due = idle >= HNSW_PREFAULT_IDLE_AFTER;
        // #10193: the first search after a load reads ahead at any idle time.
        if skip || !(idle_due || self.hnsw_prefault.first_owed()) {
            return;
        }
        let Some(store) = self.store.clone() else {
            return;
        };
        let Some(ticket) = self.hnsw_prefault.try_begin() else {
            return;
        };
        // #10193: taken under the ticket, so an idle first search uses it up too.
        let first_search = ticket.take_first();
        if !(idle_due || first_search) {
            return;
        }
        let index_id = self.index_id.clone();
        tokio::spawn(async move {
            let Some(path) = store.view_snapshot_path().await else {
                return;
            };
            // #10193: a read after every load must not delay an unload.
            drop(store);
            ticket.mark_started();
            let started = Instant::now();
            let read = tokio::task::spawn_blocking(move || {
                // The gate stays held until the read itself ends.
                let _ticket = ticket;
                read_sequential(&path)
            })
            .await;
            let elapsed_ms = started.elapsed().as_millis();
            let idle_ms = idle.as_millis();
            match read {
                Ok(Ok(bytes)) => tracing::info!(
                    index_id = %index_id, bytes, elapsed_ms, idle_ms, first_search,
                    "hnsw prefault: read the view's snapshot ahead of the query (#10193)"
                ),
                Ok(Err(e)) => tracing::warn!(
                    index_id = %index_id, error = %e, elapsed_ms,
                    "hnsw prefault: snapshot read failed; the query is unaffected (#10193)"
                ),
                Err(e) => tracing::warn!(
                    index_id = %index_id, error = %e,
                    "hnsw prefault: the read task ended abnormally (#10193)"
                ),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second claim fails while the first ticket lives; dropping it frees
    /// the gate. Test: this test.
    #[test]
    #[serial_test::parallel]
    fn gate_admits_one_prefault_at_a_time() {
        let gate = Arc::new(PrefaultGate::default());
        let first = gate.try_begin().expect("an idle gate admits a prefault");
        first.mark_started();
        assert!(gate.is_running());
        assert!(
            gate.try_begin().is_none(),
            "a second prefault must not start"
        );
        drop(first);
        assert!(!gate.is_running(), "the ticket releases the gate on drop");
        let again = gate.try_begin().expect("a later idle query may prefault");
        again.mark_started();
        assert_eq!(gate.started(), 2);
    }

    /// The read returns the file's length, across more than one buffer.
    /// Test: this test.
    #[test]
    #[serial_test::parallel]
    fn read_sequential_reads_the_whole_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hnsw.usearch");
        let len = PREFAULT_CHUNK_BYTES * 2 + 17;
        std::fs::write(&path, vec![7u8; len]).expect("write");
        assert_eq!(read_sequential(&path).expect("read"), len as u64);
        assert!(read_sequential(&dir.path().join("missing")).is_err());
    }
}
