//! The plan-store watch behind `ta plan run` (#13293).
//!
//! Why: the runner re-read every plan store every 30 s whether or not
//! anything changed. A file watch wakes it at once when a store changes, so
//! an idle runner does no work between safety checks.
//! What: [`NotifyWatch`] arms a recursive `notify` watch on the assistants
//! root. Its callback runs [`StoreFilter::classify`] and feeds an
//! [`EventSink`]: a change is one permit on a `tokio::sync::Notify` (a burst
//! coalesces into one wake), a fault goes on a channel. This module has no
//! timer; the one periodic timer is [`super::run::SAFETY_CHECK`], which also
//! re-arms the watch, so a watch that died without a word is replaced.
//! Test: `super::tests::run_tests` — `an_event_for_another_file_does_not_wake_the_loop`,
//! `a_watch_error_or_lost_events_is_a_fault`,
//! `a_watcher_error_runs_one_pass_and_rearms_at_the_safety_check`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::event::{CreateKind, ModifyKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::{Notify, mpsc};

use super::store::PLANS_FILE;
use crate::assistants::STORES_DIR;

/// The words every watch-fault report starts with.
pub const WATCH_FAILED: &str = "store watch failed";

/// What one watcher event means to the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// A plan store may have changed: run a pass.
    Wake,
    /// The watch can no longer be trusted: run a pass, re-arm at the next
    /// safety check.
    Fault(String),
}

/// Sorts watcher events into wakes, faults and noise.
///
/// Why: the runner's own fold opens the store read+append, and on Linux its
/// close is `Access(Close(Write))`; waking on that would make every pass
/// cause another.
/// What: an error, a rescan notice (inotify queue overflow) or a remove or
/// rename of the root itself is a [`Signal::Fault`]. A create, remove, data
/// change or rename of a `plans.jsonl` is a [`Signal::Wake`], and so is a
/// new `stores` directory or instance home. A store written into a new
/// directory before notify watches it sends no event; the safety check
/// reads it. Everything else is `None`.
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
        let wakes = match event.kind {
            // #13293: a new home or `stores` directory wakes at once; a
            // store written before its watch is the safety check's.
            EventKind::Create(CreateKind::Folder) => {
                event.paths.iter().any(|p| self.is_new_store_dir(p))
            }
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
    faults: mpsc::UnboundedSender<String>,
}

impl EventSink {
    /// A store changed. Stores one permit if the loop is busy, so a change
    /// during a pass causes exactly one more pass.
    pub fn wake(&self) {
        self.changed.notify_one();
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
            Some(Signal::Fault(why)) => self.fault(why),
            None => {}
        }
    }
}

/// The events [`super::run::run_loop`] waits on: store changes and faults.
/// Test: `only_the_safety_check_runs_without_a_change_or_a_due_plan`.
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
/// Why: the loop rebuilds the watch after a fault, and tests drive the loop
/// without a real filesystem.
/// What: `arm` drops any old watch and starts a new one feeding `sink`;
/// `disarm` drops it, so a faulted watcher stops queueing faults.
/// Test: `a_watcher_error_runs_one_pass_and_rearms_at_the_safety_check`,
/// `a_silently_dead_watch_is_rearmed_at_the_next_safety_check`.
pub trait StoreWatch {
    /// Start watching, replacing any watch this value held.
    fn arm(&mut self, sink: &EventSink) -> Result<(), String>;
    /// Stop watching.
    fn disarm(&mut self);
}

/// The real watch: `notify`'s recommended watcher on the assistants root.
///
/// What: `arm` creates the root if it is missing (a failure is the arm's
/// error), then watches it recursively.
/// Test: `run_picks_up_a_plan_added_by_another_writer`,
/// `a_read_only_fold_of_the_store_wakes_nothing`,
/// `a_runner_started_on_a_missing_root_picks_up_a_new_home`.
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
        // #13293: a runner started before the first assistant has no root
        // yet; create it so the watch sees the first home at once.
        std::fs::create_dir_all(&self.root)
            .map_err(|e| format!("cannot create {}: {e}", self.root.display()))?;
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
