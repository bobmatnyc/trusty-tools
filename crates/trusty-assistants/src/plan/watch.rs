//! The plan-store watch behind `ta plan run` (#13293).
//!
//! Why: the runner re-read every plan store every 30 s whether or not
//! anything changed. A file watch wakes it only when a store changes, so an
//! idle runner does no work.
//! What: [`NotifyWatch`] arms a recursive `notify` watch on the assistants
//! root. Its callback runs [`StoreFilter::classify`] and feeds an
//! [`EventSink`]: a change is one permit on a `tokio::sync::Notify` (a burst
//! coalesces into one wake), a fault goes on a channel. [`Rearm`] is the
//! fault state [`super::run::run_loop`] keeps. The loop has two timers, and
//! neither runs while the watch is healthy and quiet: the re-arm backoff
//! after a fault, and one [`NEW_DIR_SETTLE`] catch-up pass after a new
//! store directory appears.
//! Test: `super::tests::run_tests` — `an_event_for_another_file_does_not_wake_the_loop`,
//! `a_new_home_gets_one_delayed_catch_up_pass`,
//! `a_watch_error_or_lost_events_is_a_fault`,
//! `a_watcher_error_rearms_and_runs_one_catch_up_pass`,
//! `a_failing_arm_is_reported_once_and_retried_with_backoff`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::event::{CreateKind, ModifyKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use super::run::MIN_WAIT;
use super::store::PLANS_FILE;
use super::tick::TickReport;
use crate::assistants::STORES_DIR;

/// The words every watch-fault report starts with.
pub const WATCH_FAILED: &str = "store watch failed";

/// How long after a new store directory the loop runs its one catch-up pass.
///
/// Why (#13293): notify's inotify backend reports a new directory, then
/// adds the watch on it after its read batch. A `plans.jsonl` written in
/// that gap sends no event. The gap is microseconds to milliseconds; 2 s
/// covers a loaded host and a writer's lock wait plus `fsync`, and stays
/// far inside #12836's 60 s pickup bound.
/// Test: `a_new_home_gets_one_delayed_catch_up_pass`.
pub const NEW_DIR_SETTLE: Duration = Duration::from_secs(2);

/// The longest wait between two re-arm attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// What one watcher event means to the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// A plan store may have changed: run a pass.
    Wake,
    /// #13293: a new `stores` directory or instance home appeared: run a
    /// pass now and one catch-up pass [`NEW_DIR_SETTLE`] later.
    NewDir,
    /// The watch can no longer be trusted: re-arm it, then run a pass.
    Fault(String),
}

/// Sorts watcher events into wakes, faults and noise.
///
/// Why: the runner's own fold opens the store read+append, and on Linux its
/// close is `Access(Close(Write))`; waking on that would make every pass
/// cause another.
/// What: an error, a rescan notice (inotify queue overflow) or a remove or
/// rename of the root itself is a [`Signal::Fault`]. A create, remove, data
/// change or rename of a `plans.jsonl` is a [`Signal::Wake`]. A new
/// `stores` directory or instance home is a [`Signal::NewDir`]: notify's
/// inotify backend watches a new directory only after it reports it, so a
/// store created in it at once sends no event of its own. Everything else
/// is `None`.
/// Test: `an_event_for_another_file_does_not_wake_the_loop`,
/// `a_watch_error_or_lost_events_is_a_fault`.
#[derive(Debug, Clone)]
pub struct StoreFilter {
    /// The root as given, and as the OS reports it (macOS canonicalises).
    roots: Vec<PathBuf>,
}

impl StoreFilter {
    /// A filter for events under `root`.
    pub fn new(root: &Path) -> Self {
        let mut roots = vec![root.to_path_buf()];
        if let Ok(canon) = root.canonicalize()
            && canon.as_path() != root
        {
            roots.push(canon);
        }
        Self { roots }
    }

    /// What `event` means; `None` for an event the runner ignores.
    pub fn classify(&self, event: &notify::Result<Event>) -> Option<Signal> {
        let event = match event {
            Ok(event) => event,
            Err(e) => return Some(Signal::Fault(e.to_string())),
        };
        if event.need_rescan() {
            return Some(Signal::Fault("the watch dropped events".to_string()));
        }
        let on_root = event.paths.iter().any(|p| self.roots.contains(p));
        if on_root
            && matches!(
                event.kind,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
            )
        {
            return Some(Signal::Fault("the assistants root was removed".to_string()));
        }
        if event.kind == EventKind::Create(CreateKind::Folder) {
            // #13293: the run loop adds one delayed catch-up pass for these.
            let new = event.paths.iter().any(|p| self.is_new_store_dir(p));
            return new.then_some(Signal::NewDir);
        }
        let wakes = match event.kind {
            EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any | ModifyKind::Name(_)) => {
                event.paths.iter().any(|p| is_plans_file(p))
            }
            _ => false,
        };
        wakes.then_some(Signal::Wake)
    }

    /// A `stores` directory, or a directory directly under the root.
    fn is_new_store_dir(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|n| n == STORES_DIR)
            || path
                .parent()
                .is_some_and(|p| self.roots.iter().any(|r| r == p))
    }
}

/// Whether `path` names a plan store file.
fn is_plans_file(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == PLANS_FILE)
}

/// The sending half of [`StoreEvents`]; the watcher callback holds a clone.
/// Test: `a_store_change_from_another_writer_wakes_the_loop`.
#[derive(Debug, Clone)]
pub struct EventSink {
    pub(super) changed: Arc<Notify>,
    /// #13293: set by a new store directory, taken by the loop on its wake.
    new_dir: Arc<AtomicBool>,
    faults: mpsc::UnboundedSender<String>,
}

impl EventSink {
    /// A store changed. Stores one permit if the loop is busy, so a change
    /// during a pass causes exactly one more pass.
    pub fn wake(&self) {
        self.changed.notify_one();
    }

    /// A new store directory appeared: a wake that also asks for one
    /// delayed catch-up pass. The flag is set before the permit, so the wake
    /// it causes always sees it.
    pub fn new_dir(&self) {
        self.new_dir.store(true, Ordering::SeqCst);
        self.changed.notify_one();
    }

    /// Whether a new store directory appeared since the last call.
    pub(super) fn take_new_dir(&self) -> bool {
        self.new_dir.swap(false, Ordering::SeqCst)
    }

    /// The watch failed with `why`.
    pub fn fault(&self, why: impl Into<String>) {
        // The receiver lives as long as the loop; after it, nobody listens.
        let _ = self.faults.send(why.into());
    }

    /// Feed one watcher event through `filter`.
    fn feed(&self, filter: &StoreFilter, event: &notify::Result<Event>) {
        match filter.classify(event) {
            Some(Signal::Wake) => self.wake(),
            Some(Signal::NewDir) => self.new_dir(),
            Some(Signal::Fault(why)) => self.fault(why),
            None => {}
        }
    }
}

/// The events [`super::run::run_loop`] waits on: store changes and faults.
/// Test: `no_pass_runs_without_a_store_change_or_a_due_plan`.
#[derive(Debug)]
pub struct StoreEvents {
    sink: EventSink,
    pub(super) faults: mpsc::UnboundedReceiver<String>,
}

impl Default for StoreEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreEvents {
    /// No change pending and no fault.
    pub fn new() -> Self {
        let (tx, faults) = mpsc::unbounded_channel();
        Self {
            sink: EventSink {
                changed: Arc::new(Notify::new()),
                new_dir: Arc::new(AtomicBool::new(false)),
                faults: tx,
            },
            faults,
        }
    }

    /// A sender for this source; the watcher (or a test) holds it.
    pub fn sink(&self) -> EventSink {
        self.sink.clone()
    }

    /// Drop faults still queued from a watcher that is gone.
    pub(super) fn drain_faults(&mut self) {
        while self.faults.try_recv().is_ok() {}
    }
}

/// Something that can (re-)arm the store watch.
///
/// Why: the loop must rebuild the watch after a fault, and tests must drive
/// the loop without a real filesystem.
/// What: `arm` drops any old watch and starts a new one feeding `sink`;
/// `disarm` drops it.
/// Test: `a_watcher_error_rearms_and_runs_one_catch_up_pass`.
pub trait StoreWatch {
    /// Start watching, replacing any watch this value held.
    fn arm(&mut self, sink: &EventSink) -> Result<(), String>;
    /// Stop watching.
    fn disarm(&mut self);
}

/// The real watch: `notify`'s recommended watcher on the assistants root.
/// Test: `run_picks_up_a_plan_added_by_another_writer`,
/// `a_read_only_fold_of_the_store_wakes_nothing`.
pub struct NotifyWatch {
    root: PathBuf,
    watcher: Option<RecommendedWatcher>,
}

impl NotifyWatch {
    /// A watch on `root`, not yet armed.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            watcher: None,
        }
    }
}

impl StoreWatch for NotifyWatch {
    fn arm(&mut self, sink: &EventSink) -> Result<(), String> {
        // #13293: the old watcher goes first, so its callback stops feeding.
        self.watcher = None;
        let filter = StoreFilter::new(&self.root);
        let to = sink.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            to.feed(&filter, &event);
        })
        .map_err(|e| format!("cannot start a file watcher: {e}"))?;
        watcher
            .watch(&self.root, RecursiveMode::Recursive)
            .map_err(|e| format!("cannot watch {}: {e}", self.root.display()))?;
        self.watcher = Some(watcher);
        Ok(())
    }

    fn disarm(&mut self) {
        self.watcher = None;
    }
}

/// The watch's fault state: armed, or waiting to re-arm.
///
/// What: [`Self::fault`] starts a retry at [`MIN_WAIT`] and returns the one
/// report for the fault; each failed retry doubles the wait up to
/// [`MAX_BACKOFF`] and reports nothing; [`Self::armed`] clears it.
/// Test: `a_failing_arm_is_reported_once_and_retried_with_backoff`.
#[derive(Debug, Default)]
pub(super) struct Rearm {
    retry_at: Option<Instant>,
    backoff: Duration,
}

impl Rearm {
    /// Whether a re-arm is pending.
    pub(super) fn faulted(&self) -> bool {
        self.retry_at.is_some()
    }

    /// When to try the next re-arm, if one is pending.
    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Record a new fault; the report to hand out once.
    pub(super) fn fault(&mut self, why: &str) -> TickReport {
        self.backoff = MIN_WAIT;
        self.retry_at = Some(Instant::now() + self.backoff);
        TickReport {
            runs: Vec::new(),
            errors: vec![format!(
                "{WATCH_FAILED}: {why}; re-arming it, then one catch-up pass"
            )],
        }
    }

    /// A re-arm failed again: wait longer, report nothing.
    pub(super) fn retry_failed(&mut self, why: &str) {
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        self.retry_at = Some(Instant::now() + self.backoff);
        tracing::debug!(%why, backoff = ?self.backoff, "plan store watch: re-arm failed");
    }

    /// The watch is armed again.
    pub(super) fn armed(&mut self) {
        self.retry_at = None;
    }
}
