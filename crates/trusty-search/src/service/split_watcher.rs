//! The `notify` watcher behind `FileWatcher`: OS watches on a root's
//! top-level children plus a poll of the root level itself (#13721).
//!
//! Why: a recursive OS watch on the root made the OS deliver every event under
//! it, excluded subtrees included. Watching only the non-excluded top-level
//! children stops that delivery at the source. `FileWatcher` uses this watcher
//! on FSEvents (macOS) only; every other backend keeps one recursive watch on
//! the root (`watcher::watch_mode_for`, see #13721).
//! What: [`SplitRootWatcher`] is the `T: Watcher` that
//! `notify_debouncer_mini::new_debouncer_opt` builds. Its `watch(root)` polls
//! `root` at depth 1 every [`ROOT_POLL_INTERVAL`] (`notify::PollWatcher`,
//! nothing registered with the OS) and hands each path of
//! `watch_scope::os_watch_list(root)` to a `RecommendedWatcher`, recursively.
//! When the poll sees a top-level entry appear or disappear, the OS watch list
//! is changed to match and a rescan sentinel follows, because FSEvents
//! recreates its stream on every watch-list change and events in that window
//! are lost. Both watchers feed the debouncer's one handler. For the same
//! reason `watch` sends one rescan sentinel once the start has armed its
//! children: an edit under a child armed early is lost while later children
//! are armed. A removal the OS reports for an armed top-level directory is
//! noted, and the next poll event re-arms that directory by path.
//! A re-arm that fails is logged at warn and still sends the rescan sentinel.
//! Test: `excluded_top_level_churn_is_silent_while_a_sibling_edit_arrives`,
//! `root_level_edit_arrives_through_the_poll`,
//! `a_new_top_level_directory_is_rearmed_and_rescanned`,
//! `a_new_excluded_top_level_directory_is_not_armed`,
//! `a_save_under_a_claude_worktrees_root_is_indexed_on_fsevents_only`,
//! `a_start_sends_one_rescan_with_no_file_change`,
//! `a_file_written_before_start_is_indexed_by_the_start_rescan`,
//! `a_recreated_top_level_directory_is_rearmed`,
//! `a_renamed_and_recreated_top_level_directory_is_rearmed`,
//! `a_renamed_top_level_directory_is_watched_under_its_new_name`,
//! `a_directory_moved_out_of_the_root_is_silent_on_fsevents_and_a_sibling_edit_arrives`,
//! `a_rename_to_an_excluded_name_is_silent_on_fsevents_and_a_sibling_edit_arrives`,
//! `only_a_removed_top_level_path_is_noted`,
//! `a_rename_or_modify_of_a_top_level_path_is_not_noted`,
//! `a_failed_rearm_rescans_and_stays_unarmed`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use notify::{
    Event, EventHandler, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher,
    WatcherKind,
};

use crate::service::watch_scope::{is_excluded_top_level, is_os_watchable, os_watch_list};
use crate::service::watcher::{rescan_sentinel_path, tag_rescan};

/// How often the root level is polled (#13721). A change to a file directly
/// in the root, or a new top-level directory, is seen up to this late.
pub(crate) const ROOT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// The OS half: the backend watcher and the top-level children it watches.
struct OsArm {
    watcher: RecommendedWatcher,
    /// The canonical root, set by `watch`; `None` before it and after `unwatch`.
    root: Option<PathBuf>,
    armed: HashSet<PathBuf>,
}

/// Top-level directories the OS half reported removed, waiting for the poll
/// thread to re-arm them (#13721).
///
/// Why: the OS callback cannot re-arm. A `watch` from it blocks on its own
/// thread, and the `os` mutex is held by the poll thread while that thread
/// waits on the OS thread. This set has its own mutex, held only for a set
/// operation and never across a call into `notify`, so the OS callback can
/// take it without a lock cycle.
/// What: `root` mirrors `OsArm::root`; `removed` holds direct children of it
/// that were deleted.
#[derive(Default)]
struct TopRemovals {
    root: Option<PathBuf>,
    removed: HashSet<PathBuf>,
}

/// A watcher that watches a root's non-excluded top-level children through the
/// OS and polls the root level itself (#13721).
///
/// Why: see the module doc. It also keeps the `Flag::Rescan` tap the former
/// `RescanTapWatcher` provided: the OS half's events pass through
/// `tag_rescan` before the debouncer, which would otherwise discard the flag.
/// What: `new` wraps the debouncer's handler in one mutex that both halves
/// lock to deliver. The poll half holds only a `Weak` to the OS half, so the
/// OS watcher is dropped, and its stream stopped, where `FileWatcher` is
/// dropped (inside the bounded teardown), not on the poll thread.
pub(crate) struct SplitRootWatcher {
    // Declared first so it drops first: the poll stops before the OS half goes.
    poll: PollWatcher,
    os: Arc<Mutex<OsArm>>,
    /// #13721: removals of top-level directories the OS half reported.
    removals: Arc<Mutex<TopRemovals>>,
    /// Set when teardown starts; a re-arm already running checks it.
    closed: Arc<AtomicBool>,
    /// #13721: sends the rescan sentinel through the debouncer's handler.
    rescan: Box<dyn Fn() + Send + Sync>,
}

/// Lock `m`; a poisoned lock still holds valid data here.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watcher for SplitRootWatcher {
    fn new<F: EventHandler>(handler: F, config: notify::Config) -> notify::Result<Self> {
        let handler = Arc::new(Mutex::new(handler));
        let os_handler = Arc::clone(&handler);
        // #13721: `watch` signals the end of the start through this.
        let start_handler = Arc::clone(&handler);
        let rescan: Box<dyn Fn() + Send + Sync> = Box::new(move || send_rescan(&start_handler));
        let removals = Arc::new(Mutex::new(TopRemovals::default()));
        let os_removals = Arc::clone(&removals);
        let watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                // #13721: note a removed top-level directory for the poll's re-arm.
                if let Ok(event) = &res {
                    note_top_level_removal(&os_removals, event);
                }
                lock(&os_handler).handle_event(res.map(tag_rescan))
            },
            config,
        )?;
        let os = Arc::new(Mutex::new(OsArm {
            watcher,
            root: None,
            armed: HashSet::new(),
        }));
        let closed = Arc::new(AtomicBool::new(false));
        let poll_os = Arc::downgrade(&os);
        let poll_closed = Arc::clone(&closed);
        let poll_removals = Arc::clone(&removals);
        let poll = PollWatcher::new(
            move |res: notify::Result<Event>| {
                on_poll_event(&poll_os, &poll_closed, &poll_removals, &handler, res)
            },
            notify::Config::default().with_poll_interval(ROOT_POLL_INTERVAL),
        )?;
        Ok(Self {
            poll,
            os,
            removals,
            closed,
            rescan,
        })
    }

    /// Watch `root` split: polled at depth 1, its non-excluded top-level
    /// directories watched recursively through the OS. The mode is ignored;
    /// the root itself is never handed to the OS watcher.
    ///
    /// Why: on FSEvents every child `watch` recreates the stream from "now", so
    /// an edit under a child armed early in the start is lost (#13721).
    /// What: once every child is armed and the lock released, sends one rescan
    /// sentinel through the debouncer, as a re-arm does; the consumer then
    /// reconciles the root once. A start that fails returns before the send. A
    /// root with no OS-watched child (poll only) sends nothing: no stream was
    /// recreated.
    /// Test: `a_start_sends_one_rescan_with_no_file_change`,
    /// `a_file_written_before_start_is_indexed_by_the_start_rescan`,
    /// `a_new_excluded_top_level_directory_is_not_armed`.
    fn watch(&mut self, root: &Path, _mode: RecursiveMode) -> notify::Result<()> {
        // A missing root fails here, as the single recursive watch did.
        let root = root
            .canonicalize()
            .map_err(|e| notify::Error::io(e).add_path(root.to_path_buf()))?;
        // Poll first: a child created after the listing below is then a
        // Create the poll reports, and the re-arm adds it.
        self.poll.watch(&root, RecursiveMode::NonRecursive)?;
        let children =
            os_watch_list(&root).map_err(|e| notify::Error::io(e).add_path(root.clone()))?;
        // #13721: before any child is armed, so a removal during the start is noted.
        lock(&self.removals).root = Some(root.clone());
        let mut guard = lock(&self.os);
        let arm = &mut *guard;
        arm.root = Some(root);
        for child in children {
            if arm.armed.contains(&child) {
                continue;
            }
            match arm.watcher.watch(&child, RecursiveMode::Recursive) {
                Ok(()) => {
                    arm.armed.insert(child);
                }
                // Gone since the listing: nothing to watch.
                Err(_) if child.symlink_metadata().is_err() => {}
                Err(err) => return Err(err),
            }
        }
        // #13721: after the last child `watch`, outside the lock, cover the
        // events the stream recreations dropped during the start.
        let armed_any = !arm.armed.is_empty();
        drop(guard);
        if armed_any {
            (self.rescan)();
        }
        Ok(())
    }

    fn unwatch(&mut self, root: &Path) -> notify::Result<()> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        {
            let mut guard = lock(&self.os);
            unwatch_all(&mut guard);
            guard.root = None;
        }
        // #13721: nothing is left to re-arm.
        *lock(&self.removals) = TopRemovals::default();
        self.poll.unwatch(&root)
    }

    fn configure(&mut self, option: notify::Config) -> notify::Result<bool> {
        lock(&self.os).watcher.configure(option)
    }

    fn kind() -> WatcherKind {
        RecommendedWatcher::kind()
    }
}

impl Drop for SplitRootWatcher {
    fn drop(&mut self) {
        // Fields drop after this: `poll` first, then the OS half.
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// Handle one root-level poll event: re-arm the OS half, then forward.
///
/// What: runs on the poll thread. Any path that is a direct child of the root
/// brings the OS watch list in line with the disk (`sync_child`); a change
/// sends the rescan sentinel. Paths of excluded top-level entries, and the
/// root's own entry, are dropped, so churn in them produces no event. Before
/// `watch` records the root, events pass through unfiltered. A poll error (an
/// unreadable or dangling top-level entry) recurs on every scan, so it is
/// logged at debug rather than sent on as a watcher warning. Never called with
/// `handler` held: the OS backend's thread takes `handler` to deliver, and a
/// re-arm waits on that thread. #13721: every poll event, the root's own entry
/// included, first re-arms the top-level directories the OS half reported
/// removed (`rearm_removed`); `removals` is released before any call into
/// `notify`.
fn on_poll_event<F: EventHandler>(
    os: &Weak<Mutex<OsArm>>,
    closed: &AtomicBool,
    removals: &Mutex<TopRemovals>,
    handler: &Mutex<F>,
    res: notify::Result<Event>,
) {
    let mut event = match res {
        Ok(event) => event,
        Err(err) => {
            tracing::debug!(?err, "root-level poll error");
            return;
        }
    };
    let Some(os) = os.upgrade() else { return };
    let mut changed = false;
    {
        let mut guard = lock(&os);
        if closed.load(Ordering::SeqCst) {
            return;
        }
        let arm = &mut *guard;
        // #13721: take the set and release its lock before re-arming.
        let removed = std::mem::take(&mut lock(removals).removed);
        for child in &removed {
            changed |= rearm_removed(arm, child);
        }
        if let Some(root) = arm.root.clone() {
            event.paths.retain(|path| {
                // The root's own entry only reports its directory mtime.
                if *path == root {
                    return false;
                }
                if path.parent() != Some(root.as_path()) {
                    return true;
                }
                if path.file_name().is_some_and(is_excluded_top_level) {
                    return false;
                }
                changed |= sync_child(arm, path);
                true
            });
        }
    }
    drop(os);
    if changed {
        // #13721: the watch-list change recreated the FSEvents stream; the
        // reconcile this triggers covers the gap and the new directory.
        send_rescan(handler);
    }
    if !event.paths.is_empty() {
        lock(handler).handle_event(Ok(event));
    }
}

/// Send the rescan sentinel through the debouncer's handler (#13721); the
/// debouncer keys events by path, so sentinels in one window become one.
fn send_rescan<F: EventHandler>(handler: &Mutex<F>) {
    let rescan = Event::new(EventKind::Other).add_path(rescan_sentinel_path());
    lock(handler).handle_event(Ok(rescan));
}

/// Note the top-level directories a removal event from the OS half names
/// (#13721).
///
/// Why: a deleted top-level directory stays recorded as armed, so one
/// recreated under the same name would never be watched again. The removal
/// event is the one signal that this happened.
/// What: runs on the OS backend's thread. For an `EventKind::Remove` event,
/// records each path whose parent is the root in `removed`. Any other kind, a
/// rename or an mtime or content change of the directory included, is
/// ignored: FSEvents reports a rename as `RenameMode::Any`, which the poll's
/// per-path `sync_child` already handles. Takes only the `removals` mutex,
/// never `os`.
/// Test: `only_a_removed_top_level_path_is_noted`,
/// `a_rename_or_modify_of_a_top_level_path_is_not_noted`.
fn note_top_level_removal(removals: &Mutex<TopRemovals>, event: &Event) {
    if !matches!(event.kind, EventKind::Remove(_)) {
        return;
    }
    let mut guard = lock(removals);
    let TopRemovals { root, removed } = &mut *guard;
    let Some(root) = root.as_deref() else { return };
    for path in &event.paths {
        if path.parent() == Some(root) {
            removed.insert(path.clone());
        }
    }
}

/// Re-arm one top-level directory the OS half reported removed (#13721);
/// report whether a rescan is needed.
///
/// What: a directory still recorded as armed is unwatched (FSEvents still
/// holds the path) and forgotten, then `sync_child` arms it again if it
/// exists. A rescan is needed when it was armed or a re-arm was attempted.
/// Test: `a_recreated_top_level_directory_is_rearmed`.
fn rearm_removed(arm: &mut OsArm, child: &Path) -> bool {
    let was_armed = arm.armed.remove(child);
    if was_armed {
        let _ = arm.watcher.unwatch(child);
    }
    sync_child(arm, child) || was_armed
}

/// Unwatch and forget every armed directory, ignoring errors.
fn unwatch_all(arm: &mut OsArm) {
    for child in arm.armed.drain() {
        let _ = arm.watcher.unwatch(&child);
    }
}

/// Bring one top-level child's OS watch in line with the disk; report whether
/// a rescan is needed (the OS watch list changed, or a re-arm failed).
fn sync_child(arm: &mut OsArm, child: &Path) -> bool {
    let wanted = is_os_watchable(child);
    let armed = arm.armed.contains(child);
    if wanted && !armed {
        let result = arm.watcher.watch(child, RecursiveMode::Recursive);
        record_rearm(&mut arm.armed, child, result)
    } else if !wanted && armed {
        // A failed unwatch means the backend already dropped it; the stream
        // was still recreated on FSEvents.
        let _ = arm.watcher.unwatch(child);
        arm.armed.remove(child);
        true
    } else {
        false
    }
}

/// Record the result of arming one top-level directory after the start;
/// report whether a rescan is needed, which is always (#13721).
///
/// Why: a failed re-arm used to be logged at debug and sent no rescan, so the
/// directory's files were never indexed live and nothing said why.
/// What: `Ok` records `child` as armed. `Err` is logged at warn with the
/// directory and the error, and `child` is left unrecorded, so the next poll
/// event for it tries again. Either way the caller sends one rescan, so the
/// reconcile indexes what is on disk.
/// Test: `a_failed_rearm_rescans_and_stays_unarmed`.
fn record_rearm(armed: &mut HashSet<PathBuf>, child: &Path, result: notify::Result<()>) -> bool {
    match result {
        Ok(()) => {
            armed.insert(child.to_path_buf());
        }
        Err(err) => {
            tracing::warn!(
                dir = %child.display(),
                error = %err,
                "could not watch a top-level directory; a later poll event for it retries"
            );
        }
    }
    true
}

#[cfg(test)]
#[path = "split_watcher_13721_tests.rs"]
mod tests;
