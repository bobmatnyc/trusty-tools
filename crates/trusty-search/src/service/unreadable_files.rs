//! The files of an index that could not be read, and when to read them again
//! (#14513).
//!
//! Why: a rescan retried for as long as one file could not be read, and each
//! retry reads and hashes the whole tree. A file with no permission, or a PDF
//! that does not parse, made that endless.
//! What: [`UnreadableFiles`], one list per index, carried by
//! [`crate::service::IndexedFiles`]. It decides whether a failed read owes a
//! rescan: one that can never succeed on the same bytes owes none, and one that
//! may pass owes at most [`PASSING_RETRIES`]. It also lists the closed folders
//! that hide a stored file. It logs each once per change of state. Every
//! [`PROBE_EVERY`] a watch loop looks at the list instead of the tree (see
//! [`UnreadableFiles::probe`]), so each file is indexed once it can be read,
//! with no watcher event and in every root. In memory only; each watch start
//! clears it.
//! Test: `crate::service::watch_rescan::watch_rescan_tests::watch_rescan_14513_tests`,
//! and `mod tests` below.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::core::bounded_io::{marked, read_limit, read_slots, run_with_slot};
use crate::core::extract::{read_content_classified, ReadFailure, READ_TIMEOUT};
use crate::core::registry::{IndexId, IndexRegistry};
use crate::service::deletion_proof::{presence, Presence};
use crate::service::watch_roots::{owner, WatchedRoot};
use crate::service::watcher::WatchEvent;

/// Most rescans one file's failures that may pass can ask for in a row.
///
/// Why: with the rescan backoff (5 s doubling to 300 s) eight retries cover
/// about 15 minutes, which outlasts a busy file or a short network fault.
pub(crate) const PASSING_RETRIES: u32 = 8;

/// Failed reads closer together than this count as one.
///
/// Why: an index with many roots gets one rescan per root at its start. No
/// retry fires sooner, so each retry counts.
const COUNT_EVERY: Duration = Duration::from_secs(5);

/// How often a watch loop looks at the listed files.
///
/// Why: the longest wait between two rescan retries before #14513, so a file
/// comes back as soon as it did then.
pub(crate) const PROBE_EVERY: Duration = Duration::from_secs(300);

/// What a stat says about a file: `(ctime, ctime_nsec, inode, length)`. A
/// permission change moves the ctime; one on a parent folder changes the error.
type Stamp = Result<(i64, i64, u64, u64), ErrorKind>;

/// An event for a watch loop. A file found by a probe comes with its root,
/// which need not be the one the loop watches.
type Next = (WatchEvent, Option<WatchedRoot>);

/// One file whose last read failed, or one closed folder.
struct Entry {
    /// The file; for a folder, a stored file that it hides.
    abs: PathBuf,
    /// Set for a folder: the index root it is in.
    closed_in: Option<PathBuf>,
    /// The last failure may pass; see [`ReadFailure::Transient`].
    passing: bool,
    /// Failures of reads by a rescan or a probe that may pass.
    failures: u32,
    /// When a failure was last counted.
    counted: Option<Instant>,
    /// Alive while a read this list started is still running.
    reading: Weak<()>,
    /// What the look before the last probe's read answered.
    stamp: Option<Stamp>,
}

impl Entry {
    fn new(abs: PathBuf, closed_in: Option<PathBuf>) -> Self {
        Self {
            abs,
            closed_in,
            passing: false,
            failures: 0,
            counted: None,
            reading: Weak::new(),
            stamp: None,
        }
    }

    fn owes_retry(&self) -> bool {
        self.passing && self.failures <= PASSING_RETRIES
    }
}

/// See the module doc. Keyed by corpus path; a folder by its absolute path.
#[derive(Default)]
pub(crate) struct UnreadableFiles {
    files: Mutex<HashMap<PathBuf, Entry>>,
    /// Alive while a look's stats run, so a stalled one is not joined by more.
    looking: Mutex<Weak<()>>,
    /// Held by the one probe that runs. Each root's loop probes this list.
    probing: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn stamp(path: &Path) -> Stamp {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).map_err(|err| err.kind())?;
    Ok((meta.ctime(), meta.ctime_nsec(), meta.ino(), meta.len()))
}

#[cfg(not(unix))]
fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).map_err(|err| err.kind())?;
    let since = meta.modified().ok().and_then(|at| {
        let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
        i64::try_from(since.as_secs()).ok()
    });
    Ok((since.unwrap_or_default(), 0, 0, meta.len()))
}

/// What a look found for one entry.
enum Look {
    File(Stamp),
    FolderOpen(bool),
}

impl UnreadableFiles {
    /// Listed files and folders, for `watcher.files_unreadable`.
    pub(crate) fn count(&self) -> usize {
        lock(&self.files).len()
    }

    /// Forget everything: a watch start reads every file anew.
    pub(crate) fn clear(&self) {
        lock(&self.files).clear();
    }

    /// Read a file for a rescan or a probe. `Err` is whether its failure owes a
    /// rescan.
    ///
    /// What: when the read this list started before is still running, the file
    /// is not read again and that counts as one more failure. So a read that
    /// never returns holds one read slot, not one per retry.
    /// Test: `a_stuck_read_takes_one_slot_however_often_it_is_retried`.
    pub(crate) async fn read(
        &self,
        index_id: &IndexId,
        key: &Path,
        abs: &Path,
        cap: u64,
    ) -> Result<String, bool> {
        let stuck = lock(&self.files)
            .get(key)
            .is_some_and(|entry| entry.reading.strong_count() > 0);
        if stuck {
            let failure = ReadFailure::Transient("an earlier read has not returned".to_string());
            return Err(self.failed(index_id, key, abs, &failure, None));
        }
        let mark = Arc::new(());
        let reading = Arc::downgrade(&mark);
        match marked(mark, read_content_classified(abs, cap)).await {
            Ok(content) => {
                self.forget(key);
                Ok(content)
            }
            Err(failure) => Err(self.failed(index_id, key, abs, &failure, Some(reading))),
        }
    }

    /// Record a failed read of a rescan or a probe; answers whether it owes a
    /// rescan.
    ///
    /// What: `reading` replaces the entry's marker of a running read.
    /// Test: `an_unreadable_file_is_named_once_in_the_log`,
    /// `rescans_in_quick_succession_do_not_use_up_the_retries`.
    pub(crate) fn failed(
        &self,
        index_id: &IndexId,
        key: &Path,
        abs: &Path,
        failure: &ReadFailure,
        reading: Option<Weak<()>>,
    ) -> bool {
        self.record(index_id, key, abs, failure, |entry| {
            let now = Instant::now();
            let due = entry
                .counted
                .is_none_or(|at| now.duration_since(at) >= COUNT_EVERY);
            if entry.passing && due {
                entry.failures = entry.failures.saturating_add(1);
                entry.counted = Some(now);
            }
            if let Some(reading) = reading {
                entry.reading = reading;
            }
        })
    }

    /// Record a failed read of a live save; answers whether it owes a rescan.
    ///
    /// Why: a save uses up no retry, so many saves at once leave the file its
    /// retries. Each rescan they cause does, so they cannot repeat it for good.
    /// Test: `repeated_saves_of_a_busy_file_cause_a_bounded_number_of_rescans`.
    pub(crate) fn failed_save(
        &self,
        index_id: &IndexId,
        key: &Path,
        abs: &Path,
        failure: &ReadFailure,
    ) -> bool {
        self.record(index_id, key, abs, failure, |_| {})
    }

    /// Update or add the entry of `key`, and log a change of its state.
    fn record(
        &self,
        index_id: &IndexId,
        key: &Path,
        abs: &Path,
        failure: &ReadFailure,
        update: impl FnOnce(&mut Entry),
    ) -> bool {
        let passing = !matches!(failure, ReadFailure::Permanent(_));
        let mut files = lock(&self.files);
        let before = files.get(key).map(Entry::owes_retry);
        let entry = files
            .entry(key.to_path_buf())
            .or_insert_with(|| Entry::new(abs.to_path_buf(), None));
        entry.passing = passing;
        update(entry);
        let owes = entry.owes_retry();
        drop(files);
        if before != Some(owes) {
            let next = if owes {
                "it will be retried"
            } else {
                "no more rescans for it; it is indexed once it can be read"
            };
            let err = failure.message();
            tracing::warn!(index_id = %index_id, path = %abs.display(), err, next, "file cannot be read; the index keeps what it held for it (#14513)");
        }
        owes
    }

    /// List `folder` of index root `root`: permission on it is missing, and it
    /// hides `file`, which the index stores.
    ///
    /// Test: `a_closed_folder_ends_the_retries_and_is_picked_up_once_it_opens`.
    pub(crate) fn closed(
        &self,
        index_id: &IndexId,
        folder: PathBuf,
        root: PathBuf,
        file: PathBuf,
        reason: &str,
    ) {
        let entry = Entry::new(file, Some(root));
        let known = lock(&self.files).insert(folder.clone(), entry).is_some();
        if !known {
            tracing::warn!(index_id = %index_id, folder = %folder.display(), reason, "folder cannot be read; its stored files are kept until it opens (#14513)");
        }
    }

    /// End a rescan that found exactly the folders of `closed` closed.
    pub(crate) fn keep_closed(&self, closed: &HashSet<PathBuf>) {
        lock(&self.files).retain(|key, entry| entry.closed_in.is_none() || closed.contains(key));
    }

    /// Take a file off the list: it was read, or it is gone.
    pub(crate) fn forget(&self, key: &Path) {
        let gone = lock(&self.files).remove(key);
        if let Some(entry) = gone {
            tracing::info!(path = %entry.abs.display(), "a file that could not be read was read or is gone (#14513)");
        }
    }

    /// Find what can be read again, without a walk.
    ///
    /// What: reads each file whose failure cannot pass, when a stat differs
    /// from the last look's; a new entry has none, so a change before its first
    /// look counts too. Then reads the files whose failure may pass, the
    /// longest untried first. The first failure that may pass ends the reads: a
    /// stalled volume costs one read, and a healthy one brings all files back.
    /// One probe runs per index; a second one finds nothing. A file that was
    /// read is answered as a save under its root in the live root table, or
    /// `table` with no handle. A folder that opened is answered as one rescan.
    /// Test: `a_probe_gives_out_a_changed_file_once`,
    /// `two_probes_at_once_take_one_slot_for_a_stuck_file`,
    /// `a_probe_stops_at_the_first_changed_file_that_hangs`,
    /// `files_given_up_on_a_stalled_volume_come_back_by_themselves`,
    /// `a_file_of_a_root_without_a_watch_comes_back_after_a_chmod`.
    pub(crate) async fn probe(
        &self,
        index_id: &IndexId,
        registry: Option<&IndexRegistry>,
        table: &[WatchedRoot],
    ) -> Vec<Next> {
        // Dropped, and so released, on a return, a cancel and a panic alike.
        let Ok(_only) = self.probing.try_lock() else {
            return Vec::new();
        };
        let handle = registry.and_then(|registry| registry.get(index_id));
        let cap = handle.as_ref().map_or_else(
            || crate::service::size_caps::FileSizeCaps::default().office,
            |handle| handle.size_caps.office,
        );
        let (changed, opened) = self.look().await;
        let back = self.read_again(index_id, changed, cap).await;
        let mut found: Vec<Next> = Vec::new();
        if opened {
            found.push((WatchEvent::Rescan, None));
        }
        if back.is_empty() {
            return found;
        }
        let live = handle.map(|h| WatchedRoot::table(&h.root_path, &h.additional_roots));
        let table = live.as_deref().unwrap_or(table);
        found.extend(back.into_iter().filter_map(|abs| {
            let root = owner(table, &abs)?.clone();
            Some((WatchEvent::Modified(abs), Some(root)))
        }));
        found
    }

    /// The reads of [`Self::probe`]; answers the paths that were read.
    async fn read_again(
        &self,
        index_id: &IndexId,
        changed: Vec<(PathBuf, PathBuf, Stamp)>,
        cap: u64,
    ) -> Vec<PathBuf> {
        let mut back = Vec::new();
        for (key, abs, stamp) in changed {
            // Only now: a file left for the next probe still counts as changed.
            if let Some(entry) = lock(&self.files).get_mut(&key) {
                entry.stamp = Some(stamp);
            }
            if self.read(index_id, &key, &abs, cap).await.is_ok() {
                back.push(abs);
            } else if self.may_pass(&key) {
                return back;
            }
        }
        let mut tried = HashSet::new();
        while let Some((key, abs)) = self.longest_untried(&tried) {
            if self.read(index_id, &key, &abs, cap).await.is_err() {
                break;
            }
            tried.insert(key);
            back.push(abs);
        }
        back
    }

    /// Whether the last failure of `key` may pass.
    fn may_pass(&self, key: &Path) -> bool {
        lock(&self.files)
            .get(key)
            .is_some_and(|entry| entry.passing)
    }

    /// The file whose failure may pass that was tried the longest ago, but for
    /// those of `tried` and those whose read still runs.
    fn longest_untried(&self, tried: &HashSet<PathBuf>) -> Option<(PathBuf, PathBuf)> {
        lock(&self.files)
            .iter()
            .filter(|(key, entry)| entry.passing && !tried.contains(*key))
            .filter(|(_, entry)| entry.reading.strong_count() == 0)
            .min_by_key(|(_, entry)| entry.counted)
            .map(|(key, entry)| (key.clone(), entry.abs.clone()))
    }

    /// Stat the files whose failure cannot pass, and the closed folders.
    ///
    /// What: `(key, path, stamp)` of each file that changed, and whether a folder
    /// opened. Takes a file that is gone, and an open folder, off the list. All
    /// stats share one read slot and one limit; a look whose predecessor still
    /// runs finds nothing.
    async fn look(&self) -> (Vec<(PathBuf, PathBuf, Stamp)>, bool) {
        let nothing = (Vec::new(), false);
        let entries: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = lock(&self.files)
            .iter()
            .filter(|(_, entry)| !entry.passing)
            .map(|(key, entry)| (key.clone(), entry.abs.clone(), entry.closed_in.clone()))
            .collect();
        if entries.is_empty() {
            return nothing;
        }
        let mark = Arc::new(());
        {
            let mut looking = lock(&self.looking);
            if looking.strong_count() > 0 {
                return nothing;
            }
            *looking = Arc::downgrade(&mark);
        }
        let look_all = move || {
            let look = |(key, abs, closed_in): (PathBuf, PathBuf, Option<PathBuf>)| {
                let look = match closed_in {
                    None => Look::File(stamp(&abs)),
                    Some(root) => {
                        let closed = matches!(presence(&root, &abs), Presence::Denied { .. });
                        Look::FolderOpen(!closed)
                    }
                };
                (key, look)
            };
            entries.into_iter().map(look).collect::<Vec<_>>()
        };
        let limit = read_limit(READ_TIMEOUT);
        let Ok(looks) = marked(mark, run_with_slot(&read_slots(), look_all, limit)).await else {
            return nothing;
        };
        let (mut changed, mut opened) = nothing;
        let mut files = lock(&self.files);
        for (key, look) in looks {
            match look {
                Look::File(Err(ErrorKind::NotFound)) => {
                    files.remove(&key);
                }
                Look::File(now) => {
                    let Some(entry) = files.get(&key) else {
                        continue;
                    };
                    if entry.stamp != Some(now) {
                        let abs = entry.abs.clone();
                        changed.push((key, abs, now));
                    }
                }
                Look::FolderOpen(open) => {
                    if open && files.remove(&key).is_some() {
                        opened = true;
                    }
                }
            }
        }
        (changed, opened)
    }
}

/// One watch loop's event source: its watcher's channel, and every
/// [`PROBE_EVERY`] what [`UnreadableFiles::probe`] finds.
pub(crate) struct ProbeClock {
    list: Arc<UnreadableFiles>,
    index_id: IndexId,
    registry: Option<IndexRegistry>,
    table: Vec<WatchedRoot>,
    due: Instant,
    /// The probe that runs now. A task, so a stalled read delays no event.
    running: Option<JoinHandle<Vec<Next>>>,
    ready: Vec<Next>,
}

/// The result of the running probe; never returns with none.
async fn ended(running: &mut Option<JoinHandle<Vec<Next>>>) -> Vec<Next> {
    match running {
        Some(task) => task.await.unwrap_or_default(),
        None => std::future::pending().await,
    }
}

impl ProbeClock {
    pub(crate) fn new(
        list: &Arc<UnreadableFiles>,
        index_id: &IndexId,
        registry: Option<&IndexRegistry>,
        table: &[WatchedRoot],
    ) -> Self {
        Self {
            list: Arc::clone(list),
            index_id: index_id.clone(),
            registry: registry.cloned(),
            table: table.to_vec(),
            due: Instant::now() + PROBE_EVERY,
            running: None,
            ready: Vec::new(),
        }
    }

    /// The loop's next event; `None` when the channel has closed.
    ///
    /// Why: chmod of a file directly in a root sends no event on macOS, where
    /// that level is polled by mtime; chmod of a parent folder names only the
    /// folder, on every host.
    /// Test: `a_chmod_without_an_event_is_found_by_the_probe`.
    pub(crate) async fn next_event(
        &mut self,
        rx: &mut UnboundedReceiver<WatchEvent>,
    ) -> Option<Next> {
        loop {
            if let Some(next) = self.ready.pop() {
                return Some(next);
            }
            let idle = self.running.is_none();
            tokio::select! {
                event = rx.recv() => return event.map(|event| (event, None)),
                found = ended(&mut self.running) => {
                    self.running = None;
                    self.ready = found;
                    self.due = Instant::now() + PROBE_EVERY;
                }
                () = tokio::time::sleep_until(self.due), if idle => {
                    let (list, id) = (Arc::clone(&self.list), self.index_id.clone());
                    let (registry, table) = (self.registry.clone(), self.table.clone());
                    self.running = Some(tokio::spawn(async move {
                        list.probe(&id, registry.as_ref(), &table).await
                    }));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a probe must cost one read per change, not one per look.
    /// What: a file that still cannot be read is not given out. One that can is
    /// given out once, with its root; one that is gone leaves the list.
    /// Test: this test.
    #[tokio::test]
    async fn a_probe_gives_out_a_changed_file_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
        let (id, watched) = (IndexId::new("u14513"), WatchedRoot::new(&root, None));
        let table = std::slice::from_ref(&watched);
        let list = UnreadableFiles::default();
        let failure = ReadFailure::Permanent("not UTF-8".to_string());
        for name in ["bad.rs", "gone.rs"] {
            std::fs::write(root.join(name), [0xF0, 0xFF]).expect("write");
            list.failed(&id, Path::new(name), &root.join(name), &failure, None);
        }
        let found = list.probe(&id, None, table).await;
        assert!(found.is_empty(), "both unreadable: {found:?}");
        assert_eq!(list.count(), 2);
        let (again, _) = list.look().await;
        assert!(again.is_empty(), "nothing changed since: {again:?}");

        std::fs::write(root.join("bad.rs"), "fn a() {}").expect("write");
        std::fs::remove_file(root.join("gone.rs")).expect("remove");
        let found = list.probe(&id, None, table).await;
        let want = WatchEvent::Modified(root.join("bad.rs"));
        assert_eq!(found, [(want, Some(watched.clone()))]);
        assert_eq!(list.count(), 0, "one was read, one is gone");
        let found = list.probe(&id, None, table).await;
        assert!(found.is_empty(), "given out twice: {found:?}");
    }

    /// Why: a permission change can come with no watcher event at all.
    /// What: the loop's own wait, on a paused clock and an idle channel; the
    /// change comes before the first look. Skipped for a user who bypasses
    /// permissions (root).
    /// Test: this test.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_chmod_without_an_event_is_found_by_the_probe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
        let sub = root.join("sub");
        std::fs::create_dir(&sub).expect("mkdir");
        let (id, watched) = (IndexId::new("c14513"), WatchedRoot::new(&root, None));
        let set = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        // The file's own mode, then that of its folder.
        for (name, closed) in [("a.rs", "a.rs"), ("sub/b.rs", "sub")] {
            let (file, closed) = (root.join(name), root.join(closed));
            std::fs::write(&file, "fn a() {}\n").expect("write");
            let mode = if closed.is_dir() { 0o755 } else { 0o644 };
            set(&closed, 0o000);
            if std::fs::read(&file).is_ok() {
                eprintln!("skipped: this user bypasses file permissions");
                return;
            }
            let list = Arc::new(UnreadableFiles::default());
            let read = list.read(&id, Path::new(name), &file, 1024).await;
            assert_eq!(read, Err(false), "{name}: no retry is owed");

            set(&closed, mode);
            let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut clock = ProbeClock::new(&list, &id, None, std::slice::from_ref(&watched));
            let next = tokio::time::timeout(PROBE_EVERY * 2, clock.next_event(&mut rx)).await;
            let want = (WatchEvent::Modified(file), Some(watched.clone()));
            assert_eq!(next, Ok(Some(want)), "{name}");
        }
    }
}
