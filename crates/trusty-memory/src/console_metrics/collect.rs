//! Phased, deadline-bounded collection for `console_metrics` (#14646).
//!
//! Why: the console waits 30 s for this reply, and the daemon had no total
//! bound. Listing palaces, counting every palace, reading the first rows'
//! usage and walking the whole store ran back to back, so one slow walk or lock
//! wait pushed the reply past the console's limit. A `tokio::time::timeout`
//! around the blocking task only stops the waiting: the task runs on, and the
//! console's retries start a second and a third walk behind it.
//! What: [`collect`] runs five [`Phase`]s on one blocking thread. Each finished
//! figure goes into a shared [`Collected`]. The caller waits until the work
//! ends or the plan's deadline passes, then takes what is there. Taking it
//! sets the stop flag under the same lock, so abandoned work commits nothing
//! more and ends at its next step boundary. One collection runs per data root
//! at a time: a call that finds one running waits for it inside its own
//! deadline and never starts a second walk.
//! Test: `a_slow_store_walk_yields_a_partial_reply_within_the_deadline`,
//! `a_call_while_one_runs_starts_no_second_walk`,
//! `abandoned_work_stops_at_the_next_step_boundary`,
//! `the_log_names_the_slot_wait`, `the_log_names_the_blocking_queue_wait`
//! (`collect_tests.rs`), and
//! `a_blocked_count_answers_partial_within_the_deadline` (integration).
//!
//! # What the deadline cannot stop
//!
//! A blocked syscall, redb open, directory walk or `drawers.read()` cannot be
//! interrupted; the stop flag is seen only between palaces, rows and phases. A
//! walk that has started runs on to its own 30 s budget. Single-flight is what
//! keeps that from stacking.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Semaphore;

use super::usage::{self, DaemonUsage};
use super::{MAX_PALACES_IN_REPORT, PalaceCounts, count_palace};
use crate::AppState;
use crate::engine::PalaceRegistry;
use crate::engine::palace::Palace;

/// Longest a `console_metrics` call takes before it answers with what it has.
///
/// Why 20 s: the console's stdio MCP client gives up at 30 s, and this leaves
/// room for the transport. It is also below the 30 s walk budget in
/// `trusty_common::sys_metrics`, so a walk that returned inside it did not stop
/// at its budget with a partial sum.
pub(super) const REPLY_DEADLINE: Duration = Duration::from_secs(20);

/// A call at least this slow logs every phase's duration at `warn`.
const SLOW_CALL: Duration = Duration::from_secs(5);

/// One step of the collection, in the order it runs.
///
/// Why: a slow call has to say which step was slow, and a partial reply has
/// to say which figures are missing. Each figure belongs to exactly one phase.
/// What: `RamSample` runs first because it is two syscalls and one of the
/// tab's two headline figures; the store walk, the step seen past 30 s, runs
/// last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    RamSample,
    ListPalaces,
    PalaceCounts,
    RowUsage,
    StoreWalk,
}

impl Phase {
    const ALL: [Phase; 5] = [
        Phase::RamSample,
        Phase::ListPalaces,
        Phase::PalaceCounts,
        Phase::RowUsage,
        Phase::StoreWalk,
    ];

    /// The name a partial reply's `missing_phases` and the log use.
    pub(super) fn name(self) -> &'static str {
        match self {
            Phase::RamSample => "ram_sample",
            Phase::ListPalaces => "list_palaces",
            Phase::PalaceCounts => "palace_counts",
            Phase::RowUsage => "row_usage",
            Phase::StoreWalk => "store_walk",
        }
    }
}

/// A directory-size function, injectable so a test can make one slow.
pub(super) type Walk = Arc<dyn Fn(&Path) -> u64 + Send + Sync>;

/// How one call collects: its deadline and its two walks.
///
/// Why: the regression test needs a short deadline and a walk it controls; the
/// handler needs the real ones. Both run the same code.
/// What: [`Plan::production`] is the 20 s deadline with the real walks.
pub(super) struct Plan {
    pub(super) deadline: Duration,
    /// Size of one palace directory, for each of the first rows.
    pub(super) row_walk: Walk,
    /// Size of the whole data root.
    pub(super) store_walk: Walk,
}

impl Plan {
    /// The handler's plan: [`REPLY_DEADLINE`] and the real directory walks.
    pub(super) fn production() -> Self {
        Self {
            deadline: REPLY_DEADLINE,
            row_walk: Arc::new(usage::palace_disk_bytes),
            store_walk: Arc::new(usage::store_disk_bytes),
        }
    }
}

/// The totals over every palace that could be counted.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Totals {
    pub(super) counted: usize,
    pub(super) cached: usize,
    pub(super) drawers: usize,
    pub(super) vectors: usize,
    pub(super) rooms: usize,
    pub(super) kg_triples: usize,
}

impl Totals {
    fn add(&mut self, counts: &PalaceCounts) {
        if let PalaceCounts::Counted {
            cached,
            drawers,
            vectors,
            rooms,
            kg_triples,
        } = counts
        {
            self.counted += 1;
            self.cached += usize::from(*cached);
            self.drawers += drawers;
            self.vectors += vectors;
            self.rooms += rooms;
            self.kg_triples += kg_triples;
        }
    }
}

/// One report row's last-used stamp and directory size.
#[derive(Debug, Clone, Copy)]
pub(super) struct RowUsage {
    pub(super) last_used_unix: Option<u64>,
    pub(super) disk_bytes: u64,
}

/// What the collection finished before the caller took it.
///
/// Why: a figure that did not finish must reach the reply as unknown, never as
/// a zero or a partial sum. Every field is `None` (or a shorter list) until
/// its step finished, so the renderer cannot mistake "not reached" for a value.
/// What: `row_counts` and `row_usage` hold the first rows in palace order, one
/// entry per row read; a row past their end was not read. `totals` is set only
/// when every palace was counted.
#[derive(Default)]
pub(super) struct Collected {
    pub(super) ram: Option<DaemonUsage>,
    pub(super) palaces: Option<Arc<Vec<Palace>>>,
    pub(super) row_counts: Vec<PalaceCounts>,
    pub(super) totals: Option<Totals>,
    pub(super) row_usage: Vec<RowUsage>,
    pub(super) disk_bytes: Option<u64>,
    finished: Vec<(Phase, Duration)>,
    running: Option<(Phase, Instant)>,
    // #14646: time the work sat in the blocking-pool queue; `None` until the
    // work started.
    queue_wait: Option<Duration>,
}

impl Collected {
    /// The phases that did not finish, in run order; empty for a full reply.
    pub(super) fn missing(&self) -> Vec<Phase> {
        Phase::ALL
            .into_iter()
            .filter(|phase| !self.finished.iter().any(|(done, _)| done == phase))
            .collect()
    }
}

/// The collection's progress, shared between the caller and the blocking work.
#[derive(Default)]
struct Shared {
    inner: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    stopped: bool,
    collected: Collected,
}

impl Shared {
    /// Apply `update` unless the caller has stopped the work.
    ///
    /// Returns `false` once stopped: the caller has already taken the
    /// figures, so nothing may be added behind its back.
    fn commit(&self, update: impl FnOnce(&mut Collected)) -> bool {
        let mut progress = self.inner.lock();
        if progress.stopped {
            return false;
        }
        update(&mut progress.collected);
        true
    }

    fn is_stopped(&self) -> bool {
        self.inner.lock().stopped
    }

    /// Mark `phase` as running from `since`; `false` once stopped.
    fn begin(&self, phase: Phase, since: Instant) -> bool {
        self.commit(|c| c.running = Some((phase, since)))
    }

    /// Record `phase` finished with its figure; `false` once stopped.
    fn finish(&self, phase: Phase, since: Instant, update: impl FnOnce(&mut Collected)) -> bool {
        self.commit(|c| {
            update(c);
            c.finished.push((phase, since.elapsed()));
            c.running = None;
        })
    }

    /// Set the stop flag and take what has been collected, in one lock.
    fn stop_and_take(&self) -> Collected {
        let mut progress = self.inner.lock();
        progress.stopped = true;
        std::mem::take(&mut progress.collected)
    }
}

/// Collect the `console_metrics` figures within `plan.deadline`.
///
/// Why: see the module docs — the console needs a reply inside 30 s, with the
/// figures that did not finish marked unknown, and abandoned work must not
/// stack.
/// What: waits for this data root's single-flight slot, then runs the phases on
/// the blocking pool and waits for them, both inside one deadline. On the
/// deadline it stops the work and returns what finished. A call that cannot get
/// the slot in time returns an empty [`Collected`], every phase missing. Logs
/// the slot wait, the blocking-pool queue wait and each phase's duration at
/// `warn` for a partial or slow call; the busy-slot answer logs its slot wait.
/// Test: `a_slow_store_walk_yields_a_partial_reply_within_the_deadline`,
/// `a_call_while_one_runs_starts_no_second_walk`,
/// `abandoned_work_stops_at_the_next_step_boundary`,
/// `the_log_names_the_slot_wait`, `the_log_names_the_blocking_queue_wait`.
pub(super) async fn collect(state: &AppState, plan: Plan) -> Collected {
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + plan.deadline;

    let slot = flight_slot(&state.data_root);
    let permit = match tokio::time::timeout_at(deadline, slot.acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        // Nothing closes the semaphore, so `Ok(Err(_))` cannot happen; both
        // arms mean "no slot", and neither may start a second walk.
        Ok(Err(_)) | Err(_) => {
            // #14646: the whole wait was the slot wait; name it as that field.
            tracing::warn!(
                "console_metrics: an earlier collection was still running; \
                 answering with no figures; slot_wait {:.2} s",
                started.elapsed().as_secs_f64()
            );
            return Collected::default();
        }
    };
    // #14646: the slot wait and the queue wait are logged next to the phases,
    // so the total adds up.
    let slot_wait = started.elapsed();

    let shared = Arc::new(Shared::default());
    let spawned = Instant::now();
    let worker = {
        let shared = Arc::clone(&shared);
        let registry = Arc::clone(&state.registry);
        let data_root = state.data_root.clone();
        let Plan {
            row_walk,
            store_walk,
            ..
        } = plan;
        tokio::task::spawn_blocking(move || {
            // The slot is held until the work really ends, not until the call
            // stops waiting for it.
            let _permit = permit;
            // #14646: once stopped, the call has logged the wait as unfinished.
            let queue_wait = spawned.elapsed();
            shared.commit(|c| c.queue_wait = Some(queue_wait));
            let began = Instant::now();
            let mut own = Vec::new();
            run_phases(
                &registry,
                &data_root,
                &row_walk,
                &store_walk,
                &shared,
                &mut own,
            );
            // #14646: only work the caller stopped is abandoned; a listing
            // error also ends the work early, and its own warn says why.
            if shared.is_stopped() && own.len() < Phase::ALL.len() {
                tracing::warn!(
                    "console_metrics: abandoned collection ended {:.1} s after it began; {}",
                    began.elapsed().as_secs_f64(),
                    phase_line(&own, None)
                );
            }
        })
    };

    if let Ok(Err(e)) = tokio::time::timeout_at(deadline, worker).await {
        tracing::error!("console_metrics: collection task failed: {e}");
    }
    let collected = shared.stop_and_take();
    log_call(started.elapsed(), slot_wait, spawned, &collected);
    collected
}

/// Run every phase in order, stopping at the first step boundary after a stop.
///
/// What: each phase records its start, does its work, and commits its figure
/// with its duration; `own` gets the same durations, for the abandoned-work
/// log. The count loop and the row loop check the stop flag before each palace
/// and each row. A listing error ends the work with the listing unfinished.
/// Test: `a_listing_error_is_partial_not_an_empty_store`.
fn run_phases(
    registry: &PalaceRegistry,
    data_root: &Path,
    row_walk: &Walk,
    store_walk: &Walk,
    shared: &Shared,
    own: &mut Vec<(Phase, Duration)>,
) {
    let since = Instant::now();
    if !shared.begin(Phase::RamSample, since) {
        return;
    }
    let ram = usage::sample_ram();
    own.push((Phase::RamSample, since.elapsed()));
    if !shared.finish(Phase::RamSample, since, |c| c.ram = Some(ram)) {
        return;
    }

    let since = Instant::now();
    if !shared.begin(Phase::ListPalaces, since) {
        return;
    }
    // #14646: a listing that failed is not an empty store. The phase stays
    // unfinished, so the palace figures read null and the reply is partial;
    // the count and row phases have nothing to work on and do not run.
    let palaces = match PalaceRegistry::list_palaces(data_root) {
        Ok(v) => Arc::new(v),
        Err(e) => {
            tracing::warn!("console_metrics: list_palaces failed, palace figures unknown: {e:#}");
            return;
        }
    };
    own.push((Phase::ListPalaces, since.elapsed()));
    let listed = Arc::clone(&palaces);
    if !shared.finish(Phase::ListPalaces, since, |c| c.palaces = Some(listed)) {
        return;
    }

    let since = Instant::now();
    if !shared.begin(Phase::PalaceCounts, since) {
        return;
    }
    let mut totals = Totals::default();
    for (rank, info) in palaces.iter().enumerate() {
        if shared.is_stopped() {
            return;
        }
        let counts = count_palace(registry, info);
        totals.add(&counts);
        if rank < MAX_PALACES_IN_REPORT && !shared.commit(|c| c.row_counts.push(counts)) {
            return;
        }
    }
    own.push((Phase::PalaceCounts, since.elapsed()));
    if !shared.finish(Phase::PalaceCounts, since, |c| c.totals = Some(totals)) {
        return;
    }

    let since = Instant::now();
    if !shared.begin(Phase::RowUsage, since) {
        return;
    }
    for info in palaces.iter().take(MAX_PALACES_IN_REPORT) {
        if shared.is_stopped() {
            return;
        }
        // #6424: one small file read per row. #6928: the row's directory size.
        let row = RowUsage {
            last_used_unix: crate::palace_last_used::read(&info.data_dir),
            disk_bytes: row_walk(info.data_dir.as_path()),
        };
        if !shared.commit(|c| c.row_usage.push(row)) {
            return;
        }
    }
    own.push((Phase::RowUsage, since.elapsed()));
    if !shared.finish(Phase::RowUsage, since, |_| {}) {
        return;
    }

    let since = Instant::now();
    if !shared.begin(Phase::StoreWalk, since) {
        return;
    }
    let disk_bytes = store_walk(data_root);
    own.push((Phase::StoreWalk, since.elapsed()));
    shared.finish(Phase::StoreWalk, since, |c| c.disk_bytes = Some(disk_bytes));
}

/// Log one call: `warn` with both waits and every phase when it is partial or
/// slow.
///
/// What: the line reads `slot_wait`, then `queue_wait` (or how long the work
/// had been queued when it never started), then the five phases, so the total
/// is their sum plus a small rest. `spawned` is when the work was handed to
/// the blocking pool.
/// Test: `the_log_names_the_slot_wait`, `the_log_names_the_blocking_queue_wait`.
fn log_call(elapsed: Duration, slot_wait: Duration, spawned: Instant, collected: &Collected) {
    let missing = collected.missing();
    // #14646: the two waits before the first phase, in the phases' format.
    let queue = match collected.queue_wait {
        Some(took) => format!("queue_wait {:.2} s", took.as_secs_f64()),
        None => format!(
            "queue_wait unfinished after {:.2} s",
            spawned.elapsed().as_secs_f64()
        ),
    };
    let line = format!(
        "slot_wait {:.2} s, {queue}, {}",
        slot_wait.as_secs_f64(),
        phase_line(&collected.finished, collected.running)
    );
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|p| p.name()).collect();
        tracing::warn!(
            "console_metrics: answered partial after {:.1} s, missing {}; {line}",
            elapsed.as_secs_f64(),
            names.join(", ")
        );
    } else if elapsed >= SLOW_CALL {
        tracing::warn!(
            "console_metrics: slow call, {:.1} s; {line}",
            elapsed.as_secs_f64()
        );
    } else {
        tracing::debug!("console_metrics: {:.1} s; {line}", elapsed.as_secs_f64());
    }
}

/// One line naming every phase with its duration, or how far it got.
fn phase_line(finished: &[(Phase, Duration)], running: Option<(Phase, Instant)>) -> String {
    let mut line = String::new();
    for phase in Phase::ALL {
        if !line.is_empty() {
            line.push_str(", ");
        }
        let done = finished.iter().find(|(p, _)| *p == phase);
        // `write!` into a `String` cannot fail.
        let _ = match (done, running) {
            (Some((_, took)), _) => write!(line, "{} {:.2} s", phase.name(), took.as_secs_f64()),
            (None, Some((p, since))) if p == phase => write!(
                line,
                "{} unfinished after {:.2} s",
                phase.name(),
                since.elapsed().as_secs_f64()
            ),
            (None, _) => write!(line, "{} not finished", phase.name()),
        };
    }
    line
}

/// This data root's single-flight slot: one permit, held by the running work.
///
/// Why keyed by data root rather than global: two daemons' states in one
/// process (the test suite) walk different trees and must not wait on each
/// other; two states on one root would walk the same tree and should.
/// What: a process-wide map from data root to a one-permit semaphore. An entry
/// is never removed; a daemon has one data root.
fn flight_slot(data_root: &Path) -> Arc<Semaphore> {
    static SLOTS: OnceLock<Mutex<HashMap<PathBuf, Arc<Semaphore>>>> = OnceLock::new();
    let mut slots = SLOTS.get_or_init(Mutex::default).lock();
    Arc::clone(
        slots
            .entry(data_root.to_path_buf())
            .or_insert_with(|| Arc::new(Semaphore::new(1))),
    )
}
