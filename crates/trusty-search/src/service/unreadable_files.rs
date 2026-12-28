//! The files of an index that could not be read, and when to read them again
//! (#14513).
//!
//! Why: a rescan retried for as long as one file could not be read, and each
//! retry reads and hashes the whole tree. A file with no permission, or a PDF
//! that does not parse, made that endless.
//! What: [`UnreadableFiles`], one list per index, carried by
//! [`crate::service::IndexedFiles`]. It decides whether a failed read owes a
//! rescan: one that can never succeed on the same bytes owes none, and one that
//! may pass owes at most [`PASSING_RETRIES`]. It logs a file once per change of
//! that state. Every [`PROBE_EVERY`] a watch loop stats the files of the first
//! kind and handles a changed one as a save, so a change no watcher event
//! reports is found without a walk. In memory only; each watch start clears it.
//! Test: `crate::service::watch_rescan::watch_rescan_tests::watch_rescan_14513_tests`,
//! and `mod tests` below.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;

use crate::core::bounded_io::{marked, read_limit, read_slots, run_with_slot};
use crate::core::extract::{read_content_classified, ReadFailure, READ_TIMEOUT};
use crate::core::registry::IndexId;
use crate::service::watch_roots::WatchedRoot;
use crate::service::watcher::WatchEvent;

/// Most rescans one file's failures that may pass can ask for in a row.
///
/// Why: with the rescan backoff (5 s doubling to 300 s) eight retries cover
/// about 15 minutes, which outlasts a busy file or a short network fault.
pub(crate) const PASSING_RETRIES: u32 = 8;

/// How often a watch loop looks for a change no event reported.
///
/// Why: the longest wait between two rescan retries before #14513, so such a
/// change is found as soon as it was then.
pub(crate) const PROBE_EVERY: Duration = Duration::from_secs(300);

/// What a stat says about a file: `(ctime, ctime_nsec, inode, length)`. A
/// permission change moves the ctime; one on a parent folder changes the error.
type Stamp = Result<(i64, i64, u64, u64), ErrorKind>;

/// One file whose last read failed.
struct Entry {
    abs: PathBuf,
    /// The last failure may pass; see [`ReadFailure::Transient`].
    passing: bool,
    /// Failures that may pass, in a row.
    failures: u32,
    /// Alive while a read this list started is still running.
    reading: Weak<()>,
    /// The last probe's answer.
    stamp: Option<Stamp>,
    /// A probe saw another stamp, and no watch loop has taken it yet.
    changed: bool,
}

impl Entry {
    fn owes_retry(&self) -> bool {
        self.passing && self.failures <= PASSING_RETRIES
    }
}

/// See the module doc. Keyed by corpus path.
#[derive(Default)]
pub(crate) struct UnreadableFiles {
    files: Mutex<HashMap<PathBuf, Entry>>,
    /// Alive while a probe's stats run, so a stalled one is not joined by more.
    probe: Mutex<Weak<()>>,
}

/// When a watch loop probes next, and the changed files it still has to handle.
pub(crate) struct ProbeClock {
    due: Instant,
    changed: Vec<PathBuf>,
}

impl ProbeClock {
    pub(crate) fn new() -> Self {
        Self {
            due: Instant::now() + PROBE_EVERY,
            changed: Vec::new(),
        }
    }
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

impl UnreadableFiles {
    /// Files whose last read failed, for `watcher.files_unreadable`.
    pub(crate) fn count(&self) -> usize {
        lock(&self.files).len()
    }

    /// Forget everything: a watch start reads every file anew.
    pub(crate) fn clear(&self) {
        lock(&self.files).clear();
    }

    /// Read a file for a rescan. `Err` is whether its failure owes a retry.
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

    /// Record one failed read; answers whether it owes a retry.
    ///
    /// What: `reading` replaces the entry's marker of a running read.
    /// Test: `an_unreadable_file_is_named_once_in_the_log`.
    pub(crate) fn failed(
        &self,
        index_id: &IndexId,
        key: &Path,
        abs: &Path,
        failure: &ReadFailure,
        reading: Option<Weak<()>>,
    ) -> bool {
        let (passing, err) = match failure {
            ReadFailure::Transient(err) => (true, err),
            ReadFailure::Permanent(err) => (false, err),
        };
        let mut files = lock(&self.files);
        let before = files.get(key).map(Entry::owes_retry);
        let entry = files.entry(key.to_path_buf()).or_insert_with(|| Entry {
            abs: abs.to_path_buf(),
            passing,
            failures: 0,
            reading: Weak::new(),
            stamp: None,
            changed: false,
        });
        entry.passing = passing;
        entry.failures = entry.failures.saturating_add(u32::from(passing));
        if let Some(reading) = reading {
            entry.reading = reading;
        }
        let owes = entry.owes_retry();
        drop(files);
        if before != Some(owes) {
            let next = match (owes, passing) {
                (true, _) => "it will be retried",
                (false, true) => {
                    "no more retries; it is read again by the next rescan, save or watch start"
                }
                (false, false) => "no retry; it is read again when it changes",
            };
            tracing::warn!(index_id = %index_id, path = %abs.display(), %err, next, "file cannot be read; the index keeps what it held for it (#14513)");
        }
        owes
    }

    /// Take a file off the list: it was read, or it is gone.
    pub(crate) fn forget(&self, key: &Path) {
        let gone = lock(&self.files).remove(key);
        if let Some(entry) = gone {
            tracing::info!(path = %entry.abs.display(), "a file that could not be read was read or is gone (#14513)");
        }
    }

    /// End a rescan in which exactly the files of `failed` could not be read.
    ///
    /// What: drops the files that pass did not list, then probes, so the next
    /// probe has a stamp to compare with.
    pub(crate) async fn finish_pass(&self, failed: &HashSet<PathBuf>) {
        lock(&self.files).retain(|key, _| failed.contains(key));
        self.probe().await;
    }

    /// Stat the files that owe no retry until they change, and mark those that
    /// did. A file that is gone leaves the list.
    ///
    /// What: all stats share one read slot and one limit. A probe whose
    /// predecessor still runs does nothing.
    async fn probe(&self) {
        let paths: Vec<(PathBuf, PathBuf)> = lock(&self.files)
            .iter()
            .filter(|(_, entry)| !entry.passing)
            .map(|(key, entry)| (key.clone(), entry.abs.clone()))
            .collect();
        if paths.is_empty() {
            return;
        }
        let mark = Arc::new(());
        {
            let mut running = lock(&self.probe);
            if running.strong_count() > 0 {
                return;
            }
            *running = Arc::downgrade(&mark);
        }
        let stat_all = move || {
            paths
                .into_iter()
                .map(|(key, abs)| (key, stamp(&abs)))
                .collect::<Vec<_>>()
        };
        let limit = read_limit(READ_TIMEOUT);
        let Ok(stamps) = marked(mark, run_with_slot(&read_slots(), stat_all, limit)).await else {
            return;
        };
        let mut files = lock(&self.files);
        for (key, now) in stamps {
            if now == Err(ErrorKind::NotFound) {
                files.remove(&key);
            } else if let Some(entry) = files.get_mut(&key) {
                entry.changed |= entry.stamp.is_some_and(|before| before != now);
                entry.stamp = Some(now);
            }
        }
    }

    /// The changed files that `root`'s watch loop handles, each given out once.
    fn take_changed(&self, root: &WatchedRoot) -> Vec<PathBuf> {
        let mut files = lock(&self.files);
        files
            .iter_mut()
            .filter(|(_, entry)| entry.changed)
            .filter(|(key, entry)| Path::new(&root.corpus_path(&entry.abs)) == key.as_path())
            .map(|(_, entry)| {
                entry.changed = false;
                entry.abs.clone()
            })
            .collect()
    }

    /// The watch loop's next event: a file a probe found changed, else what the
    /// watcher sends. `None` when the channel has closed.
    ///
    /// Why: chmod of a file directly in a root sends no event on macOS, where
    /// that level is polled by mtime; chmod of a parent folder names only the
    /// folder, on every host.
    /// Test: `a_chmod_without_an_event_is_found_by_the_probe`.
    pub(crate) async fn next_event(
        &self,
        rx: &mut UnboundedReceiver<WatchEvent>,
        root: &WatchedRoot,
        clock: &mut ProbeClock,
    ) -> Option<WatchEvent> {
        loop {
            if let Some(path) = clock.changed.pop() {
                return Some(WatchEvent::Modified(path));
            }
            if let Ok(event) = tokio::time::timeout_at(clock.due, rx.recv()).await {
                return event;
            }
            self.probe().await;
            clock.changed = self.take_changed(root);
            clock.due = Instant::now() + PROBE_EVERY;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: each probe of a file that changes but stays unreadable must cost
    /// one read, and a file that did not change none.
    /// What: also a file that is gone leaves the list, and a timed-out file is
    /// not probed.
    /// Test: this test.
    #[tokio::test]
    async fn a_probe_gives_out_a_changed_file_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
        let (id, watched) = (IndexId::new("u14513"), WatchedRoot::new(&root, None));
        let list = UnreadableFiles::default();
        let permanent = ReadFailure::Permanent("bad".to_string());
        let passing = ReadFailure::Transient("slow".to_string());
        for (name, failure) in [
            ("bad.rs", &permanent),
            ("gone.rs", &permanent),
            ("slow.rs", &passing),
        ] {
            std::fs::write(root.join(name), "x").expect("write");
            list.failed(&id, Path::new(name), &root.join(name), failure, None);
        }
        list.probe().await;
        assert!(list.take_changed(&watched).is_empty(), "nothing changed");

        std::fs::write(root.join("bad.rs"), "longer").expect("write");
        std::fs::write(root.join("slow.rs"), "longer").expect("write");
        std::fs::remove_file(root.join("gone.rs")).expect("remove");
        list.probe().await;
        assert_eq!(list.take_changed(&watched), [root.join("bad.rs")]);
        assert_eq!(list.count(), 2, "the deleted file leaves the list");
        list.probe().await;
        assert!(list.take_changed(&watched).is_empty(), "given out twice");
    }

    /// Why: a permission change can come with no watcher event at all.
    /// What: the loop's own wait, on a paused clock and an idle channel. Skipped
    /// for a user who bypasses permissions (root).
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
            let list = UnreadableFiles::default();
            let key = Path::new(name);
            let read = list.read(&id, key, &file, 1024).await;
            assert_eq!(read, Err(false), "{name}: no retry is owed");
            list.finish_pass(&HashSet::from([key.to_path_buf()])).await;

            set(&closed, mode);
            let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut clock = ProbeClock::new();
            let event = list.next_event(&mut rx, &watched, &mut clock);
            let event = tokio::time::timeout(PROBE_EVERY * 2, event).await;
            assert_eq!(event, Ok(Some(WatchEvent::Modified(file))), "{name}");
        }
    }
}
