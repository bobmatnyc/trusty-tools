//! The `notify` watcher behind `FileWatcher`: OS watches on a root's
//! top-level children plus a poll of the root level itself (#13721).
//!
//! Why: a recursive OS watch on the root made the OS deliver every event under
//! it, excluded subtrees included. Watching only the non-excluded top-level
//! children stops that delivery at the source, on macOS (FSEvents) and Linux
//! (inotify) alike.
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
//! are armed.
//! Test: `excluded_top_level_churn_is_silent_while_a_sibling_edit_arrives`,
//! `root_level_edit_arrives_through_the_poll`,
//! `a_new_top_level_directory_is_rearmed_and_rescanned`,
//! `a_new_excluded_top_level_directory_is_not_armed`,
//! `a_root_inside_claude_worktrees_is_watched_and_indexed`,
//! `a_start_sends_one_rescan_with_no_file_change`,
//! `a_file_written_before_start_is_indexed_by_the_start_rescan`.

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
        let watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| lock(&os_handler).handle_event(res.map(tag_rescan)),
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
        let poll = PollWatcher::new(
            move |res: notify::Result<Event>| on_poll_event(&poll_os, &poll_closed, &handler, res),
            notify::Config::default().with_poll_interval(ROOT_POLL_INTERVAL),
        )?;
        Ok(Self {
            poll,
            os,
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
            let arm = &mut *guard;
            let children: Vec<PathBuf> = arm.armed.drain().collect();
            for child in &children {
                let _ = arm.watcher.unwatch(child);
            }
            arm.root = None;
        }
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
/// re-arm waits on that thread.
fn on_poll_event<F: EventHandler>(
    os: &Weak<Mutex<OsArm>>,
    closed: &AtomicBool,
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

/// Bring one top-level child's OS watch in line with the disk; report whether
/// the OS watch list changed.
fn sync_child(arm: &mut OsArm, child: &Path) -> bool {
    let wanted = is_os_watchable(child);
    let armed = arm.armed.contains(child);
    if wanted && !armed {
        match arm.watcher.watch(child, RecursiveMode::Recursive) {
            Ok(()) => {
                arm.armed.insert(child.to_path_buf());
                true
            }
            Err(err) => {
                tracing::debug!(?err, ?child, "re-arm of a new top-level directory failed");
                false
            }
        }
    } else if !wanted && armed {
        // A failed unwatch means the backend already dropped it (inotify does
        // on delete); the stream was still recreated on FSEvents.
        let _ = arm.watcher.unwatch(child);
        arm.armed.remove(child);
        true
    } else {
        false
    }
}

#[cfg(test)]
#[path = "split_watcher_13721_tests.rs"]
mod tests;
