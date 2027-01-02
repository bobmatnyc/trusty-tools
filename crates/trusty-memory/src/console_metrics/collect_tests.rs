//! Tests for the reply deadline, the stop flag and single-flight in
//! `collect` (#14646).
//!
//! Why: the bug was a reply with no total bound. These tests make one step
//! slow on purpose, through the injectable walks in [`Plan`], and check that
//! the reply comes at the deadline with the unfinished figures null, that the
//! abandoned work stops at its next step, and that a second call starts no
//! second walk.
//! Test: this is the test module.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};

use super::collect::{Plan, Walk};
use super::console_metrics_with;
use crate::engine::PalaceRegistry;
use crate::engine::palace::{Palace, PalaceId};
use crate::service::core_tests::LogCapture;

/// Palaces to seed: more than one report's worth of rows.
const ESTATE: usize = 25;

/// The deadline under test. Long enough for the unblocked phases to finish on
/// a loaded machine, far shorter than the production 20 s.
const DEADLINE: Duration = Duration::from_secs(3);

/// How long a test waits for a reply before it calls the reply late.
const REPLY_BOUND: Duration = Duration::from_secs(15);

/// Longest a gated walk blocks if a test never opens its gate.
const GATE_BOUND: Duration = Duration::from_secs(60);

/// The wait a log test injects before the slot or the blocking thread frees.
const INJECTED: Duration = Duration::from_secs(1);

/// A walk that blocks until the test opens it.
struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            opened: Condvar::new(),
        })
    }

    /// Block until opened, or until [`GATE_BOUND`] so a broken test cannot
    /// hang the runtime's shutdown for ever.
    fn wait(&self) {
        let until = Instant::now() + GATE_BOUND;
        let mut open = self.open.lock();
        while !*open {
            if self.opened.wait_until(&mut open, until).timed_out() {
                return;
            }
        }
    }

    fn open(&self) {
        *self.open.lock() = true;
        self.opened.notify_all();
    }
}

/// Opens the gate when dropped, so a failed assertion leaves no walk blocked.
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// A walk that counts its calls and blocks at `gate`.
fn gated_walk(gate: &Arc<Gate>, calls: &Arc<AtomicUsize>) -> Walk {
    let gate = Arc::clone(gate);
    let calls = Arc::clone(calls);
    Arc::new(move |_: &Path| -> u64 {
        calls.fetch_add(1, Ordering::SeqCst);
        gate.wait();
        0
    })
}

/// A walk that counts its calls and answers 4096 at once.
fn counting_walk(calls: &Arc<AtomicUsize>) -> Walk {
    let calls = Arc::clone(calls);
    Arc::new(move |_: &Path| -> u64 {
        calls.fetch_add(1, Ordering::SeqCst);
        4096
    })
}

fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

/// An `AppState` over [`ESTATE`] palaces, all resident in its registry.
fn seeded_state(data_root: &Path) -> crate::AppState {
    let registry = PalaceRegistry::with_max_open(ESTATE + 4);
    for i in 0..ESTATE {
        let id = format!("p{i:02}");
        let palace = Palace::new(PalaceId::new(id.clone()), id.clone(), data_root.join(&id));
        registry
            .create_palace(data_root, palace)
            .unwrap_or_else(|e| panic!("create_palace({id}) failed: {e:#}"));
    }
    let mut state = crate::AppState::new(data_root.to_path_buf());
    state.registry = Arc::new(registry);
    state
}

/// Call `console_metrics` under `plan`, failing if the reply is late.
async fn reply_within_bound(state: &crate::AppState, plan: Plan) -> Value {
    let reply = tokio::time::timeout(REPLY_BOUND, console_metrics_with(state, plan))
        .await
        .unwrap_or_else(|_| panic!("no reply within {REPLY_BOUND:?}: the deadline did not hold"))
        .expect("console_metrics must not return Err");
    reply["metrics"].clone()
}

/// Why (#14646): the store walk is the step seen past 30 s on a live host,
/// and the reply waited for it. A figure that did not finish must come back
/// null — not a zero, not a partial sum — and the reply must say so.
/// What: 25 resident palaces, a store walk blocked until the test ends, and a
/// 3 s deadline. The reply must arrive, marked partial with only
/// `store_walk` missing, `disk_bytes` null, and every other figure complete.
/// Test: this is the test.
#[tokio::test]
async fn a_slow_store_walk_yields_a_partial_reply_within_the_deadline() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = seeded_state(tmp.path());
    let gate = Gate::new();
    let _release = OpenOnDrop(Arc::clone(&gate));
    let store_calls = counter();

    let metrics = reply_within_bound(
        &state,
        Plan {
            deadline: DEADLINE,
            row_walk: counting_walk(&counter()),
            store_walk: gated_walk(&gate, &store_calls),
        },
    )
    .await;

    assert_eq!(metrics["partial"], true, "{metrics}");
    assert_eq!(metrics["missing_phases"], json!(["store_walk"]));
    assert!(
        metrics["disk_bytes"].is_null(),
        "an unfinished walk must be null, never a partial sum or zero: {}",
        metrics["disk_bytes"]
    );
    assert_eq!(metrics["palace_count"], ESTATE);
    assert_eq!(metrics["counted_palace_count"], ESTATE);
    assert_eq!(metrics["cached_palace_count"], ESTATE);
    assert_eq!(metrics["total_drawers"], 0, "finished totals stay numbers");
    let rows = metrics["palaces"].as_array().expect("palaces array");
    assert_eq!(rows.len(), 20);
    for row in rows {
        assert_eq!(row["stats_source"], "cache", "{row}");
        assert_eq!(row["disk_bytes"], 4096, "{row}");
    }
    assert_eq!(store_calls.load(Ordering::SeqCst), 1);
}

/// Why (#14646): the console retries a call that timed out. Without
/// single-flight each retry started a new blocking walk behind the abandoned
/// one, so the calls stacked.
/// What: a first call leaves its store walk blocked. A second call on the same
/// data root must answer at its own deadline with every phase missing and
/// must not call the walk. Once the walk is released, a third call gets the
/// slot back and answers in full, with neither `partial` nor
/// `missing_phases`.
/// Test: this is the test.
#[tokio::test]
async fn a_call_while_one_runs_starts_no_second_walk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = seeded_state(tmp.path());
    let gate = Gate::new();
    let _release = OpenOnDrop(Arc::clone(&gate));
    let store_calls = counter();
    let gated = || Plan {
        deadline: DEADLINE,
        row_walk: counting_walk(&counter()),
        store_walk: gated_walk(&gate, &store_calls),
    };

    let first = reply_within_bound(&state, gated()).await;
    assert_eq!(first["missing_phases"], json!(["store_walk"]));

    let second = reply_within_bound(&state, gated()).await;
    assert_eq!(second["partial"], true, "{second}");
    assert_eq!(
        second["missing_phases"],
        json!([
            "ram_sample",
            "list_palaces",
            "palace_counts",
            "row_usage",
            "store_walk"
        ])
    );
    assert!(second["palace_count"].is_null(), "{second}");
    assert!(second["total_drawers"].is_null(), "{second}");
    // #14646: no listing ran, so the list is unknown, not an empty store.
    assert!(
        second["palaces"].is_null(),
        "a busy slot must send a null palace list, never []: {}",
        second["palaces"]
    );
    assert_eq!(
        store_calls.load(Ordering::SeqCst),
        1,
        "the second call must not start a second walk"
    );

    gate.open();
    let third = reply_within_bound(
        &state,
        Plan {
            deadline: REPLY_BOUND,
            row_walk: counting_walk(&counter()),
            store_walk: counting_walk(&counter()),
        },
    )
    .await;
    assert!(third.get("partial").is_none(), "a full reply: {third}");
    assert!(third.get("missing_phases").is_none(), "{third}");
    assert_eq!(third["disk_bytes"], 4096);
    assert_eq!(third["total_drawers"], 0);
}

/// Why (#14646): stopping the wait does not stop a blocking task. The work a
/// call abandoned has to end at its next step, or it reads every row and
/// walks the whole store for a reply nobody receives.
/// What: blocks the first row's walk past the deadline. The reply has the
/// counts but no row usage and no store size. After the walk is released, the
/// next call waits for the slot, so when it answers the first work has ended:
/// it must have read one row only and never reached the store walk.
/// Test: this is the test.
#[tokio::test]
async fn abandoned_work_stops_at_the_next_step_boundary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = seeded_state(tmp.path());
    let gate = Gate::new();
    let _release = OpenOnDrop(Arc::clone(&gate));
    let row_calls = counter();
    let store_calls = counter();

    let metrics = reply_within_bound(
        &state,
        Plan {
            deadline: DEADLINE,
            row_walk: gated_walk(&gate, &row_calls),
            store_walk: counting_walk(&store_calls),
        },
    )
    .await;
    assert_eq!(
        metrics["missing_phases"],
        json!(["row_usage", "store_walk"])
    );
    assert_eq!(metrics["counted_palace_count"], ESTATE);
    for row in metrics["palaces"].as_array().expect("palaces array") {
        assert!(row["disk_bytes"].is_null(), "row size not read: {row}");
        assert!(row["last_used_unix"].is_null(), "{row}");
        assert_eq!(row["stats_source"], "cache", "the counts did finish: {row}");
    }

    gate.open();
    let next = reply_within_bound(
        &state,
        Plan {
            deadline: REPLY_BOUND,
            row_walk: counting_walk(&counter()),
            store_walk: counting_walk(&counter()),
        },
    )
    .await;
    assert!(next.get("partial").is_none(), "{next}");
    assert_eq!(
        row_calls.load(Ordering::SeqCst),
        1,
        "the abandoned work must stop before its second row"
    );
    assert_eq!(
        store_calls.load(Ordering::SeqCst),
        0,
        "the abandoned work must never reach the store walk"
    );
}

/// Why (#14646, fail-open): a `list_palaces` error used to become an empty
/// list with the phase marked finished, so the reply said `palace_count: 0`
/// with zero totals and no `partial` — the same reply as an empty store.
/// What: points the data root at a symlink to itself, which no process can
/// list (`ELOOP`, root included). The reply must be partial, name the listing
/// in `missing_phases`, and carry null palace figures, never zeros.
/// Test: this is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_listing_error_is_partial_not_an_empty_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_root = tmp.path().join("loop");
    std::os::unix::fs::symlink(&data_root, &data_root).expect("self-referential symlink");
    let state = crate::AppState::new(data_root);

    let metrics = reply_within_bound(
        &state,
        Plan {
            deadline: DEADLINE,
            row_walk: counting_walk(&counter()),
            store_walk: counting_walk(&counter()),
        },
    )
    .await;

    assert_eq!(
        metrics["partial"], true,
        "a failed listing is not complete: {metrics}"
    );
    assert_eq!(
        metrics["missing_phases"],
        json!(["list_palaces", "palace_counts", "row_usage", "store_walk"])
    );
    for field in [
        "palace_count",
        "counted_palace_count",
        "cached_palace_count",
        "total_drawers",
        "disk_bytes",
    ] {
        assert!(
            metrics[field].is_null(),
            "{field} must be null after a listing error, never 0: {}",
            metrics[field]
        );
    }
    assert!(
        metrics["palaces"].is_null(),
        "a failed listing must send a null palace list, never []: {}",
        metrics["palaces"]
    );
}

/// Why (#14646): a deadline that passes before the listing finishes left the
/// reply's palace list as `[]`, which the Memory tab printed as "No palaces
/// found." on a store full of palaces.
/// What: a runtime with one blocking thread, held past the deadline, so the
/// work never starts. The reply must have every phase missing and a null
/// palace list, never `[]`. The palaces exist, so `[]` would be false.
/// Test: this is the test.
#[test]
fn a_deadline_before_the_listing_sends_no_palace_list() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let tmp = tempfile::tempdir().expect("tempdir");
    // `AppState::new` spawns the BM25 worker, so the state is built inside
    // this runtime, as in `the_log_names_the_blocking_queue_wait`.
    let state = {
        let _enter = runtime.enter();
        seeded_state(tmp.path())
    };
    let busy = Gate::new();
    let _release_busy = OpenOnDrop(Arc::clone(&busy));

    let metrics = runtime.block_on(async {
        let blocker = {
            let busy = Arc::clone(&busy);
            tokio::task::spawn_blocking(move || busy.wait())
        };
        let metrics = reply_within_bound(
            &state,
            Plan {
                deadline: DEADLINE,
                row_walk: counting_walk(&counter()),
                store_walk: counting_walk(&counter()),
            },
        )
        .await;
        busy.open();
        blocker.await.expect("blocker task");
        metrics
    });

    assert_eq!(metrics["partial"], true, "{metrics}");
    assert_eq!(
        metrics["missing_phases"],
        json!([
            "ram_sample",
            "list_palaces",
            "palace_counts",
            "row_usage",
            "store_walk"
        ]),
        "{metrics}"
    );
    assert!(metrics["palace_count"].is_null(), "{metrics}");
    assert!(
        metrics["palaces"].is_null(),
        "a deadline before the listing must send a null palace list, never []: {}",
        metrics["palaces"]
    );
}

/// The seconds a log line gives for the field `name`, written `name 1.23 s`.
/// `None` when the line has no such field or the wait never finished.
fn wait_secs(line: &str, name: &str) -> Option<f64> {
    let rest = line.split(&format!("{name} ")).nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Why (#14646): a slow call's log gave the total and the five phases, but
/// not the time spent waiting for the single-flight slot, so a total built
/// mostly of that wait could not be explained.
/// What: a first call leaves its store walk blocked and so holds the slot. A
/// second call gets no slot: its warn line must name `slot_wait` of at least
/// the whole deadline. A third call's slot frees [`INJECTED`] after it begins
/// and its own store walk blocks: its partial line must name `slot_wait` of at
/// least [`INJECTED`], next to `queue_wait`.
/// Test: this is the test.
#[tokio::test]
async fn the_log_names_the_slot_wait() {
    let (log, _guard) = LogCapture::install();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = seeded_state(tmp.path());
    let held = Gate::new();
    let _release_held = OpenOnDrop(Arc::clone(&held));
    let own = Gate::new();
    let _release_own = OpenOnDrop(Arc::clone(&own));
    let blocked_at = |gate: &Arc<Gate>| Plan {
        deadline: DEADLINE,
        row_walk: counting_walk(&counter()),
        store_walk: gated_walk(gate, &counter()),
    };

    let first = reply_within_bound(&state, blocked_at(&held)).await;
    assert_eq!(first["missing_phases"], json!(["store_walk"]), "{first}");

    let _ = reply_within_bound(&state, blocked_at(&held)).await;
    let busy = log.lines_naming("still running");
    assert_eq!(busy.len(), 1, "one busy-slot line: {busy:?}");
    let waited = wait_secs(&busy[0], "slot_wait")
        .unwrap_or_else(|| panic!("the busy-slot line names no slot_wait: {}", busy[0]));
    assert!(
        waited >= DEADLINE.as_secs_f64(),
        "slot_wait {waited} s is under the {DEADLINE:?} the call waited: {}",
        busy[0]
    );

    // The opener first runs once the call below waits for the slot, so the
    // slot frees at least INJECTED after that call began.
    let opener = {
        let held = Arc::clone(&held);
        tokio::spawn(async move {
            tokio::time::sleep(INJECTED).await;
            held.open();
        })
    };
    let third = reply_within_bound(&state, blocked_at(&own)).await;
    opener.await.expect("opener task");
    assert_eq!(third["missing_phases"], json!(["store_walk"]), "{third}");
    let partial = log.lines_naming("answered partial");
    assert_eq!(partial.len(), 2, "the first and third calls: {partial:?}");
    let waited = wait_secs(&partial[1], "slot_wait")
        .unwrap_or_else(|| panic!("the partial line names no slot_wait: {}", partial[1]));
    assert!(
        waited >= INJECTED.as_secs_f64(),
        "slot_wait {waited} s is under the injected {INJECTED:?}: {}",
        partial[1]
    );
    assert!(
        wait_secs(&partial[1], "queue_wait").is_some(),
        "the partial line names no queue_wait: {}",
        partial[1]
    );
}

/// Why (#14646): the time between `spawn_blocking` and the work starting was
/// in no log field, so a call stuck behind a full blocking pool read as a slow
/// phase or as nothing.
/// What: a runtime with one blocking thread, held by a task that frees it
/// [`INJECTED`] after the call hands its work over. The call's store walk
/// blocks, so it answers partial: its line must name `queue_wait` of at least
/// [`INJECTED`], next to `slot_wait`.
/// Test: this is the test.
#[test]
fn the_log_names_the_blocking_queue_wait() {
    let (log, _guard) = LogCapture::install();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let tmp = tempfile::tempdir().expect("tempdir");
    // #14646: `AppState::new` spawns the BM25 worker, an async task, so the
    // state is built inside this runtime; it takes no blocking thread.
    let state = {
        let _enter = runtime.enter();
        seeded_state(tmp.path())
    };
    let busy = Gate::new();
    let _release_busy = OpenOnDrop(Arc::clone(&busy));
    let walk = Gate::new();
    let _release_walk = OpenOnDrop(Arc::clone(&walk));

    let metrics = runtime.block_on(async {
        let blocker = {
            let busy = Arc::clone(&busy);
            tokio::task::spawn_blocking(move || busy.wait())
        };
        // The opener first runs once the call below waits for its work, which
        // is after the work was handed to the pool.
        let opener = {
            let busy = Arc::clone(&busy);
            tokio::spawn(async move {
                tokio::time::sleep(INJECTED).await;
                busy.open();
            })
        };
        let metrics = reply_within_bound(
            &state,
            Plan {
                deadline: DEADLINE,
                row_walk: counting_walk(&counter()),
                store_walk: gated_walk(&walk, &counter()),
            },
        )
        .await;
        opener.await.expect("opener task");
        blocker.await.expect("blocker task");
        metrics
    });
    walk.open();

    assert_eq!(
        metrics["missing_phases"],
        json!(["store_walk"]),
        "{metrics}"
    );
    let partial = log.lines_naming("answered partial");
    assert_eq!(partial.len(), 1, "{partial:?}");
    let queued = wait_secs(&partial[0], "queue_wait")
        .unwrap_or_else(|| panic!("the partial line names no queue_wait: {}", partial[0]));
    assert!(
        queued >= INJECTED.as_secs_f64(),
        "queue_wait {queued} s is under the injected {INJECTED:?}: {}",
        partial[0]
    );
    assert!(
        wait_secs(&partial[0], "slot_wait").is_some(),
        "the partial line names no slot_wait: {}",
        partial[0]
    );
}
