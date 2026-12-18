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
//! are armed. A removal the OS reports for an armed top-level directory is
//! noted, and the next poll event re-arms that directory, because inotify
//! drops its watch with the deleted directory and a recreated one is unwatched.
//! inotify watches by inode, so a renamed top-level directory keeps its
//! watches under the old name, and its new name shares them. On inotify
//! (`WatcherKind::Inotify`, read at run time) the poll therefore never changes
//! the watch list one path at a time: a rename noted by the OS half
//! (`MOVE_SELF`), a noted removal, or any top-level directory the poll sees
//! appear or disappear, rebuilds the whole list (`rebuild_watch_list`). FSEvents
//! watches paths, reports a rename as `RenameMode::Any`, and so records no
//! rename note; on macOS the per-path re-arm runs as before and the rebuild
//! never runs.
//! A re-arm that fails is logged at warn and still sends the rescan sentinel.
//! Test: `excluded_top_level_churn_is_silent_while_a_sibling_edit_arrives`,
//! `root_level_edit_arrives_through_the_poll`,
//! `a_new_top_level_directory_is_rearmed_and_rescanned`,
//! `a_new_excluded_top_level_directory_is_not_armed`,
//! `a_root_inside_claude_worktrees_is_watched_and_indexed`,
//! `a_start_sends_one_rescan_with_no_file_change`,
//! `a_file_written_before_start_is_indexed_by_the_start_rescan`,
//! `a_recreated_top_level_directory_is_rearmed`,
//! `a_renamed_and_recreated_top_level_directory_is_rearmed`,
//! `a_renamed_top_level_directory_is_watched_under_its_new_name`,
//! `a_top_level_directory_moved_out_of_the_root_is_silent`,
//! `a_top_level_directory_renamed_to_an_excluded_name_is_silent`,
//! `only_a_removed_top_level_path_is_noted`,
//! `only_a_renamed_away_top_level_path_is_noted`,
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
/// What: `root` mirrors `OsArm::root`; `removed` and `renamed` hold direct
/// children of it that were deleted or renamed away.
#[derive(Default)]
struct TopRemovals {
    root: Option<PathBuf>,
    removed: HashSet<PathBuf>,
    /// #13721: renamed away (inotify `MOVE_SELF`); the poll rebuilds the list.
    renamed: HashSet<PathBuf>,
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
/// `notify`. Any rename note rebuilds the whole list (`rebuild_watch_list`)
/// once, after the paths are filtered. On inotify a removal note, and a
/// top-level directory that is watchable but not armed or armed but no longer
/// watchable, rebuild it too instead of `rearm_removed` and `sync_child`.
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
        // #13721: take the sets and release their lock before re-arming.
        let (removed, renamed) = {
            let mut noted = lock(removals);
            (
                std::mem::take(&mut noted.removed),
                std::mem::take(&mut noted.renamed),
            )
        };
        // #13721: a renamed directory's watches follow its inode; rebuild. On
        // inotify a removal rebuilds too, so no watch changes one path alone.
        let by_inode = watches_by_inode();
        let mut rebuild = !renamed.is_empty() || (by_inode && !removed.is_empty());
        if !by_inode {
            for child in &removed {
                changed |= rearm_removed(arm, child);
            }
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
                if by_inode {
                    // #13721: a per-path watch or unwatch can hit a descriptor
                    // a renamed directory shares; change the list only whole.
                    rebuild |= is_os_watchable(path) != arm.armed.contains(path.as_path());
                } else {
                    changed |= sync_child(arm, path);
                }
                true
            });
            if rebuild {
                changed |= rebuild_watch_list(arm, &root);
            }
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
/// Why: inotify drops its watch when the watched directory is deleted, so a
/// directory recreated under the same name is unwatched while still recorded
/// as armed. The removal event is the one signal that this happened.
/// What: runs on the OS backend's thread. For an `EventKind::Remove` event,
/// records each path whose parent is the root in `removed`; for a rename-from
/// event (`Modify(Name(From))`, inotify's `MOVE_SELF` on an armed directory),
/// in `renamed`. Any other kind, an mtime or content change of the directory
/// included, is ignored. Takes only the `removals` mutex, never `os`.
/// Test: `only_a_removed_top_level_path_is_noted`,
/// `only_a_renamed_away_top_level_path_is_noted`.
fn note_top_level_removal(removals: &Mutex<TopRemovals>, event: &Event) {
    use notify::event::{ModifyKind, RenameMode};
    let removal = match event.kind {
        EventKind::Remove(_) => true,
        // #13721: `mv d d.old && mkdir d` leaves the watch on the moved inode.
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => false,
        _ => return,
    };
    let mut guard = lock(removals);
    let TopRemovals {
        root,
        removed,
        renamed,
    } = &mut *guard;
    let Some(root) = root.as_deref() else { return };
    let noted = if removal { removed } else { renamed };
    for path in &event.paths {
        if path.parent() == Some(root) {
            noted.insert(path.clone());
        }
    }
}

/// Re-arm one top-level directory the OS half reported removed (#13721);
/// report whether a rescan is needed.
///
/// What: a directory still recorded as armed is unwatched (inotify already
/// dropped it; FSEvents still holds the path) and forgotten, then
/// `sync_child` arms it again if it exists. A rescan is needed when it was
/// armed or a re-arm was attempted. #13721: path-based backends only; on
/// inotify the note runs `rebuild_watch_list` instead.
/// Test: `a_recreated_top_level_directory_is_rearmed`.
fn rearm_removed(arm: &mut OsArm, child: &Path) -> bool {
    let was_armed = arm.armed.remove(child);
    if was_armed {
        let _ = arm.watcher.unwatch(child);
    }
    sync_child(arm, child) || was_armed
}

/// Unwatch and forget every armed directory, ignoring errors; return them.
fn unwatch_all(arm: &mut OsArm) -> Vec<PathBuf> {
    let children: Vec<PathBuf> = arm.armed.drain().collect();
    for child in &children {
        let _ = arm.watcher.unwatch(child);
    }
    children
}

/// Whether the OS backend watches by inode, as inotify does (#13721).
fn watches_by_inode() -> bool {
    matches!(RecommendedWatcher::kind(), WatcherKind::Inotify)
}

/// Rebuild the root's OS watch list from scratch (#13721); report whether a
/// rescan is needed, which is always.
///
/// Why: inotify watches by inode. After `mv d e` the watches of `d` serve
/// `e` under the name `d`, and arming `e` reuses their descriptors, so an
/// `unwatch(d)` after that removes `e`'s watch, and a `d` never unwatched keeps
/// delivering a moved-away tree under stale names.
/// What: every armed directory is unwatched first, errors ignored (inotify may
/// already have dropped the watch, or stop at the first failed removal); only
/// then is each path of `os_watch_list(root)` watched through `record_rearm`,
/// so no `unwatch` can follow a `watch` here. If the root cannot be listed,
/// the previously armed paths that are still watchable are watched again.
/// Runs on the poll thread with the `os` lock held.
/// Test: `a_renamed_and_recreated_top_level_directory_is_rearmed`,
/// `a_renamed_top_level_directory_is_watched_under_its_new_name`,
/// `a_top_level_directory_moved_out_of_the_root_is_silent`,
/// `a_top_level_directory_renamed_to_an_excluded_name_is_silent`,
/// `a_recreated_top_level_directory_is_rearmed`.
fn rebuild_watch_list(arm: &mut OsArm, root: &Path) -> bool {
    let previous = unwatch_all(arm);
    let children = os_watch_list(root).unwrap_or_else(|err| {
        tracing::warn!(
            root = %root.display(),
            error = %err,
            "could not list the root to rebuild its watches; watching the previous list"
        );
        previous
            .into_iter()
            .filter(|child| is_os_watchable(child))
            .collect()
    });
    for child in children {
        let result = arm.watcher.watch(&child, RecursiveMode::Recursive);
        record_rearm(&mut arm.armed, &child, result);
    }
    true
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
        // A failed unwatch means the backend already dropped it (inotify does
        // on delete); the stream was still recreated on FSEvents.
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
