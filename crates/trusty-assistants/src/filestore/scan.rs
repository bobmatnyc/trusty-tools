//! One scan of a store: walk it, compare with the record, append the changes.
//!
//! Why: every write that does not go through ta (Finder, SMB, scp, jobs) is
//! seen only by comparing the tree with the record. A scan at start and on an
//! interval loses no change across restarts.
//! What: [`scan`] takes the record's write lock first, so ta's writer and a
//! scan never interleave; walks the tree with `lstat` only (links recorded,
//! never followed; excluded names never touched; sockets, FIFOs and devices
//! skipped); hashes a file only when its kind, size or mtime differ from the
//! record; then writes the diff and prunes the log in the same transaction.
//! A path or directory that cannot be read is a [`ScanIssue`]: its recorded
//! state is kept (never read as a delete) and the report says so.
//! Test: `super::tests` — every acceptance check and error arm.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::exclude::is_excluded;
use super::record::{ChangeKind, EntryKind, FileRow, NewChange, Record, Who};
use super::{FileStore, FileStoreError, Options};

/// One path the scan could not read; its recorded state did not advance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanIssue {
    /// Store-relative path (`""` is the root).
    pub path: String,
    pub reason: String,
}

/// What one scan did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub scan_id: String,
    /// This scan wrote the baseline.
    pub baseline: bool,
    /// Paths tracked after the scan.
    pub tracked: usize,
    /// Files (and links) whose content was hashed.
    pub hashed: usize,
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub renamed: usize,
    /// Log rows dropped by the bound.
    pub pruned: usize,
    pub issues: Vec<ScanIssue>,
}

impl ScanReport {
    /// Change rows written, the baseline row excluded.
    pub fn changes(&self) -> usize {
        self.added + self.modified + self.deleted + self.renamed
    }

    /// One line for a log or the CLI.
    pub fn summary(&self) -> String {
        let mut line = format!(
            "{} tracked, {} hashed; {} added, {} modified, {} deleted, {} renamed",
            self.tracked, self.hashed, self.added, self.modified, self.deleted, self.renamed
        );
        if self.baseline {
            line.push_str("; baseline written");
        }
        if !self.issues.is_empty() {
            line.push_str(&format!("; {} path(s) not read", self.issues.len()));
        }
        line
    }
}

/// Scan `store` once.
/// Test: `super::tests::first_scan_writes_a_baseline_and_a_second_scan_hashes_nothing`,
/// `super::tests::shell_add_modify_delete_and_rename_give_four_outside_rows`.
pub fn scan(store: &FileStore, options: &Options) -> Result<ScanReport, FileStoreError> {
    scan_with(store, options, &mut |_| Ok(()))
}

/// [`scan`] with `fault` called before each change row is appended (the
/// count so far); an error from it drops the transaction uncommitted.
pub(crate) fn scan_with(
    store: &FileStore,
    options: &Options,
    fault: &mut dyn FnMut(usize) -> Result<(), FileStoreError>,
) -> Result<ScanReport, FileStoreError> {
    let mut record = Record::open(store.record_dir(), options.busy_timeout)?;
    let tx = record.begin()?;
    let prev = tx.files()?;
    let walk = walk(store.root(), &prev)?;
    let now = chrono::Utc::now().timestamp_millis();
    let scan_id = uuid::Uuid::new_v4().to_string();
    let baseline = !tx.baselined()?;
    let diff = diff(&prev, &walk);
    let mut report = ScanReport {
        scan_id: scan_id.clone(),
        baseline,
        hashed: walk.hashed,
        issues: walk.issues.clone(),
        ..ScanReport::default()
    };

    for path in diff
        .removed
        .iter()
        .chain(diff.renamed.iter().map(|(old, _)| old))
    {
        tx.remove(path)?;
    }
    for (path, row) in &diff.upserts {
        tx.upsert(path, row)?;
    }
    let mut rows = Vec::new();
    for (path, row) in &diff.added {
        rows.push(change(
            ChangeKind::Add,
            path,
            None,
            Some(row),
            None,
            &scan_id,
        ));
    }
    for (path, row, before) in &diff.modified {
        rows.push(change(
            ChangeKind::Modify,
            path,
            None,
            Some(row),
            Some(before.as_str()),
            &scan_id,
        ));
    }
    for path in &diff.removed {
        let before = prev.get(path.as_str()).map(|r| r.sha256.as_str());
        rows.push(change(
            ChangeKind::Delete,
            path,
            None,
            None,
            before,
            &scan_id,
        ));
    }
    for (old, new) in &diff.renamed {
        let row = walk.seen.get(new.as_str()).map(|s| &s.row);
        let before = prev.get(old.as_str()).map(|r| r.sha256.as_str());
        rows.push(change(
            ChangeKind::Rename,
            new,
            Some(old.as_str()),
            row,
            before,
            &scan_id,
        ));
    }
    let tracked = prev.len() + diff.added.len() - diff.removed.len();
    if baseline {
        // The first scan's changes are the baseline itself: one row, no others.
        let count = u64::try_from(tracked).unwrap_or(u64::MAX);
        let mut row = change(ChangeKind::Baseline, "", None, None, None, &scan_id);
        row.size = Some(count);
        fault(0)?;
        tx.append(&row, now)?;
        tx.set_baselined(now)?;
    } else {
        for (n, row) in rows.iter().enumerate() {
            fault(n)?;
            tx.append(row, now)?;
        }
        report.added = diff.added.len();
        report.modified = diff.modified.len();
        report.deleted = diff.removed.len();
        report.renamed = diff.renamed.len();
    }
    report.pruned = tx.prune(now, options.prune)?;
    tx.commit()?;
    report.tracked = tracked;
    Ok(report)
}

/// A change row built from a path's new state and its previous sha256.
fn change<'a>(
    kind: ChangeKind,
    path: &'a str,
    old_path: Option<&'a str>,
    row: Option<&'a FileRow>,
    prev_sha256: Option<&'a str>,
    scan_id: &'a str,
) -> NewChange<'a> {
    NewChange {
        kind,
        path,
        old_path,
        size: row.map(|r| r.size),
        sha256: row.map(|r| r.sha256.as_str()),
        prev_sha256,
        mtime_ns: row.map(|r| r.mtime_ns),
        who: Who::Outside,
        scan_id: Some(scan_id),
    }
}

/// One path the walk saw, with its state now.
#[derive(Debug, Clone)]
struct Seen {
    row: FileRow,
}

/// What the walk found.
#[derive(Debug, Default)]
struct Walk {
    seen: BTreeMap<String, Seen>,
    /// Paths seen but not read: their recorded state is kept.
    kept: BTreeSet<String>,
    /// Directories not read: nothing recorded under them is a delete.
    blind: Vec<String>,
    issues: Vec<ScanIssue>,
    hashed: usize,
}

impl Walk {
    fn issue(&mut self, path: &str, reason: impl std::fmt::Display) {
        self.issues.push(ScanIssue {
            path: path.to_string(),
            reason: reason.to_string(),
        });
    }

    /// Whether `path`'s absence may be read as a delete.
    fn may_delete(&self, path: &str) -> bool {
        // A blind root ("") covers every path.
        !self.kept.contains(path)
            && !self.blind.iter().any(|dir| {
                dir.is_empty()
                    || path
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

/// Walk `root` without following a link; hash only what differs from `prev`.
fn walk(root: &Path, prev: &BTreeMap<String, FileRow>) -> Result<Walk, FileStoreError> {
    let mut w = Walk::default();
    let mut dirs = vec![String::new()];
    while let Some(rel) = dirs.pop() {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // The root itself: no scan, so nothing reads as deleted.
            Err(e) if rel.is_empty() => {
                return Err(FileStoreError::Io {
                    what: "read the store",
                    path: dir,
                    source: e,
                });
            }
            Err(e) => {
                w.issue(&rel, format!("directory not read ({e})"));
                w.blind.push(rel);
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    w.issue(&rel, format!("directory not fully read ({e})"));
                    w.blind.push(rel.clone());
                    break;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                let shown = join(&rel, &name.to_string_lossy());
                w.issue(&shown, "the name is not UTF-8; not tracked");
                continue;
            };
            // The name is checked before anything else is read about the entry.
            if is_excluded(name) {
                continue;
            }
            let path = join(&rel, name);
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(e) => {
                    w.issue(&path, format!("not read ({e})"));
                    w.kept.insert(path);
                    continue;
                }
            };
            if file_type.is_dir() {
                dirs.push(path);
            } else if file_type.is_symlink() {
                observe(&mut w, prev, &path, &root.join(&path), EntryKind::Link);
            } else if file_type.is_file() {
                observe(&mut w, prev, &path, &root.join(&path), EntryKind::File);
            }
            // Sockets, FIFOs and devices are never opened and not tracked.
        }
    }
    Ok(w)
}

/// `lstat` one path and hash it when its kind, size or mtime changed.
fn observe(
    w: &mut Walk,
    prev: &BTreeMap<String, FileRow>,
    path: &str,
    abs: &Path,
    kind: EntryKind,
) {
    let meta = match fs::symlink_metadata(abs) {
        Ok(meta) => meta,
        // Gone since the directory was listed: absent, so a delete if recorded.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            w.issue(path, format!("not read ({e})"));
            w.kept.insert(path.to_string());
            return;
        }
    };
    let size = meta.len();
    let mtime_ns = mtime_ns(&meta);
    if let Some(old) = prev.get(path)
        && old.kind == kind
        && old.size == size
        && old.mtime_ns == mtime_ns
    {
        w.seen.insert(path.to_string(), Seen { row: old.clone() });
        return;
    }
    let hashed = match kind {
        EntryKind::File => hash_file(abs),
        EntryKind::Link => hash_link(abs).map(|(size, sha)| (size, mtime_ns, sha)),
    };
    match hashed {
        Ok((size, mtime_ns, sha256)) => {
            w.hashed += 1;
            let row = FileRow {
                kind,
                size,
                mtime_ns,
                sha256,
            };
            w.seen.insert(path.to_string(), Seen { row });
        }
        Err(e) => {
            w.issue(path, format!("not hashed ({e})"));
            w.kept.insert(path.to_string());
        }
    }
}

/// The diff between the record and the walk.
#[derive(Debug, Default)]
struct Diff {
    /// Every path whose `files` row is written.
    upserts: Vec<(String, FileRow)>,
    added: Vec<(String, FileRow)>,
    /// `(path, new state, previous sha256)`.
    modified: Vec<(String, FileRow, String)>,
    removed: Vec<String>,
    /// `(old path, new path)`.
    renamed: Vec<(String, String)>,
}

/// Compare; pair deletes and adds of one sha256 and kind as renames, in path order.
fn diff(prev: &BTreeMap<String, FileRow>, walk: &Walk) -> Diff {
    let mut d = Diff::default();
    let mut added = Vec::new();
    for (path, seen) in &walk.seen {
        match prev.get(path) {
            None => added.push((path.clone(), seen.row.clone())),
            Some(old) if *old == seen.row => {}
            Some(old) => {
                d.upserts.push((path.clone(), seen.row.clone()));
                if old.sha256 != seen.row.sha256 || old.kind != seen.row.kind {
                    d.modified
                        .push((path.clone(), seen.row.clone(), old.sha256.clone()));
                }
            }
        }
    }
    let mut removed: Vec<String> = prev
        .keys()
        .filter(|p| !walk.seen.contains_key(p.as_str()) && walk.may_delete(p))
        .cloned()
        .collect();
    let mut paired_adds = BTreeSet::new();
    removed.retain(|old| {
        let Some(old_row) = prev.get(old) else {
            return true;
        };
        let partner = added.iter().position(|(new, row): &(String, FileRow)| {
            !paired_adds.contains(new) && row.sha256 == old_row.sha256 && row.kind == old_row.kind
        });
        match partner {
            Some(i) => {
                let new = added[i].0.clone();
                paired_adds.insert(new.clone());
                d.renamed.push((old.clone(), new));
                false
            }
            None => true,
        }
    });
    for (path, row) in added {
        d.upserts.push((path.clone(), row.clone()));
        if !paired_adds.contains(&path) {
            d.added.push((path, row));
        }
    }
    d.removed = removed;
    d
}

/// Join a store-relative directory and a name with `/`.
fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}

/// Nanoseconds since the epoch from a metadata's mtime.
pub(crate) fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec())
}

/// Hex of a sha256 digest.
pub(crate) fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Open without following a link (and without blocking on a FIFO swapped
/// in), check it is still a regular file, and hash it; `(size, mtime, sha)`
/// from the open file.
fn hash_file(abs: &Path) -> io::Result<(u64, i64, String)> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(abs)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("no longer a regular file"));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok((meta.len(), mtime_ns(&meta), hex(&hasher.finalize())))
}

/// A link's target, read without following it: `(target length, sha256 of target)`.
fn hash_link(abs: &Path) -> io::Result<(u64, String)> {
    use std::os::unix::ffi::OsStrExt;
    let target = fs::read_link(abs)?;
    let bytes = target.as_os_str().as_bytes();
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    Ok((size, hex(&Sha256::digest(bytes))))
}
