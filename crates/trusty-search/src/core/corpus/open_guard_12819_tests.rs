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

/// A caller queued behind another attempt's repair is released at its own
/// open timeout, while the repairing attempt's caller waits it out.
///
/// Why (#12819 critic finding): the repair allowance read the gate-wide flag,
/// so an opener that queued before the repair callback fired inherited the
/// up-to-1 h wait of an attempt that was not its own, defeating the #3659
/// bounded wait. At 2beaa0a563 the queued caller returns only after the first
/// attempt ends, about 3 s in.
/// What: the first attempt takes the gate, then blocks until a second opener
/// is counted on the gate, so the second queues before the repair callback
/// fires; only then does the first open an unclean corpus and hold the
/// attempt 2.5 s more. The handshake replaces a fixed 600 ms head start, which
/// left the open 400 ms to reach redb's callback inside the first caller's 1 s
/// timeout (#12819: too little on Linux). Under a 1 s timeout the second must
/// get `CorpusOpenTimeout` within 2 s; a third opener after that is refused at
/// once; the first returns the store.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_opener_queued_before_a_repair_is_released_at_its_own_timeout() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    write_unclean_corpus(&path, &[sample_chunk("queued-1")]).expect("unclean corpus fixture");

    let (holding_tx, holding_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let first_path = path.clone();
    let first = tokio::spawn(async move {
        let open_path = first_path.clone();
        open_serialized(&first_path, move || {
            // Inside the attempt, so this one holds the gate's mutex.
            holding_tx
                .send(())
                .map_err(|_| anyhow::anyhow!("test gone"))?;
            go_rx
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| anyhow::anyhow!("no go signal"))?;
            let store = CorpusStore::open(&open_path)?;
            std::thread::sleep(Duration::from_millis(2_500));
            Ok(store)
        })
        .await
    });
    tokio::task::spawn_blocking(move || holding_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("join")
        .expect("the first attempt must take the gate");

    let queued_path = path.clone();
    let queued_open_path = path.clone();
    let queued = tokio::spawn(async move {
        let started = Instant::now();
        let result =
            open_serialized(&queued_path, move || CorpusStore::open(&queued_open_path)).await;
        (result, started.elapsed())
    });
    let gate = super::gate_for(&path).await;
    let queued_by = Instant::now() + Duration::from_secs(10);
    while gate.latch().live < 2 {
        assert!(Instant::now() < queued_by, "the second opener never queued");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !gate.refusing(),
        "the second opener must queue before the repair callback fires"
    );
    go_tx
        .send(())
        .expect("the first attempt waits for the go signal");

    let (queued, waited) = queued.await.expect("the queued opener task must not panic");
    let Err(err) = queued else {
        panic!("the queued opener must not open the file (#3659)");
    };
    assert!(
        waited < Duration::from_secs(2),
        "a caller queued behind another attempt's repair must be released at its own \
         1 s timeout, not wait out that repair: {waited:?}"
    );
    assert!(
        err.downcast_ref::<super::CorpusOpenTimeout>().is_some(),
        "the queued caller gets the existing timeout error: {err:#}"
    );

    let started = Instant::now();
    let late_path = path.clone();
    let late = open_serialized(&path, move || CorpusStore::open(&late_path)).await;
    assert!(
        late.is_err(),
        "a new opener is refused while the repair runs"
    );
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "the refusal must be immediate: {:?}",
        started.elapsed()
    );

    let store = first
        .await
        .expect("the opener task must not panic")
        .expect("the repairing attempt's own caller waits it out (#12819)");
    assert_eq!(store.chunk_count().expect("chunk count"), 1);
    drop(store);
    // Let the queued attempt run and end before the tempdir goes away.
    let idle_by = Instant::now() + Duration::from_secs(10);
    while super::open_refused(&path).await {
        assert!(Instant::now() < idle_by, "the gate never went idle");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
