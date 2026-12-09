//! On-disk spool for action events the bus did not take at shutdown (#10412).
//!
//! Why: the push buffer lives in memory, so a daemon stopping while
//! trusty-events is down lost every buffered event (4096 on the 2026-10-29
//! restart). A drain alone cannot help when the bus is absent.
//! What: [`persist`] writes one complete NDJSON file per stop (a locked temp
//! file, then a rename). [`take_all`] takes each file under an exclusive
//! file lock and reads it; the file stays on disk, still locked, as a
//! [`Claim`]. #10467: [`retire`] deletes it only once its events reached the
//! bus or were spooled again, so a taker killed in between loses nothing.
//! A lock is the kernel's, released when its holder exits or dies, so
//! liveness needs no pid and pid reuse cannot fool it: a locked file has a
//! live taker and is left alone; an unlocked one, including one a dead taker
//! read but never retired, is replayed. A temp file is swept once it is past
//! [`TMP_GRACE`] and unlocked. #10517: each take first runs [`prune_at`],
//! which caps the spool at [`MAX_SPOOL_BYTES`] or [`MAX_SPOOL_AGE`].
//! Test: `spool_tests.rs`, `spool_prune_tests.rs`.

use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use trusty_common::control_bus::HarnessEvent;

/// The spool's directory name under the daemon's data dir.
pub const SPOOL_DIR_NAME: &str = "action-events-spool";

/// How old an unlocked temp file must be before [`take_all`] removes it.
/// The lock already marks a live writer; the age covers the instant between
/// its create and its lock.
pub const TMP_GRACE: Duration = Duration::from_secs(60);

/// Suffix of a complete spool file.
const SPOOL_SUFFIX: &str = ".ndjson";

/// Suffix of a spool file still being written.
const TMP_SUFFIX: &str = ".tmp";

/// Bytes of complete spool files kept after a prune: 64 MB (#10517, D39).
pub const MAX_SPOOL_BYTES: u64 = 64_000_000;

/// Age past which a complete spool file is pruned: 14 days (#10517, D39).
pub const MAX_SPOOL_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Tells apart two files one process writes in the same nanosecond.
static FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The spool directory under `data_dir`.
pub fn spool_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SPOOL_DIR_NAME)
}

/// What [`take_all`] read back.
#[derive(Debug, Default)]
pub struct Replay {
    /// Events in file order, files oldest first.
    pub events: Vec<HarnessEvent>,
    /// Lines that did not parse (a torn tail), counted, never replayed.
    pub skipped: usize,
    /// Files that could not be taken or read; logged, left on disk.
    pub failed_files: usize,
    /// Files another live process holds; left for it.
    pub held: usize,
    /// Abandoned temp files removed.
    pub swept_tmp: usize,
    /// The taken files, oldest first, each still locked (#10467).
    pub claims: Vec<Claim>,
    /// Complete files left untaken because the [`Budget`] was full (#10467);
    /// #10517: a later take, mid-run or at a start, takes them.
    pub deferred: usize,
}

/// How much one take may claim: the replaying buffer's frame and byte room.
///
/// Why: #10467: a replay larger than the buffer evicts its own oldest events
/// at once, and a claimed file must never lose events that way.
/// What: [`take_within`] stops claiming at the first file that would pass
/// either limit, except the first file, which is always taken. A spool line
/// is the exact frame the buffer counts (JSON plus a newline).
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// Events the buffer holds.
    pub events: usize,
    /// Serialized bytes the buffer holds.
    pub bytes: u64,
}

impl Budget {
    /// No limit: every complete file is taken.
    pub const UNLIMITED: Self = Self {
        events: usize::MAX,
        bytes: u64::MAX,
    };
}

/// What a take has claimed so far, against its [`Budget`].
#[derive(Default)]
struct Used {
    events: usize,
    bytes: u64,
    full: bool,
}

/// A taken spool file: still on disk, locked until [`retire`]d or dropped.
///
/// Why: #10467: deleting a file at take lost its events when the taker died
/// before delivering them.
/// What: holds the open, locked file. Dropping a claim releases the lock and
/// leaves the file for the next taker; only [`retire`] deletes it.
#[derive(Debug)]
pub struct Claim {
    path: PathBuf,
    file: File,
    events: usize,
}

impl Claim {
    /// How many events this file replayed (torn lines excluded).
    pub fn events(&self) -> usize {
        self.events
    }
}

/// Delete a claimed file whose events were delivered or spooled again.
///
/// Why: #10467: the delete is the last step, never the first.
/// What: removes the file; if that fails, empties it under the lock, so no
/// later start replays it twice. The lock goes when the claim drops.
/// Test: `a_failed_bus_flush_keeps_the_replayed_file_and_a_delivery_removes_it_10467`.
///
/// # Errors
///
/// The remove error, when the file could be neither removed nor emptied;
/// its events may then replay again.
pub fn retire(claim: Claim) -> std::io::Result<()> {
    let Err(e) = std::fs::remove_file(&claim.path) else {
        return Ok(());
    };
    claim.file.set_len(0).map_err(|_| e)?;
    tracing::warn!(file = %claim.path.display(), "action events: delivered spool file not removed; emptied");
    Ok(())
}

/// Write `events` to a new file in `dir`; returns how many were written.
///
/// What: no file for an empty slice. The directory is created owner-only.
/// The file is written under a hidden temp name, locked for the whole
/// write, then renamed, so [`take_all`] never sees half of it. #10412: no
/// fsync; the spool must outlive a process stop, which the page cache
/// does, and an fsync under load overran the 200 ms signal budget.
///
/// # Errors
///
/// Any I/O or serialization error; the temp file is removed best-effort.
pub fn persist(dir: &Path, events: &[HarnessEvent]) -> std::io::Result<usize> {
    if events.is_empty() {
        return Ok(0);
    }
    create_private_dir(dir)?;
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("{nanos:024}-{}-{seq}{SPOOL_SUFFIX}", std::process::id());
    let tmp = dir.join(format!(".{name}{TMP_SUFFIX}"));
    let written = write_file(&tmp, &dir.join(&name), events);
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| events.len())
}

/// `dir` and its missing parents, mode 0700 on unix.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// [`persist`]'s body: an owner-only `tmp`, locked, written, renamed to
/// `done`; the lock goes when the file closes after the rename.
fn write_file(tmp: &Path, done: &Path, events: &[HarnessEvent]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(tmp)?;
    lock_now(&file)?;
    let mut out = std::io::BufWriter::new(&file);
    for event in events {
        serde_json::to_writer(&mut out, event)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    drop(out);
    std::fs::rename(tmp, done)
}

/// Take `file`'s exclusive lock without waiting; held elsewhere is an error.
fn lock_now(file: &File) -> std::io::Result<()> {
    file.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => std::io::Error::from(std::io::ErrorKind::WouldBlock),
        TryLockError::Error(e) => e,
    })
}

/// [`take_all_at`] at the current time.
///
/// # Errors
///
/// When `dir` exists but cannot be listed.
pub fn take_all(dir: &Path) -> std::io::Result<Replay> {
    take_all_at(dir, SystemTime::now())
}

/// [`take_at`] at the current time, claiming no more than `budget`.
///
/// Test: `a_replay_larger_than_the_buffer_loses_no_event_at_stop_10467`.
///
/// # Errors
///
/// When `dir` exists but cannot be listed.
pub fn take_within(dir: &Path, budget: Budget) -> std::io::Result<Replay> {
    take_at(dir, SystemTime::now(), budget)
}

/// [`take_at`] with no budget.
///
/// # Errors
///
/// When `dir` exists but cannot be listed.
pub fn take_all_at(dir: &Path, now: SystemTime) -> std::io::Result<Replay> {
    take_at(dir, now, Budget::UNLIMITED)
}

/// Sweep abandoned temp files, then take every complete spool file in `dir`.
///
/// What: a missing `dir` is an empty replay. Files go oldest first (names
/// start with a zero-padded timestamp). A file locked by a live process is
/// counted in [`Replay::held`] and left. #10467: a taken file stays on disk,
/// locked, in [`Replay::claims`]; the caller [`retire`]s it after delivery.
/// Once `budget` is full the remaining files are left, counted in
/// [`Replay::deferred`]. A temp file older than [`TMP_GRACE`] at `now` and
/// unlocked is removed and logged. #10517: [`prune_at`] runs first, so a
/// file past the size or age cap is deleted, not replayed.
///
/// # Errors
///
/// When `dir` exists but cannot be listed.
pub fn take_at(dir: &Path, now: SystemTime, budget: Budget) -> std::io::Result<Replay> {
    // #10517: one file per restart grew the spool without bound; cap it first.
    prune_at(dir, now);
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Replay::default()),
        Err(e) => return Err(e),
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    let mut replay = Replay::default();
    let mut used = Used::default();
    for name in names {
        let path = dir.join(&name);
        if name.starts_with('.') && name.ends_with(TMP_SUFFIX) {
            replay.swept_tmp += usize::from(sweep_tmp(&path, now));
        } else if !name.starts_with('.') && name.ends_with(SPOOL_SUFFIX) {
            // #10467: once full, newer files wait, so order is kept.
            if used.full {
                replay.deferred += 1;
            } else {
                take_one(&path, &mut replay, &mut used, budget);
            }
        }
    }
    Ok(replay)
}

/// Remove `path` when it is past [`TMP_GRACE`] at `now` and no writer holds
/// its lock; returns whether it went.
fn sweep_tmp(path: &Path, now: SystemTime) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let age = meta
        .modified()
        .ok()
        .and_then(|at| now.duration_since(at).ok())
        .unwrap_or_default();
    if age < TMP_GRACE || lock_now(&file).is_err() {
        return false;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {
            tracing::warn!(file = %path.display(), bytes = meta.len(), "action events: removed a spool temp file a stopped write left");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, file = %path.display(), "action events: abandoned spool temp file not removed");
            false
        }
    }
}

/// The size and age caps one prune applies.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes of complete spool files kept.
    pub bytes: u64,
    /// Age past which a file is deleted whatever the total.
    pub age: Duration,
}

impl Limits {
    /// The owner's caps: [`MAX_SPOOL_BYTES`] and [`MAX_SPOOL_AGE`].
    pub const DEFAULT: Self = Self {
        bytes: MAX_SPOOL_BYTES,
        age: MAX_SPOOL_AGE,
    };
}

/// What one prune deleted, and what it could not.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pruned {
    /// Files deleted.
    pub files: usize,
    /// Bytes those files held.
    pub bytes: u64,
    /// Files over a cap that could not be deleted; logged, left on disk.
    pub failed: usize,
}

/// A complete spool file a prune weighs.
struct Saved {
    name: String,
    bytes: u64,
    written: Option<SystemTime>,
}

/// [`prune_with`] under [`Limits::DEFAULT`], deleting with `remove_file`.
///
/// Test: `a_spool_over_64_mb_drops_its_oldest_files_and_keeps_the_newest_10517`.
pub fn prune_at(dir: &Path, now: SystemTime) -> Pruned {
    prune_with(dir, now, Limits::DEFAULT, |path| std::fs::remove_file(path))
}

/// Delete complete spool files past `limits`, oldest first.
///
/// Why: #10517: with the bus down at start each restart adds a file and the
/// spool had no bound. Owner ruling D39 keeps 64 MB or 14 days, whichever
/// limit is hit, oldest dropped first, with a log line.
/// What: a file older than `limits.age` at `now` goes whatever the total;
/// then the oldest files go until the total is at most `limits.bytes`, so
/// the newest data is the last to go. Age is the mtime ([`persist`] renames
/// a finished file into place, so it is the write time). A file a live taker
/// locks, or one `remove` fails on, is left and still counts; the size pass
/// stops there, so no newer file goes to make room for it, and a warn says
/// the spool is still over the cap. The age pass carries on past it. A
/// failed `remove` is logged and not counted as dropped; `NotFound` is a
/// file already gone. A prune that deleted anything logs one
/// line with the count, bytes, reason and oldest and newest file dropped.
/// A missing or unlistable `dir` is an empty prune.
/// Test: `a_spool_over_64_mb_drops_its_oldest_files_and_keeps_the_newest_10517`,
/// `a_spool_file_older_than_14_days_is_pruned_not_replayed_10517`,
/// `a_prune_logs_one_line_naming_what_it_dropped_and_a_noop_logs_nothing_10517`,
/// `a_file_that_cannot_be_deleted_is_logged_kept_and_the_prune_carries_on_10517`,
/// `the_size_pass_stops_at_a_held_file_and_deletes_nothing_newer_10517`,
/// `a_file_already_gone_at_remove_is_not_a_failure_10517`.
pub fn prune_with(
    dir: &Path,
    now: SystemTime,
    limits: Limits,
    mut remove: impl FnMut(&Path) -> std::io::Result<()>,
) -> Pruned {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Pruned::default();
    };
    let mut saved: Vec<Saved> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') || !name.ends_with(SPOOL_SUFFIX) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            Some(Saved {
                name,
                bytes: meta.len(),
                written: meta.modified().ok(),
            })
        })
        .collect();
    saved.sort_by(|a, b| a.name.cmp(&b.name));
    let mut total: u64 = saved.iter().map(|f| f.bytes).sum();
    let mut pruned = Pruned::default();
    let (mut by_age, mut by_size) = (false, false);
    let mut dropped: Vec<&str> = Vec::new();
    // #10517: the first file the size pass cannot delete; newer files never
    // go to make room for it. The age pass carries on.
    let mut kept: Option<&str> = None;
    for file in &saved {
        let aged = file
            .written
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > limits.age);
        let over = kept.is_none() && total > limits.bytes;
        if !aged && !over {
            continue;
        }
        let path = dir.join(&file.name);
        // A live taker's lock marks a file in use; it is left, still counted.
        let held = match File::open(&path) {
            Ok(held) => held,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(file.bytes);
                continue;
            }
            Err(_) => {
                kept = kept.or(over.then_some(file.name.as_str()));
                continue;
            }
        };
        if lock_now(&held).is_err() {
            kept = kept.or(over.then_some(file.name.as_str()));
            continue;
        }
        match remove(&path) {
            Ok(()) => {}
            // #10517: another taker deleted it first; gone, not dropped here.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(file.bytes);
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, file = %path.display(), "action events: spool file over the cap not removed; kept");
                pruned.failed += 1;
                kept = kept.or(over.then_some(file.name.as_str()));
                continue;
            }
        }
        total = total.saturating_sub(file.bytes);
        pruned.files += 1;
        pruned.bytes += file.bytes;
        by_age |= aged;
        by_size |= over && !aged;
        dropped.push(&file.name);
    }
    if let (Some(oldest), Some(newest)) = (dropped.first(), dropped.last()) {
        let reason = match (by_age, by_size) {
            (true, true) => "both",
            (true, false) => "age",
            _ => "size",
        };
        tracing::warn!(
            files = pruned.files,
            bytes = pruned.bytes,
            reason,
            oldest = %oldest,
            newest = %newest,
            "action events: spool cap dropped saved events (64 MB / 14 days)"
        );
    }
    if let Some(at) = kept.filter(|_| total > limits.bytes) {
        tracing::warn!(
            bytes = total,
            cap = limits.bytes,
            kept = %at,
            "action events: spool still over the cap; an older file could not be deleted, so no newer file was"
        );
    }
    pruned
}

/// Take one complete spool file under its lock into `replay`, as a [`Claim`];
/// a file that would overrun `budget` (and is not the first) is released,
/// deferred, and marks `used` full.
fn take_one(path: &Path, replay: &mut Replay, used: &mut Used, budget: Budget) {
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(file) => file,
        // Another taker deleted it first.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(error = %e, file = %path.display(), "action events: spool file not opened; left for the next start");
            replay.failed_files += 1;
            return;
        }
    };
    if lock_now(&file).is_err() {
        replay.held += 1;
        return;
    }
    // Another taker may have deleted it between our open and our lock.
    if !still_at(path, &file) {
        return;
    }
    let mut text = String::new();
    if let Err(e) = file.read_to_string(&mut text) {
        tracing::warn!(error = %e, file = %path.display(), "action events: spool file unreadable; left for the next start");
        replay.failed_files += 1;
        return;
    }
    let mut events = Vec::new();
    let mut bytes = 0u64;
    let mut skipped = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str(line) {
            Ok(event) => {
                events.push(event);
                bytes += line.len() as u64 + 1;
            }
            Err(_) => skipped += 1,
        }
    }
    let over = used.events.saturating_add(events.len()) > budget.events
        || used.bytes.saturating_add(bytes) > budget.bytes;
    if over && !replay.claims.is_empty() {
        // #10467: dropping `file` releases it, intact, for a later start.
        used.full = true;
        replay.deferred += 1;
        return;
    }
    used.events += events.len();
    used.bytes += bytes;
    replay.skipped += skipped;
    // #10467: kept, locked, until its events are delivered or spooled again.
    replay.claims.push(Claim {
        path: path.to_path_buf(),
        file,
        events: events.len(),
    });
    replay.events.extend(events);
}

/// Whether `path` still names the file `file` has open.
#[cfg(unix)]
fn still_at(path: &Path, file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(path), file.metadata()) {
        (Ok(named), Ok(open)) => named.dev() == open.dev() && named.ino() == open.ino(),
        _ => false,
    }
}

/// Whether `path` still names the file `file` has open.
#[cfg(not(unix))]
fn still_at(path: &Path, _file: &File) -> bool {
    path.exists()
}
