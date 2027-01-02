//! One scan of a store: walk it, compare with the record, append the changes.
//!
//! Why: every write that does not go through ta (Finder, SMB, scp, jobs) is
//! seen only by comparing the tree with the record. A scan at start and on an
//! interval loses no change across restarts.
//! What: [`scan`] reads the record under a brief lock, releases it, and
//! walks and hashes the tree ([`super::walk`]) with no lock held, so ta's
//! writer never waits on a walk (#14804). It then takes the lock again to
//! commit: a path whose record changed meanwhile (a ta write, another scan)
//! keeps that committed state and is compared again by the next scan; the
//! diff, a `scans` row and the log bound are written in one transaction. Every
//! [`FileStore::full_rehash_every`]-th scan hashes every file, which finds a
//! replacement whose stamp did not move. A path or directory that cannot be
//! read is a [`ScanIssue`]: its recorded state is kept, the scan row says
//! `incomplete`, and that scan records no delete.
//! Test: `super::tests` — every acceptance check and error arm.

use std::collections::{BTreeMap, BTreeSet};

use super::record::{ChangeKind, FileRow, NewChange, Record, Who};
use super::scans::ScanRow;
use super::walk::{Walk, walk};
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
    /// Every directory and path was read; only then are deletes recorded.
    pub complete: bool,
    /// This scan hashed every file.
    pub full_rehash: bool,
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
        if self.full_rehash {
            line.push_str("; full rehash");
        }
        if !self.complete {
            line.push_str("; INCOMPLETE, no delete recorded");
        }
        if !self.issues.is_empty() {
            line.push_str(&format!("; {} path(s) not read", self.issues.len()));
        }
        line
    }
}

/// Scan `store` once.
/// Test: `super::tests::first_scan_writes_a_baseline_and_a_second_scan_hashes_nothing`,
/// `super::tests::shell_add_modify_delete_and_rename_give_four_outside_rows`,
/// `super::tests::a_ta_write_during_a_scan_walk_is_not_blocked_and_is_recorded_once`.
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
    // #14804: the lock is held only to read the record, never across the walk.
    let (seen, since_full) = {
        let tx = record.begin()?;
        (tx.files()?, tx.scans_since_full()?)
    };
    let every = store.full_rehash_every();
    let full = every > 0 && since_full.saturating_add(1) >= every;
    let mut walk = walk(store.root(), &seen, full)?;
    // #14804: the lock again, to commit against the record as it is now.
    let tx = record.begin()?;
    let prev = tx.files()?;
    let since_full = tx.scans_since_full()?;
    let moved = moved(&seen, &prev);
    for path in &moved {
        walk.seen.remove(path.as_str());
    }
    let unmoved: BTreeMap<String, FileRow> = prev
        .iter()
        .filter(|(path, _)| !moved.contains(path.as_str()))
        .map(|(path, row)| (path.clone(), row.clone()))
        .collect();
    let now = chrono::Utc::now().timestamp_millis();
    let scan_id = uuid::Uuid::new_v4().to_string();
    let baseline = !tx.baselined()?;
    let diff = diff(&unmoved, &walk);
    let mut report = ScanReport {
        scan_id: scan_id.clone(),
        baseline,
        complete: walk.complete(),
        full_rehash: full,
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
        let before = Some(before.as_str());
        rows.push(change(
            ChangeKind::Modify,
            path,
            None,
            Some(row),
            before,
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
        let row = walk.seen.get(new.as_str());
        let before = prev.get(old.as_str()).map(|r| r.sha256.as_str());
        let old = Some(old.as_str());
        rows.push(change(ChangeKind::Rename, new, old, row, before, &scan_id));
    }
    let tracked = prev.len() + diff.added.len() - diff.removed.len();
    let mut n = 0;
    if baseline {
        // The first scan's changes are the baseline row; writer rows made
        // before it keep their diff rows too (none on an empty record).
        let files = count(tracked);
        let mut row = change(ChangeKind::Baseline, "", None, None, None, &scan_id);
        row.size = Some(files);
        fault(n)?;
        n += 1;
        tx.append(&row, now)?;
        tx.set_baselined(now)?;
    }
    if !baseline || !prev.is_empty() {
        for row in &rows {
            fault(n)?;
            n += 1;
            tx.append(row, now)?;
        }
        report.added = diff.added.len();
        report.modified = diff.modified.len();
        report.deleted = diff.removed.len();
        report.renamed = diff.renamed.len();
    }
    tx.add_scan(&ScanRow {
        scan_id: scan_id.clone(),
        at_ms: now,
        complete: report.complete,
        seen: count(walk.seen.len()),
        blind: count(walk.blind.len()),
        errors: count(walk.issues.len()),
        hashed: count(walk.hashed),
        full_rehash: full,
    })?;
    tx.set_scans_since_full(if full {
        0
    } else {
        since_full.saturating_add(1)
    })?;
    report.pruned = tx.prune(now, options.prune)?;
    tx.commit()?;
    report.tracked = tracked;
    Ok(report)
}

/// Paths whose record changed between the walk's snapshot `seen` and the
/// record `now` at commit (#14804): the walk's view of them may predate a
/// committed write, so the scan keeps their committed state.
fn moved(seen: &BTreeMap<String, FileRow>, now: &BTreeMap<String, FileRow>) -> BTreeSet<String> {
    if seen == now {
        return BTreeSet::new();
    }
    let mut out: BTreeSet<String> = now
        .iter()
        .filter(|(path, row)| seen.get(path.as_str()) != Some(*row))
        .map(|(path, _)| path.clone())
        .collect();
    out.extend(
        seen.keys()
            .filter(|p| !now.contains_key(p.as_str()))
            .cloned(),
    );
    out
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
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

/// The diff between the record and the walk.
#[derive(Debug, Default)]
pub(super) struct Diff {
    /// Every path whose `files` row is written.
    pub(super) upserts: Vec<(String, FileRow)>,
    pub(super) added: Vec<(String, FileRow)>,
    /// `(path, new state, previous sha256)`.
    pub(super) modified: Vec<(String, FileRow, String)>,
    pub(super) removed: Vec<String>,
    /// `(old path, new path)`.
    pub(super) renamed: Vec<(String, String)>,
}

/// Compare; pair deletes and adds of one sha256 and kind as renames, in path order.
pub(super) fn diff(prev: &BTreeMap<String, FileRow>, walk: &Walk) -> Diff {
    let mut d = Diff::default();
    let mut added = Vec::new();
    for (path, now) in &walk.seen {
        match prev.get(path) {
            None => added.push((path.clone(), now.clone())),
            Some(old) if old == now => {}
            Some(old) => {
                d.upserts.push((path.clone(), now.clone()));
                if old.sha256 != now.sha256 || old.kind != now.kind {
                    d.modified
                        .push((path.clone(), now.clone(), old.sha256.clone()));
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
