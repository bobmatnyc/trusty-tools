//! #12819 — an open that has to repair an uncleanly stopped corpus must finish
//! instead of timing out, and must still refuse a racing second opener.
//!
//! Why: a SIGTERM stop that could not close a corpus leaves it for redb's
//! repair, which on a 4.29 GB corpus ran far past the 30 s open timeout. The
//! timed-out open latched the path, and the index answered `503 index_loading`
//! for as long as the repair ran. These tests use a real unclean corpus file
//! and a 1 s timeout; each holds its open's attempt on a channel and runs the
//! timeouts on tokio's paused clock, so no real-time I/O cost reaches them.
//! Test: this file.

use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use anyhow::Result;
use tempfile::tempdir;

use super::open_serialized;
use crate::core::corpus::repair_watch::{header_requires_recovery, repair_callback};
use crate::core::corpus::test_support::{
    finished_within, real_pause, real_wait_until, sample_chunk, write_unclean_corpus,
};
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

/// One open-timeout tick of the paused clock, with 5 ms for timer rounding.
const TICK: Duration = Duration::from_millis(1_005);

/// Real-time failure bound for a step that needs no clock tick: it only fails
/// a hung or queued caller, never a slow one.
const BOUND: Duration = Duration::from_secs(10);

/// Real-time failure bound for a blocking open, redb's repair included.
const OPEN_BOUND: Duration = Duration::from_secs(30);

/// An opener of `path` that signals on the returned receiver once
/// `CorpusStore::open` returned, then holds its attempt, and with it the gate,
/// until the returned sender fires.
fn held_open(
    path: &Path,
) -> (
    impl FnOnce() -> Result<CorpusStore> + Send + 'static,
    Receiver<()>,
    Sender<()>,
) {
    let (opened_tx, opened_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let path = path.to_path_buf();
    let opener = move || {
        let store = CorpusStore::open(&path)?;
        opened_tx
            .send(())
            .map_err(|_| anyhow::anyhow!("test gone"))?;
        release_rx
            .recv_timeout(OPEN_BOUND)
            .map_err(|_| anyhow::anyhow!("no release signal"))?;
        Ok(store)
    };
    (opener, opened_rx, release_tx)
}

/// Block, off the runtime thread, until `rx` fires.
async fn recv_real(rx: Receiver<()>, what: &'static str) {
    tokio::task::spawn_blocking(move || rx.recv_timeout(OPEN_BOUND))
        .await
        .expect("join")
        .expect(what);
}

/// `open_serialized(path, CorpusStore::open)` as a task that also reports how
/// much paused-clock time the call took.
fn timed_open(
    path: &Path,
    opener: impl FnOnce() -> Result<CorpusStore> + Send + 'static,
) -> tokio::task::JoinHandle<(Result<CorpusStore>, Duration)> {
    let path = path.to_path_buf();
    tokio::spawn(async move {
        let started = tokio::time::Instant::now();
        let result = open_serialized(&path, opener).await;
        (result, started.elapsed())
    })
}

/// A plain second opener of `path`, timed as [`timed_open`].
fn plain_open(path: &Path) -> tokio::task::JoinHandle<(Result<CorpusStore>, Duration)> {
    let open_path = path.to_path_buf();
    timed_open(path, move || CorpusStore::open(&open_path))
}

/// Wait until no attempt on `path` runs, before its tempdir goes away.
async fn wait_idle(path: &Path) {
    assert!(
        real_wait_until(BOUND, || async { !super::open_refused(path).await }).await,
        "the gate never went idle"
    );
}

/// The reopen after an unclean stop completes past the open timeout, and a
/// second opener meanwhile is refused at once rather than racing it.
///
/// Why (#12819 AC1): pre-fix the first caller gets `CorpusOpenTimeout` at 1 s
/// and latches the path, and the second caller queues behind the repair for
/// the rest of its own timeout; both assertions on them fail on that code.
/// What: writes a corpus the way a stop mid-write leaves it, opens it under a
/// 1 s timeout and holds that attempt once the open (and its repair) returned.
/// A second opener must end while the attempt is held and the paused clock
/// has not moved, which only a refusal can do. One tick later the first is
/// still waiting; released, it returns the store with over 1 s of clock
/// elapsed, and the committed chunk survived the repair.
/// Test: this test.
// #12819: paused clock, so redb's I/O before the repair callback never reaches a timeout.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn unclean_stop_corpus_reopens_through_its_repair_without_timing_out() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    write_unclean_corpus(&path, &[sample_chunk("unclean-1")]).expect("unclean corpus fixture");

    let (opener, opened, release) = held_open(&path);
    let first = timed_open(&path, opener);
    recv_real(opened, "the first attempt must open and repair the corpus").await;
    assert!(
        super::open_refused(&path).await,
        "the open must have run redb's repair"
    );

    let Some(second) = finished_within(plain_open(&path), BOUND).await else {
        panic!("a second opener must be refused at once, not queue behind the repair");
    };
    let (second, waited) = second.await.expect("the racer task must not panic");
    let Err(err) = second else {
        panic!("a second opener must never open the file while its repair runs (#3659)");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenWedged>().is_some(),
        "a second opener must be refused, not time out: {err:#}"
    );
    assert!(waited.is_zero(), "the refusal took clock time: {waited:?}");

    tokio::time::advance(TICK).await;
    real_pause(50).await;
    assert!(
        !first.is_finished(),
        "the repairing open's caller keeps waiting past its 1 s timeout (#12819)"
    );
    release
        .send(())
        .expect("the first attempt waits for release");
    let Some(first) = finished_within(first, BOUND).await else {
        panic!("the repairing open must return once its attempt ends");
    };
    let (first, waited) = first.await.expect("the opener task must not panic");
    let store = first.expect("the repairing open must complete, not time out (#12819)");
    assert!(
        waited >= Duration::from_secs(1),
        "the open must complete past its 1 s timeout: {waited:?}"
    );
    assert_eq!(
        store.chunk_count().expect("chunk count"),
        1,
        "the committed chunk must survive the repair"
    );
    drop(store);
    wait_idle(&path).await;
}

/// A slow open with no repair behind it still times out and latches.
///
/// Why (#3659, #718): the repair allowance must not turn a hung open on a
/// blocked volume back into a caller that waits forever. Passes before and
/// after #12819; it guards the protection the fix keeps.
/// What: opens a cleanly closed corpus under a 1 s timeout and holds the
/// attempt after the open. One tick of the paused clock must release the
/// caller with `CorpusOpenTimeout` and 1 s to 2 s elapsed while the attempt
/// is still held; a next caller must then be refused with `CorpusOpenWedged`
/// before the attempt is released.
/// Test: this test.
// #12819: paused clock and a held attempt, so no real-time bound remains.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn slow_open_of_a_clean_corpus_still_times_out() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    drop(CorpusStore::open(&path).expect("create a clean corpus"));

    let (opener, opened, release) = held_open(&path);
    let first = timed_open(&path, opener);
    recv_real(opened, "the first attempt must open the corpus").await;
    assert!(
        !super::open_refused(&path).await,
        "a clean corpus must run no repair"
    );

    tokio::time::advance(TICK).await;
    let Some(first) = finished_within(first, BOUND).await else {
        panic!("the caller must be released at the 1 s timeout, not wait for the open");
    };
    let (first, waited) = first.await.expect("the opener task must not panic");
    let Err(err) = first else {
        panic!("a slow open with no repair must time out");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenTimeout>().is_some(),
        "the caller gets the timeout error: {err:#}"
    );
    // #12884: a clean corpus has no repair pending, so the ordinary wording stays.
    assert!(
        err.to_string().contains("an opener is still running"),
        "a timeout with no repair pending keeps the ordinary message: {err:#}"
    );
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_secs(2),
        "the caller must be released at the 1 s timeout: {waited:?}"
    );

    let Some(next) = finished_within(plain_open(&path), BOUND).await else {
        panic!("the refusal must be immediate");
    };
    let (next, _) = next.await.expect("the next opener task must not panic");
    let Err(err) = next else {
        panic!("the path stays refused while the open runs");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenWedged>().is_some(),
        "the next caller is refused by the latch: {err:#}"
    );
    release.send(()).expect("the attempt waits for release");
    wait_idle(&path).await;
}

/// A caller queued behind another attempt's repair is released at its own
/// open timeout, while the repairing attempt's caller waits it out.
///
/// Why (#12819 critic finding): the repair allowance read the gate-wide flag,
/// so an opener that queued before the repair callback fired inherited the
/// up-to-1 h wait of an attempt that was not its own, defeating the #3659
/// bounded wait. At 2beaa0a563 the queued caller returns only after the first
/// attempt ends.
/// What: the first attempt takes the gate, blocks until a second opener is
/// counted on the gate, then opens an unclean corpus and holds the attempt
/// until the test releases it. Both callers' 1 s timeouts run on tokio's
/// paused clock, which does not move while a blocking open runs, and the test
/// advances it one tick only once the open has returned; so redb's I/O before
/// the repair callback, however slow, never reaches a timeout. After the tick
/// the second must get `CorpusOpenTimeout` with 1 s to 2 s of clock elapsed; a
/// third opener, started while the attempt is held and the clock still, must
/// end with `CorpusOpenWedged`; the first, still waiting after a second tick,
/// returns the store once released.
/// Test: this test.
// #12819: paused clock, so the gate's ticks fall after the repair callback on any disk.
// #12819: `REPAIR_WAIT_CAP` runs on `std::time::Instant`; this test does not cover the cap.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn an_opener_queued_before_a_repair_is_released_at_its_own_timeout() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    write_unclean_corpus(&path, &[sample_chunk("queued-1")]).expect("unclean corpus fixture");

    let (holding_tx, holding_rx) = channel::<()>();
    let (go_tx, go_rx) = channel::<()>();
    let (opened_tx, opened_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let first_path = path.clone();
    let first = tokio::spawn(async move {
        let open_path = first_path.clone();
        open_serialized(&first_path, move || {
            // Inside the attempt, so this one holds the gate's mutex.
            holding_tx
                .send(())
                .map_err(|_| anyhow::anyhow!("test gone"))?;
            go_rx
                .recv_timeout(OPEN_BOUND)
                .map_err(|_| anyhow::anyhow!("no go signal"))?;
            let store = CorpusStore::open(&open_path)?;
            opened_tx
                .send(())
                .map_err(|_| anyhow::anyhow!("test gone"))?;
            release_rx
                .recv_timeout(OPEN_BOUND)
                .map_err(|_| anyhow::anyhow!("no release signal"))?;
            Ok(store)
        })
        .await
    });
    recv_real(holding_rx, "the first attempt must take the gate").await;

    let queued = plain_open(&path);
    let gate = super::gate_for(&path).await;
    assert!(
        real_wait_until(BOUND, || std::future::ready(gate.latch().live >= 2)).await,
        "the second opener never queued"
    );
    assert!(
        !gate.refusing(),
        "the second opener must queue before the repair callback fires"
    );
    go_tx
        .send(())
        .expect("the first attempt waits for the go signal");
    recv_real(
        opened_rx,
        "the first attempt must open and repair the corpus",
    )
    .await;
    assert!(gate.refusing(), "the open must have run redb's repair");

    tokio::time::advance(TICK).await;
    let Some(queued) = finished_within(queued, BOUND).await else {
        panic!(
            "a caller queued behind another attempt's repair must be released at its own \
             1 s timeout, not wait out that repair"
        );
    };
    let (queued, waited) = queued.await.expect("the queued opener task must not panic");
    let Err(err) = queued else {
        panic!("the queued opener must not open the file (#3659)");
    };
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_secs(2),
        "a caller queued behind another attempt's repair must be released at its own \
         1 s timeout, not wait out that repair: {waited:?}"
    );
    assert!(
        err.downcast_ref::<super::CorpusOpenTimeout>().is_some(),
        "the queued caller gets the existing timeout error: {err:#}"
    );

    // #12819: the attempt is held and the clock still, so only a refusal ends this opener.
    let Some(late) = finished_within(plain_open(&path), BOUND).await else {
        panic!("the refusal must be immediate");
    };
    let (late, _) = late.await.expect("the late opener task must not panic");
    let Err(err) = late else {
        panic!("a new opener is refused while the repair runs");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenWedged>().is_some(),
        "a new opener is refused while the repair runs: {err:#}"
    );

    tokio::time::advance(TICK).await;
    real_pause(50).await;
    assert!(
        !first.is_finished(),
        "the repairing attempt's own caller keeps waiting past its second tick (#12819)"
    );
    release_tx
        .send(())
        .expect("the first attempt waits for the release signal");
    let store = first
        .await
        .expect("the opener task must not panic")
        .expect("the repairing attempt's own caller waits it out (#12819)");
    assert_eq!(store.chunk_count().expect("chunk count"), 1);
    drop(store);
    // Let the queued attempt run and end before the tempdir goes away.
    wait_idle(&path).await;
}

/// A timeout during the header flush redb runs before its repair callback
/// says a repair is pending, not that an opener is merely still running.
///
/// Why (#12884): the caller's own repair allowance starts only when redb calls
/// the repair callback, after it has rewritten and flushed the header. A flush
/// that outlasts the open timeout gave the caller the ordinary timeout
/// message, which hid the repair about to start. On origin/main the caller's
/// message is "an opener is still running", so the message assertions fail.
/// What: on an unclean corpus, the opener runs what `open_corpus_db_or_recreate`
/// runs, in order: it builds the repair callback, then waits on a channel in
/// place of redb's slow pre-callback flush, then calls `CorpusStore::open`. One
/// tick of the paused clock during the wait must release the caller at its
/// 1 s timeout with a `CorpusOpenTimeout` that names the pending repair, and a
/// next opener must be refused while the attempt runs.
/// Test: this test.
// #12884: paused clock and a held attempt, so the flush is simulated without sleeps.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_slow_pre_repair_flush_times_out_as_repair_pending() {
    let _timeout = OpenTimeoutGuard::one_second();
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("index.redb");
    write_unclean_corpus(&path, &[sample_chunk("flush-1")]).expect("unclean corpus fixture");

    let (flushing_tx, flushing_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let open_path = path.clone();
    let first = timed_open(&path, move || {
        let _callback = repair_callback(&open_path);
        flushing_tx
            .send(())
            .map_err(|_| anyhow::anyhow!("test gone"))?;
        release_rx
            .recv_timeout(OPEN_BOUND)
            .map_err(|_| anyhow::anyhow!("no release signal"))?;
        CorpusStore::open(&open_path)
    });
    recv_real(flushing_rx, "the attempt must reach the pre-repair flush").await;
    assert!(
        !super::open_refused(&path).await,
        "no repair has been reported before the callback fires"
    );

    tokio::time::advance(TICK).await;
    let Some(first) = finished_within(first, BOUND).await else {
        panic!("a caller in the pre-repair flush is released at its 1 s timeout");
    };
    let (first, waited) = first.await.expect("the opener task must not panic");
    let Err(err) = first else {
        panic!("the attempt is held, so the caller cannot have opened the file");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenTimeout>().is_some(),
        "the caller gets the typed timeout, classified transient (#4333): {err:#}"
    );
    let message = err.to_string();
    assert!(
        message.contains("repair") && message.contains("not closed cleanly"),
        "the timeout must name the pending repair (#12884): {message}"
    );
    assert!(
        !message.contains("an opener is still running"),
        "the timeout must not read as an ordinary slow open (#12884): {message}"
    );
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_secs(2),
        "the caller must be released at the 1 s timeout: {waited:?}"
    );

    let Some(next) = finished_within(plain_open(&path), BOUND).await else {
        panic!("the refusal must be immediate");
    };
    let (next, _) = next.await.expect("the next opener task must not panic");
    let Err(err) = next else {
        panic!("the path stays refused while the attempt runs (#3659)");
    };
    assert!(
        err.downcast_ref::<super::CorpusOpenWedged>().is_some(),
        "the next caller is refused: {err:#}"
    );
    release_tx.send(()).expect("the attempt waits for release");
    wait_idle(&path).await;
}

/// The header probe reads an uncleanly stopped redb file as repair-pending
/// and a cleanly closed one, a non-redb file and a missing file as not.
///
/// Why (#12884): the probe copies redb 4.x's header layout; a redb upgrade
/// that moves the flag must fail here, not silently drop the wording.
/// What: real redb files from the #12819 fixture and a clean close.
/// Test: this test.
#[test]
fn unclean_header_is_read_as_repair_pending() {
    let dir = tempdir().expect("tempdir");
    let unclean = dir.path().join("unclean.redb");
    write_unclean_corpus(&unclean, &[sample_chunk("probe-1")]).expect("unclean corpus fixture");
    assert!(
        header_requires_recovery(&unclean),
        "unclean stop is pending repair"
    );

    let clean = dir.path().join("clean.redb");
    drop(CorpusStore::open(&clean).expect("create a clean corpus"));
    assert!(
        !header_requires_recovery(&clean),
        "a clean close needs no repair"
    );

    let other = dir.path().join("other.redb");
    std::fs::write(&other, b"not a redb file at all").expect("write a non-redb file");
    assert!(
        !header_requires_recovery(&other),
        "a non-redb file is not pending"
    );
    assert!(
        !header_requires_recovery(&dir.path().join("missing.redb")),
        "a missing file is not pending"
    );
}
