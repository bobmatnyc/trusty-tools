//! Size and age cap tests for the action-event spool (#10517).
//!
//! Why: with the bus down at start each restart added a spool file, and the
//! spool had no bound. Owner ruling D39 keeps 64 MB or 14 days.
//! What: files carry a backdated name and mtime, so no test waits; the
//! size test uses sparse files, so 64 MB costs no real writes.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use trusty_common::control_bus::EventId;

use super::spool::{self, Limits, Pruned};
use super::spool_tests::{SPOOL_FDS, fresh_events};

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A spool file name written `ago` before `now`, as `persist` names it.
fn name_at(now: SystemTime, ago: Duration, seq: usize) -> String {
    let nanos = (now - ago)
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_nanos();
    format!("{nanos:024}-1-{seq}.ndjson")
}

/// A spool file of `bytes` bytes written `ago` before `now`; sparse.
fn saved(dir: &Path, now: SystemTime, ago: Duration, seq: usize, bytes: u64) -> PathBuf {
    let path = dir.join(name_at(now, ago, seq));
    let file = std::fs::File::create(&path).expect("create");
    file.set_len(bytes).expect("size");
    backdate(&path, now, ago);
    path
}

/// Set `path`'s mtime to `ago` before `now`: the age a prune reads.
fn backdate(path: &Path, now: SystemTime, ago: Duration) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(now - ago)
        .expect("mtime");
}

/// A shared buffer `tracing_subscriber::fmt` writes the log into.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` with the log captured; returns its result and the log text.
fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(capture.0.lock().expect("capture lock").clone()).expect("utf-8");
    (out, text)
}

/// Total bytes of the complete spool files left in `dir`.
fn total(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .expect("list")
        .filter_map(|e| e.ok()?.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Ten 7.5 MB files are 75 MB: the two oldest go, leaving 60 MB, and the
/// eight newest stay.
#[test]
fn a_spool_over_64_mb_drops_its_oldest_files_and_keeps_the_newest_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let now = SystemTime::now();
    // Oldest first: file 0 was written ten hours ago, file 9 one hour ago.
    let files: Vec<PathBuf> = (0..10)
        .map(|i| saved(dir.path(), now, HOUR * (10 - i as u32), i, 7_500_000))
        .collect();

    let pruned = spool::prune_at(dir.path(), now);

    assert_eq!(
        pruned,
        Pruned {
            files: 2,
            bytes: 15_000_000,
            failed: 0
        }
    );
    assert!(total(dir.path()) <= spool::MAX_SPOOL_BYTES);
    assert!(
        !files[0].exists() && !files[1].exists(),
        "the oldest stayed"
    );
    assert!(
        files[2..].iter().all(|f| f.exists()),
        "newer data went to make room"
    );
}

/// A file past 14 days goes at the next take even though the spool is far
/// under 64 MB; the recent file still replays.
#[test]
fn a_spool_file_older_than_14_days_is_pruned_not_replayed_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let scratch = dir.path().join("scratch");
    let spool_dir = dir.path().join("spool");
    std::fs::create_dir_all(&spool_dir).expect("dir");
    let now = SystemTime::now();
    let events = fresh_events(4);
    let (old, recent) = events.split_at(2);
    let place = |batch, ago, seq| {
        spool::persist(&scratch, batch).expect("persist");
        let written = std::fs::read_dir(&scratch)
            .expect("list")
            .find_map(|e| Some(e.ok()?.path()))
            .expect("a file");
        let path = spool_dir.join(name_at(now, ago, seq));
        std::fs::rename(&written, &path).expect("rename");
        path
    };
    let old_file = place(old, DAY * 15, 0);
    let recent_file = place(recent, HOUR, 1);
    // #10748: a sibling's forked child may still hold persist's lock.
    crate::test_support::relink_spool_files(&spool_dir);
    backdate(&old_file, now, DAY * 15);
    backdate(&recent_file, now, HOUR);

    let replay = spool::take_all_at(&spool_dir, now).expect("take");
    assert_eq!(replay.held, 0, "{replay:?}");

    let ids: Vec<EventId> = replay.events.iter().map(|e| e.id).collect();
    let want: Vec<EventId> = recent.iter().map(|e| e.id).collect();
    assert_eq!(ids, want, "a 15-day-old file replayed");
    assert!(!old_file.exists(), "the 15-day-old file stayed");
    assert!(
        recent_file.exists(),
        "the recent file is claimed, not deleted"
    );
}

/// One prune drops a file for age and one for size: one line names the count,
/// the bytes, `both`, and the oldest and newest file. A second prune, with
/// nothing over a cap, logs nothing.
#[test]
fn a_prune_logs_one_line_naming_what_it_dropped_and_a_noop_logs_nothing_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let now = SystemTime::now();
    let aged = saved(dir.path(), now, DAY * 15, 0, 10);
    let older = saved(dir.path(), now, HOUR * 3, 1, 80);
    let newest = saved(dir.path(), now, HOUR * 2, 2, 80);
    let limits = Limits {
        bytes: 100,
        age: spool::MAX_SPOOL_AGE,
    };
    let remove = |p: &Path| std::fs::remove_file(p);

    let (pruned, log) = logged(|| spool::prune_with(dir.path(), now, limits, remove));

    assert_eq!((pruned.files, pruned.bytes), (2, 90), "{pruned:?}");
    assert!(newest.exists(), "the newest file went");
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("spool cap")).collect();
    assert_eq!(lines.len(), 1, "one line per prune: {log}");
    let line = lines[0];
    let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).map(str::to_owned);
    for want in [
        "files=2".to_owned(),
        "bytes=90".to_owned(),
        "reason=\"both\"".to_owned(),
        format!("oldest={}", name(&aged).expect("name")),
        format!("newest={}", name(&older).expect("name")),
    ] {
        assert!(line.contains(&want), "{want} missing from: {line}");
    }

    let (again, quiet) = logged(|| spool::prune_with(dir.path(), now, limits, remove));
    assert_eq!(again, Pruned::default());
    assert!(
        quiet.is_empty(),
        "a prune that deleted nothing logged: {quiet}"
    );
}

/// #10517: a delete that fails is logged and the file kept; the prune still
/// deletes the rest, and reports only the files it removed.
#[test]
fn a_file_that_cannot_be_deleted_is_logged_kept_and_the_prune_carries_on_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let now = SystemTime::now();
    let first = saved(dir.path(), now, DAY * 20, 0, 10);
    let stuck = saved(dir.path(), now, DAY * 19, 1, 20);
    let last = saved(dir.path(), now, DAY * 18, 2, 30);
    let remove = |p: &Path| {
        if p == stuck {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            std::fs::remove_file(p)
        }
    };

    let (pruned, log) = logged(|| spool::prune_with(dir.path(), now, Limits::DEFAULT, remove));

    assert_eq!(
        pruned,
        Pruned {
            files: 2,
            bytes: 40,
            failed: 1
        }
    );
    assert!(!first.exists() && !last.exists(), "the prune stopped early");
    assert!(stuck.exists());
    assert!(
        log.contains("not removed; kept"),
        "the failure was not logged: {log}"
    );
    let dropped = log
        .lines()
        .find(|l| l.contains("spool cap"))
        .expect("a drop line");
    assert!(
        dropped.contains("files=2") && dropped.contains("bytes=40"),
        "{dropped}"
    );
}

/// #10517: an older file a live taker holds keeps its bytes in the total, and
/// the size pass stops there: no newer file goes to make room for it, and the
/// prune logs that the spool is still over the cap.
#[test]
fn the_size_pass_stops_at_a_held_file_and_deletes_nothing_newer_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let now = SystemTime::now();
    let held = saved(dir.path(), now, HOUR * 3, 0, 10);
    let newer = saved(dir.path(), now, HOUR * 2, 1, 60);
    let newest = saved(dir.path(), now, HOUR, 2, 60);
    let taker = std::fs::File::open(&held).expect("open");
    taker.lock().expect("lock");
    let limits = Limits {
        bytes: 100,
        age: spool::MAX_SPOOL_AGE,
    };
    let remove = |p: &Path| std::fs::remove_file(p);

    let (pruned, log) = logged(|| spool::prune_with(dir.path(), now, limits, remove));

    assert_eq!(pruned, Pruned::default());
    assert!(
        held.exists() && newer.exists() && newest.exists(),
        "a newer file went"
    );
    assert!(
        log.contains("still over the cap"),
        "the stop was not logged: {log}"
    );
    assert!(
        log.contains("bytes=130"),
        "the held file left the total: {log}"
    );
    drop(taker);
}

/// #10517: a file another taker deleted first is already gone: not a
/// failure, no warn, not counted as dropped.
#[test]
fn a_file_already_gone_at_remove_is_not_a_failure_10517() {
    let _fds = SPOOL_FDS.blocking_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let now = SystemTime::now();
    let gone = saved(dir.path(), now, DAY * 20, 0, 10);
    let aged = saved(dir.path(), now, DAY * 19, 1, 20);
    let remove = |p: &Path| {
        if p == gone {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        } else {
            std::fs::remove_file(p)
        }
    };

    let (pruned, log) = logged(|| spool::prune_with(dir.path(), now, Limits::DEFAULT, remove));

    assert_eq!(
        pruned,
        Pruned {
            files: 1,
            bytes: 20,
            failed: 0
        }
    );
    assert!(!aged.exists());
    assert!(!log.contains("not removed"), "a gone file warned: {log}");
}
