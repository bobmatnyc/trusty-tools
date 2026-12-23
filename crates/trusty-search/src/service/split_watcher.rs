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
//! #13721: the OS half's raw callback drops, before the debouncer sees them,
//! events under nested skip directories at any depth (`a/node_modules/`,
//! `pkg/sub/target/`) under every root, and the Architect's churn paths under
//! the Architect root only (`watch_scope::is_noise_path`). A root inside a
//! directory another split watcher already OS-watches arms nothing: it is fed
//! from that watcher's stream (`SplitRootWatcher::attach_to_host`).
//! Test: `excluded_top_level_churn_is_silent_while_a_sibling_edit_arrives`,
//! `a_root_nested_in_a_watched_directory_arms_nothing_and_still_gets_events`,
//! `nested_excluded_dirs_at_two_depths_never_reach_the_raw_handler`,
//! `architect_noise_paths_are_dropped_while_a_sibling_edit_arrives`,
//! `a_plain_root_keeps_its_local_cache_events`,
//! `a_root_inside_an_excluded_prefix_keeps_its_events_and_siblings_are_kept`,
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

use notify::event::Flag;
use notify::{
    Event, EventHandler, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher,
    WatcherKind,
};

use crate::service::watch_scope::{
    is_architect_root, is_excluded_top_level, is_noise_path, is_os_watchable, os_watch_list,
};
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
    /// #13721: set when the root rides on another watcher's OS stream; such a
    /// watcher arms nothing of its own.
    guest: bool,
}

/// Delivers one raw event to a watcher's debouncer handler.
type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// A host's OS half and the guest list its OS callback feeds (#13721).
type Host = (Arc<Mutex<OsArm>>, Arc<Mutex<Vec<Guest>>>);

/// A root nested inside a directory another split watcher OS-watches, fed
/// from that watcher's stream (#13721). `sink` dies with the nested watcher.
struct Guest {
    root: PathBuf,
    sink: Weak<dyn Fn(Event) + Send + Sync>,
}

/// One live split watcher, as the nesting check sees it (#13721).
struct Live {
    os: Weak<Mutex<OsArm>>,
    guests: Weak<Mutex<Vec<Guest>>>,
    closed: Arc<AtomicBool>,
}

/// Every split watcher in this process that armed OS watches (#13721).
///
/// Lock order: `LIVE`, then a watcher's `os`; it is never taken while an `os`
/// or `guests` mutex is held.
static LIVE: Mutex<Vec<Live>> = Mutex::new(Vec::new());

/// What a nested watcher holds of its host (#13721): the host's OS half, kept
/// alive while the nested root needs its stream, and the nested root's sink.
struct HostLink {
    _os: Arc<Mutex<OsArm>>,
    _sink: Sink,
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
/// that were deleted; `architect` is `watch_scope::is_architect_root(root)`,
/// read once when `root` is set.
#[derive(Default)]
struct TopRemovals {
    root: Option<PathBuf>,
    removed: HashSet<PathBuf>,
    /// #13721: the raw filter drops the Architect's churn paths only when set.
    architect: bool,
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
    /// #13721: nested roots fed from this watcher's OS stream.
    guests: Arc<Mutex<Vec<Guest>>>,
    /// #13721: hands one raw event to the debouncer's handler.
    deliver: Sink,
    /// #13721: `Some` when this root rides on another watcher's stream.
    _host: Option<HostLink>,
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
        let deliver_handler = Arc::clone(&handler);
        let deliver: Sink = Arc::new(move |event: Event| {
            lock(&deliver_handler).handle_event(Ok(event));
        });
        let removals = Arc::new(Mutex::new(TopRemovals::default()));
        let os_removals = Arc::clone(&removals);
        let guests: Arc<Mutex<Vec<Guest>>> = Arc::new(Mutex::new(Vec::new()));
        let os_guests = Arc::clone(&guests);
        let closed = Arc::new(AtomicBool::new(false));
        let os_closed = Arc::clone(&closed);
        let watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                if let Ok(event) = &res {
                    // #13721: note a removed top-level directory for the poll's re-arm.
                    note_top_level_removal(&os_removals, event);
                    // #13721: nested roots get their paths before this root's filter.
                    forward_to_guests(&os_guests, event);
                }
                // #13721: kept alive for nested roots after this watcher closed.
                if os_closed.load(Ordering::SeqCst) {
                    return;
                }
                let (root, architect) = {
                    let scope = lock(&os_removals);
                    (scope.root.clone(), scope.architect)
                };
                // #13721: noise is dropped here, before the debouncer.
                let res = match res {
                    Ok(event) => match drop_noise(root.as_deref(), architect, event) {
                        Some(event) => Ok(event),
                        None => return,
                    },
                    Err(err) => Err(err),
                };
                lock(&os_handler).handle_event(res.map(tag_rescan))
            },
            config,
        )?;
        let os = Arc::new(Mutex::new(OsArm {
            watcher,
            root: None,
            armed: HashSet::new(),
            guest: false,
        }));
        let poll_os = Arc::downgrade(&os);
        let poll_closed = Arc::clone(&closed);
        let poll_removals = Arc::clone(&removals);
        let poll_guests = Arc::clone(&guests);
        let poll = PollWatcher::new(
            move |res: notify::Result<Event>| {
                on_poll_event(
                    &poll_os,
                    &poll_closed,
                    &poll_removals,
                    &poll_guests,
                    &handler,
                    res,
                )
            },
            notify::Config::default().with_poll_interval(ROOT_POLL_INTERVAL),
        )?;
        Ok(Self {
            poll,
            os,
            removals,
            closed,
            rescan,
            guests,
            deliver,
            _host: None,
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
    /// #13721: a root inside a directory another live split watcher already
    /// OS-watches arms nothing; it rides on that stream (`attach_to_host`).
    /// Test: `a_start_sends_one_rescan_with_no_file_change`,
    /// `a_file_written_before_start_is_indexed_by_the_start_rescan`,
    /// `a_new_excluded_top_level_directory_is_not_armed`,
    /// `a_root_nested_in_a_watched_directory_arms_nothing_and_still_gets_events`.
    fn watch(&mut self, root: &Path, _mode: RecursiveMode) -> notify::Result<()> {
        // A missing root fails here, as the single recursive watch did.
        let root = root
            .canonicalize()
            .map_err(|e| notify::Error::io(e).add_path(root.to_path_buf()))?;
        // Poll first: a child created after the listing below is then a
        // Create the poll reports, and the re-arm adds it.
        self.poll.watch(&root, RecursiveMode::NonRecursive)?;
        // #13721: read outside the lock; the raw filter keys the Architect paths on it.
        let architect = is_architect_root(&root);
        // #13721: before any child is armed, so a removal during the start is noted.
        {
            let mut scope = lock(&self.removals);
            scope.root = Some(root.clone());
            scope.architect = architect;
        }
        // #13721: prune the nested watch; the host's stream already covers it.
        if self.attach_to_host(&root) {
            return Ok(());
        }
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
        // #13721: a root started later inside one of these directories rides on them.
        lock(&LIVE).push(Live {
            os: Arc::downgrade(&self.os),
            guests: Arc::downgrade(&self.guests),
            closed: Arc::clone(&self.closed),
        });
        if armed_any {
            (self.rescan)();
        }
        Ok(())
    }

    /// Stop watching `root`. #13721: a nested root leaves its host's stream;
    /// roots nested in this one lose theirs (`FileWatcher` never unwatches).
    fn unwatch(&mut self, root: &Path) -> notify::Result<()> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        {
            let mut guard = lock(&self.os);
            unwatch_all(&mut guard);
            guard.root = None;
            guard.guest = false;
        }
        self._host = None;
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
        // Fields drop after this: `poll` first, then the OS half. #13721: a
        // nested root may keep the OS half alive; `closed` stops this root's
        // delivery and takes it out of the nesting check.
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl SplitRootWatcher {
    /// Ride on the OS stream of a live split watcher that already watches a
    /// directory holding `root`; report whether it did (#13721).
    ///
    /// Why: a second stream over the same tree doubles fseventsd's work for
    /// every event in it.
    /// What: finds a host whose armed directories include `root` or one of
    /// its ancestors (`find_host`), registers a [`Guest`] whose sink drops
    /// noise judged from `root` itself, marks this watcher a guest (no OS
    /// watch, no re-arm), keeps the host's OS half alive through
    /// [`HostLink`], then sends one rescan for events missed before the
    /// registration. A root with no host returns `false` and is watched as
    /// before. A host that closes later keeps streaming for its guests with
    /// its watch list fixed; a root started before its enclosing root keeps
    /// its own watches.
    /// Test: `a_root_nested_in_a_watched_directory_arms_nothing_and_still_gets_events`,
    /// `a_root_inside_an_excluded_prefix_keeps_its_events_and_siblings_are_kept`.
    fn attach_to_host(&mut self, root: &Path) -> bool {
        let Some((host_os, host_guests)) = find_host(root) else {
            return false;
        };
        let (deliver, own_root) = (Arc::clone(&self.deliver), root.to_path_buf());
        // #13721: the nested root's own Architect check, never the host's.
        let own_architect = lock(&self.removals).architect;
        let sink: Sink = Arc::new(move |event: Event| {
            if let Some(event) = drop_noise(Some(own_root.as_path()), own_architect, event) {
                deliver(tag_rescan(event));
            }
        });
        lock(&host_guests).push(Guest {
            root: root.to_path_buf(),
            sink: Arc::downgrade(&sink),
        });
        {
            let mut arm = lock(&self.os);
            arm.root = Some(root.to_path_buf());
            arm.guest = true;
        }
        self._host = Some(HostLink {
            _os: host_os,
            _sink: sink,
        });
        (self.rescan)();
        true
    }
}

/// The OS half and guest list of a live, open split watcher that has armed
/// `root` or an ancestor of it (#13721).
///
/// What: snapshots [`LIVE`] (dropping dead and closed entries) and releases
/// it before locking any watcher's `os`, so a host busy re-arming delays this
/// start only.
fn find_host(root: &Path) -> Option<Host> {
    let live: Vec<Host> = {
        let mut guard = lock(&LIVE);
        guard.retain(|l| l.os.strong_count() > 0 && !l.closed.load(Ordering::SeqCst));
        guard
            .iter()
            .filter_map(|l| Some((l.os.upgrade()?, l.guests.upgrade()?)))
            .collect()
    };
    live.into_iter().find(|(os, _)| covers(&lock(os), root))
}

/// Whether `arm`, a watcher that arms OS watches itself, watches `root` or an
/// ancestor of it (#13721).
fn covers(arm: &OsArm, root: &Path) -> bool {
    !arm.guest && arm.armed.iter().any(|dir| root.starts_with(dir))
}

/// Hand `event` to every nested root it concerns (#13721).
///
/// What: runs on the host's OS thread, before the host's own noise filter.
/// Each guest gets the event's paths under its root; a rescan event goes to
/// every guest whole. Guests whose watcher is gone are dropped from the list.
fn forward_to_guests(guests: &Mutex<Vec<Guest>>, event: &Event) {
    let mut guard = lock(guests);
    guard.retain(|g| g.sink.strong_count() > 0);
    for guest in guard.iter() {
        let Some(sink) = guest.sink.upgrade() else {
            continue;
        };
        if event.need_rescan() {
            sink(event.clone());
            continue;
        }
        let paths: Vec<PathBuf> = event
            .paths
            .iter()
            .filter(|p| p.starts_with(&guest.root))
            .cloned()
            .collect();
        if !paths.is_empty() {
            let mut nested = event.clone();
            nested.paths = paths;
            sink(nested);
        }
    }
}

/// Drop the noise paths of a raw event, judged from `root` (#13721).
///
/// What: removes every path `watch_scope::is_noise_path` names: nested skip
/// directories under every root, the Architect's churn paths only when
/// `architect`. An event left with no path is dropped whole (`None`) unless
/// it carries `Flag::Rescan`. With no root yet, the event passes unchanged.
fn drop_noise(root: Option<&Path>, architect: bool, mut event: Event) -> Option<Event> {
    let Some(root) = root else {
        return Some(event);
    };
    let before = event.paths.len();
    event.paths.retain(|p| !is_noise_path(root, architect, p));
    if before > 0 && event.paths.is_empty() && !event.need_rescan() {
        None
    } else {
        Some(event)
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
/// `notify`. A nested root (`OsArm::guest`) arms nothing; a watch-list change
/// sends the rescan to every nested root riding on this stream too.
fn on_poll_event<F: EventHandler>(
    os: &Weak<Mutex<OsArm>>,
    closed: &AtomicBool,
    removals: &Mutex<TopRemovals>,
    guests: &Mutex<Vec<Guest>>,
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
                // #13721: a nested root rides on its host and arms nothing.
                if !arm.guest {
                    changed |= sync_child(arm, path);
                }
                true
            });
        }
    }
    drop(os);
    if changed {
        // #13721: the watch-list change recreated the FSEvents stream; the
        // reconcile this triggers covers the gap and the new directory.
        send_rescan(handler);
        // #13721: the gap hit every nested root riding on this stream too.
        let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        forward_to_guests(guests, &rescan);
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
    let TopRemovals { root, removed, .. } = &mut *guard;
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
