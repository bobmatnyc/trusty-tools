//! #12819 — an open that has to repair an uncleanly stopped corpus must finish
//! instead of timing out, and must still refuse a racing second opener.
//!
//! Why: a SIGTERM stop that could not close a corpus leaves it for redb's
//! repair, which on a 4.29 GB corpus ran far past the 30 s open timeout. The
//! timed-out open latched the path, and the index answered `503 index_loading`
//! for as long as the repair ran. These tests use a real unclean corpus file
//! and a 1 s timeout; the extra open cost is a sleep inside the attempt.
//! Test: this file.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use tempfile::tempdir;

use super::open_serialized;
use crate::core::corpus::test_support::{sample_chunk, write_unclean_corpus};
use crate::core::corpus::CorpusStore;

const TIMEOUT_ENV: &str = "TRUSTY_CORPUS_OPEN_TIMEOUT_SECS";

/// Sets the 1 s open timeout and removes it again, even on panic.
struct OpenTimeoutGuard;

impl OpenTimeoutGuard {
    fn one_second() -> Self {
        // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var(TIMEOUT_ENV, "1") };
        Self
    }
}

impl Drop for OpenTimeoutGuard {
    fn drop(&mut self) {
        // SAFETY: as in `one_second`.
        unsafe { std::env::remove_var(TIMEOUT_ENV) };
    }
}

/// `CorpusStore::open(path)`, then 1.5 s more inside the same attempt.
fn slow_open(path: &Path) -> impl FnOnce() -> Result<CorpusStore> + Send + 'static {
    let path = path.to_path_buf();
    move || {
        let store = CorpusStore::open(&path)?;
        std::thread::sleep(Duration::from_millis(1_500));
        Ok(store)
    }
}

/// The reopen after an unclean stop completes past the open timeout, and a
/// second opener meanwhile is refused at once rather than racing it.
///
/// Why (#12819 AC1): pre-fix the first caller gets `CorpusOpenTimeout` at 1 s
/// and latches the path, and the second caller queues behind the repair for
/// the rest of its own timeout; both assertions on them fail on that code.
/// What: writes a corpus the way a stop mid-write leaves it, opens it with a
/// 1.5 s attempt under a 1 s timeout, and 300 ms in sends a second opener.
/// Asserts the second is refused within 300 ms, the first returns the store,
/// and the committed chunk survived the repair.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn unclean_stop_corpus_reopens_through_its_repair_without_timing_out() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    write_unclean_corpus(&path, &[sample_chunk("unclean-1")]).expect("unclean corpus fixture");

    let first_path = path.clone();
    let first = tokio::spawn(async move {
        let opener = slow_open(&first_path);
        open_serialized(&first_path, opener).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = Instant::now();
    let racer_path = path.clone();
    let second = open_serialized(&path, move || CorpusStore::open(&racer_path)).await;
    let waited = started.elapsed();
    assert!(
        second.is_err(),
        "a second opener must never open the file while its repair runs (#3659)"
    );
    assert!(
        waited < Duration::from_millis(300),
        "a second opener must be refused at once, not queue behind the repair: {waited:?}"
    );

    let store = first
        .await
        .expect("the opener task must not panic")
        .expect("the repairing open must complete, not time out (#12819)");
    assert_eq!(
        store.chunk_count().expect("chunk count"),
        1,
        "the committed chunk must survive the repair"
    );
}

/// A slow open with no repair behind it still times out and latches.
///
/// Why (#3659, #718): the repair allowance must not turn a hung open on a
/// blocked volume back into a caller that waits forever. Passes before and
/// after #12819; it guards the protection the fix keeps.
/// What: opens a cleanly closed corpus with the same 1.5 s attempt under a 1 s
/// timeout; asserts `Err` before 1.4 s, then a fast refusal for a next caller.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn slow_open_of_a_clean_corpus_still_times_out() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    drop(CorpusStore::open(&path).expect("create a clean corpus"));

    let started = Instant::now();
    let first = open_serialized(&path, slow_open(&path)).await;
    assert!(first.is_err(), "a slow open with no repair must time out");
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "the caller must be released at the 1 s timeout: {:?}",
        started.elapsed()
    );

    let started = Instant::now();
    let next_path = path.clone();
    let next = open_serialized(&path, move || CorpusStore::open(&next_path)).await;
    assert!(next.is_err(), "the path stays refused while the open runs");
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "the refusal must be immediate: {:?}",
        started.elapsed()
    );
    // Let the detached attempt finish before the tempdir goes away.
    tokio::time::sleep(Duration::from_millis(800)).await;
}
