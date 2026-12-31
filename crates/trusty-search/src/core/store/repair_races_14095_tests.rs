//! #14095: the in-place repair beside a full query load, and beside writes.
//!
//! A search is held at a known point by a distance function or a filter that
//! waits on a [`Latch`]. Every wait has a deadline, and no wait on a latch
//! outlives its [`Latch`] guard, so a red test ends instead of hanging.
//! Only names that exist before the fix are used, so this file also compiles
//! against the commit it must fail on.

use std::fmt::Debug;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use usearch::ScalarKind;

use super::super::store_config::VectorQuant;
use super::clustered_vectors::{clustered_points, Blobs};
use super::types::{CompactMode, VectorStore};
use super::usearch_compact::GRAPH_HEAL_EPOCH;
use super::usearch_requant::no_fault;
use super::usearch_store::UsearchStore;

const DIM: usize = 8;

/// Deadline of every wait; reached only when a test is already failing.
const DEADLINE: Duration = Duration::from_secs(120);

enum Event {
    /// A thread is inside usearch and holds a search slot.
    Inside,
    /// A poll of a query returned `Pending`; one event for each such poll.
    Waiting,
    /// A query finished.
    Done(Result<(), String>),
    /// The repair ended, with this result.
    Repaired(String),
}

struct Gate {
    shut: AtomicBool,
    lock: Mutex<()>,
    opened: Condvar,
    events: UnboundedSender<Event>,
}

impl Gate {
    /// Returns at once while the gate is open; otherwise reports the thread
    /// and waits for the gate to open.
    fn pass(&self) {
        if !self.shut.load(Ordering::Acquire) {
            return;
        }
        // #14095: free the runtime worker; its next task may own the tombstones mutex.
        tokio::task::block_in_place(|| {
            let mut guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
            if !self.shut.load(Ordering::Acquire) {
                return;
            }
            let _ = self.events.send(Event::Inside);
            while self.shut.load(Ordering::Acquire) {
                guard = self.opened.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
        });
    }
}

/// Owner of a [`Gate`], open at first; dropping it opens the gate.
struct Latch {
    gate: Arc<Gate>,
    events: UnboundedReceiver<Event>,
}

impl Latch {
    fn new() -> Self {
        let (tx, events) = unbounded_channel();
        let gate = Arc::new(Gate {
            shut: AtomicBool::new(false),
            lock: Mutex::new(()),
            opened: Condvar::new(),
            events: tx,
        });
        Self { gate, events }
    }

    fn shut(&self) {
        self.gate.shut.store(true, Ordering::Release);
    }

    fn open(&self) {
        let _guard = self.gate.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.gate.shut.store(false, Ordering::Release);
        self.gate.opened.notify_all();
    }

    async fn event(&mut self) -> Result<Event, String> {
        tokio::time::timeout(DEADLINE, self.events.recv())
            .await
            .map_err(|_| "no event before the deadline".to_string())?
            .ok_or_else(|| "event channel closed".to_string())
    }

    /// Wait until `n` more threads hold a slot and each of the `started` ones
    /// is inside or waits. A finished query or repair is an error, because
    /// none can finish while the gate is shut.
    async fn inside(&mut self, phase: &str, n: usize, started: usize) -> Result<(), String> {
        let (mut seen, mut waiting) = (0, 0);
        while seen < n || seen + waiting < started {
            let why = match self.event().await {
                Ok(Event::Inside) => {
                    seen += 1;
                    continue;
                }
                Ok(Event::Waiting) => {
                    waiting += 1;
                    continue;
                }
                Ok(Event::Done(result)) => format!("a query ended: {result:?}"),
                Ok(Event::Repaired(end)) => format!("the repair ended: {end}"),
                Err(e) => e,
            };
            return Err(format!(
                "{phase}: {seen} of {n} inside, {waiting} waited, {started} started: {why}"
            ));
        }
        Ok(())
    }

    /// Wait until `n` queries have finished; the first failed one is the error.
    async fn finished(&mut self, phase: &str, n: usize) -> Result<(), String> {
        let mut seen = 0;
        while seen < n {
            let why = match self.event().await {
                Ok(Event::Done(Ok(()))) => {
                    seen += 1;
                    continue;
                }
                Ok(Event::Done(Err(e))) | Err(e) => e,
                Ok(_) => continue,
            };
            return Err(format!("{phase}: {seen} of {n} finished: {why}"));
        }
        Ok(())
    }

    /// Run `work`, a repair, and report its end, a panic included.
    fn repair<T: Debug + Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let events = self.gate.events.clone();
        tokio::spawn(async move {
            let end = tokio::spawn(work).await;
            let _ = events.send(Event::Repaired(format!("{end:?}")));
            end.expect("the repair panicked")
        })
    }

    /// Make every distance computation of the live graph pass the gate.
    async fn watch(&self, store: &UsearchStore) {
        let mut index = store.index.write().await;
        assert!(index.scalar_kind() == ScalarKind::F16, "`cosine` reads f16");
        let gate = Arc::clone(&self.gate);
        index.change_metric::<f32>(Box::new(move |a: *const f32, b: *const f32| {
            gate.pass();
            cosine(a.cast(), b.cast())
        }));
    }
}

impl Drop for Latch {
    fn drop(&mut self) {
        self.open();
    }
}

/// Decode one f16; the corpus holds no infinity or NaN.
fn f16_to_f32(bits: u16) -> f32 {
    let (exponent, mantissa) = (u32::from(bits >> 10) & 0x1f, u32::from(bits) & 0x3ff);
    let size = if exponent == 0 {
        mantissa as f32 * 2f32.powi(-24)
    } else {
        f32::from_bits(((exponent + 112) << 23) | (mantissa << 13))
    };
    if bits >> 15 == 1 {
        -size
    } else {
        size
    }
}

/// Cosine distance of two stored f16 vectors of [`DIM`] components.
fn cosine(a: *const u16, b: *const u16) -> f32 {
    // SAFETY: usearch passes two vectors of the index's own dimensions and
    // precision, which `Latch::watch` checked to be f16.
    let (a, b) = unsafe {
        (
            std::slice::from_raw_parts(a, DIM),
            std::slice::from_raw_parts(b, DIM),
        )
    };
    let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f16_to_f32(*x), f16_to_f32(*y));
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    1.0 - ab / (aa * bb).sqrt()
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Queries one graph must serve at a time: one per CPU, and at least the
/// daemon's default request limit of 8.
fn most_queries() -> usize {
    cores().max(8)
}

/// Threads of a sweep of 10K keys or more.
fn sweep_threads() -> usize {
    (cores() / 2).clamp(1, 8)
}

fn corpus(n: usize) -> Vec<Vec<f32>> {
    let blobs = Blobs {
        dim: DIM,
        clusters: 30,
        sigma: 0.6,
    };
    clustered_points(n, blobs, 14095)
}

/// `points[from..]` as items `c<from>`, `c<from + 1>`, ...
fn items(points: &[Vec<f32>], from: usize) -> Vec<(String, Vec<f32>)> {
    let named = points.iter().enumerate().skip(from);
    named.map(|(i, v)| (format!("c{i}"), v.clone())).collect()
}

async fn build(points: &[Vec<f32>]) -> UsearchStore {
    let store = UsearchStore::new(DIM).expect("store");
    store.upsert_batch(&items(points, 0)).await.expect("upsert");
    store
}

async fn reload(path: &Path) -> UsearchStore {
    UsearchStore::load_from(path)
        .await
        .expect("load")
        .expect("snapshot")
}

/// Poll `future` once.
async fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx))).await
}

/// Run `future` and report each of its polls that has to wait.
async fn report_waits<F: Future + Unpin>(
    mut future: F,
    events: &UnboundedSender<Event>,
) -> F::Output {
    std::future::poll_fn(|cx| {
        let polled = std::pin::Pin::new(&mut future).poll(cx);
        if polled.is_pending() {
            let _ = events.send(Event::Waiting);
        }
        polled
    })
    .await
}

/// Repair the open build of `store`, then mark it due again. The graph does
/// not change in between, so the first sweep of the next repair finds every
/// key and is its last one.
async fn leave_one_clean_sweep(store: &UsearchStore) {
    let report = store.repair_in_place(no_fault()).await.expect("repair");
    assert_eq!(report.stranded, 0, "the corpus must be repairable");
    store.compact.set_heal_epoch(0);
}

/// #14095: the sweep of a build end and a query load far above the CPU count
/// (a raised `TRUSTY_MAX_CONCURRENT_REQUESTS`) use usearch at the same time.
/// Red without the fix: a query fails with "No available threads to lock".
/// Red too without the admission limit: the gate opens only when every query
/// is inside usearch or waits for admission, so none can come late and miss
/// the full pool.
#[test]
fn a_sweep_and_a_raised_query_load_fit_the_search_slots() {
    let queries = 3 * most_queries();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(queries + 4)
        .enable_all()
        .build()
        .expect("runtime");
    // No panic in here once the gate is shut: dropping the runtime would wait
    // for the threads a red run leaves blocked in usearch.
    let verdict = runtime.block_on(async {
        let points = corpus(10_200);
        let store = Arc::new(build(&points).await);
        let mut latch = Latch::new();
        latch.watch(&store).await;
        latch.shut();
        let repair = {
            let store = Arc::clone(&store);
            latch.repair(async move { store.finish_build(no_fault()).await })
        };
        latch.inside("sweep", sweep_threads(), 0).await?;
        // Every query first queues here, so after the release each one makes
        // exactly one more event while the gate is shut.
        let queued = store.tombstones.lock().await;
        for query in points.into_iter().take(queries) {
            let (store, events) = (Arc::clone(&store), latch.gate.events.clone());
            tokio::spawn(async move {
                let result = report_waits(store.search(&query, 10), &events).await;
                let result = result.map(drop).map_err(|e| format!("{e:#}"));
                let _ = events.send(Event::Done(result));
            });
        }
        latch.inside("tombstones", 0, queries).await?;
        drop(queued);
        latch.inside("queries", most_queries(), queries).await?;
        latch.open();
        latch.finished("gate open", queries).await?;
        let report = tokio::time::timeout(DEADLINE, repair)
            .await
            .map_err(|_| "repair end: 0 of 1 ended before the deadline".to_string())?
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))?;
        report.map(drop).ok_or_else(|| "no repair ran".to_string())
    });
    runtime.shutdown_background();
    assert_eq!(verdict, Ok(()));
}

/// Hold a full query load and a sweep's threads inside the graph at once.
async fn check_slots(store: &UsearchStore, after: &str) {
    let threads = most_queries() + sweep_threads();
    let mut latch = Latch::new();
    latch.shut();
    for _ in 0..threads {
        let (index, gate) = (Arc::clone(&store.index), Arc::clone(&latch.gate));
        // Not a runtime thread: a red run leaves it blocked in usearch.
        std::thread::spawn(move || {
            let index = index.blocking_read();
            let found = index.filtered_search(&[1f32; DIM], 1, |_| {
                gate.pass();
                true
            });
            let result = found.map(drop).map_err(|e| e.to_string());
            let _ = gate.events.send(Event::Done(result));
        });
    }
    let held = latch.inside("slots", threads, 0).await;
    assert_eq!(held, Ok(()), "after {after}");
    latch.open();
    assert_eq!(
        latch.finished("gate open", threads).await,
        Ok(()),
        "after {after}"
    );
}

/// #14095: each path that reserves, loads, maps, rebuilds or swaps the graph
/// leaves room for a full query load beside a sweep.
#[tokio::test]
async fn the_search_slots_survive_every_graph_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let points = corpus(3000);
    let store = build(&points[..50]).await;
    check_slots(&store, "new").await;

    for (id, v) in items(&points[..600], 50) {
        store.upsert(&id, v).await.expect("upsert");
    }
    check_slots(&store, "growth by single upserts").await;
    store
        .upsert_batch(&items(&points, 600))
        .await
        .expect("upsert");
    check_slots(&store, "growth by a batch").await;

    store
        .compact_graph(CompactMode::Always)
        .await
        .expect("compact");
    check_slots(&store, "a compaction").await;

    store.save(&path).await.expect("save");
    drop(store);
    let store = reload(&path).await;
    check_slots(&store, "a snapshot load").await;
    store.ensure_mutable().await.expect("promote");
    check_slots(&store, "a promotion").await;
    // Settle the mode: `TRUSTY_HNSW_MMAP_SERVE` decides how a load serves.
    store.try_demote_to_view().await.expect("demote");
    check_slots(&store, "a demotion").await;

    store
        .requantize(VectorQuant::None, false)
        .await
        .expect("requantize");
    check_slots(&store, "a precision change").await;

    // The snapshot vanishes under a mapped store; the next write rebuilds
    // the graph from the mapping.
    store.try_demote_to_view().await.expect("demote");
    std::fs::remove_file(&path).expect("remove the snapshot");
    store.ensure_mutable().await.expect("rebuild from the view");
    check_slots(&store, "a rebuild from the view").await;

    // A demotion that fails inside usearch empties the graph. The file opens
    // but holds no index; a missing one never reaches usearch (#14484).
    store.save(&path).await.expect("save");
    std::fs::remove_file(&path).expect("remove the snapshot");
    std::fs::write(&path, [0u8; 128]).expect("write the broken file");
    assert!(!store.try_demote_to_view().await.expect("demote"));
    assert_eq!(store.index.read().await.size(), 0, "usearch emptied it");
    store.upsert("late", points[0].clone()).await.expect("add");
    check_slots(&store, "a failed demotion").await;
}

/// #14095: a write that lands during the last sweep, or between that sweep and
/// the marker step, leaves the repair due in memory and on disk.
/// Red without the fix: the marker is current although no sweep saw the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_during_the_last_sweep_keeps_the_repair_due() {
    // 5000 keys are two slices of the sweep, and the write lands between
    // them. 3000 are one, and the write lands after it.
    for n in [5000, 3000] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hnsw.usearch");
        let points = corpus(n + 1);
        let store = Arc::new(build(&points[..n]).await);
        let mut latch = Latch::new();
        latch.watch(&store).await;
        leave_one_clean_sweep(&store).await;

        latch.shut();
        let repair = {
            let store = Arc::clone(&store);
            latch.repair(async move { store.repair_in_place(no_fault()).await })
        };
        // The sweep has copied its keys and holds the graph for one slice.
        latch.inside("sweep", 1, 0).await.expect("the sweep runs");
        let late = items(&points, n);
        let mut write = store.upsert_batch(&late);
        assert!(
            poll_once(&mut write).await.is_pending(),
            "the write must queue behind the held slice"
        );
        latch.open();
        write.await.expect("upsert");
        let report = repair.await.expect("join").expect("repair");
        assert_eq!(report.stranded, 0, "{n}: that sweep was the last one");
        assert_eq!(store.graph_heal_epoch(), 0, "{n}: the repair is still due");

        store.save(&path).await.expect("save");
        let loaded = reload(&path).await;
        assert_eq!(loaded.graph_heal_epoch(), 0, "{n}: due on disk too");
        assert!(loaded.compact.build_open(), "{n}: the build is not closed");

        let report = store.compact_graph(CompactMode::BuildEnd).await;
        let report = report.expect("build end").expect("a repair was due");
        assert_eq!((report.stranded, report.vectors_after), (0, n + 1));
        assert_eq!(store.graph_heal_epoch(), GRAPH_HEAL_EPOCH);
    }
}

/// #14095: a restart resumes an embed pass while the load-time repair runs,
/// and the pass's last wave lands in the repair's last sweep. The end of the
/// pass must repair the graph again before it closes the build.
/// Red without the fix: the end of the pass finds nothing due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_pass_that_overlaps_the_load_repair_is_repaired_at_its_end() {
    const N: usize = 3000;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let points = corpus(N + 1);
    let store = build(&points[..N]).await;
    store.save(&path).await.expect("checkpoint");
    drop(store);

    let store = Arc::new(reload(&path).await);
    // A promotion resets the distance function, so it comes first.
    store.ensure_mutable().await.expect("promote");
    let mut latch = Latch::new();
    latch.watch(&store).await;
    leave_one_clean_sweep(&store).await;

    latch.shut();
    let heal = {
        let store = Arc::clone(&store);
        latch.repair(async move { store.heal_on_load(&|| false).await })
    };
    latch
        .inside("load repair", 1, 0)
        .await
        .expect("the load repair runs");
    let last_wave = items(&points, N);
    let mut write = store.upsert_batch(&last_wave);
    assert!(
        poll_once(&mut write).await.is_pending(),
        "the wave must queue behind the held slice"
    );
    latch.open();
    write.await.expect("last wave");
    let end = store.compact_graph(CompactMode::BuildEnd).await;
    let healed = heal.await.expect("join").expect("load heal");
    assert_eq!(healed.expect("the load repair was due").stranded, 0);

    let end = end.expect("build end").expect("the wave needs a repair");
    assert_eq!((end.stranded, end.vectors_after), (0, N + 1));
    store.save(&path).await.expect("save");
    let loaded = reload(&path).await;
    assert_eq!(loaded.graph_heal_epoch(), GRAPH_HEAL_EPOCH);
    assert!(!loaded.compact.build_open(), "the build is closed");
}
