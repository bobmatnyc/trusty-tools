//! Bundle operations: open, get, put, verify, move, `index.md` regeneration,
//! `log.md` appends, path confinement and graph read (SPEC-OKF-01 §2.3,
//! §2.10, §2.11, §4.3, §4.6).
//!
//! Why: every write to a bundle must stay under its root, keep the bytes it
//! does not own, refuse to replace bytes it never read, and keep the
//! verification record honest. One type, opened from a root path, carries
//! all of it, so no entry point derives a path from anything else (B3).
//! What: [`Bundle::open`] canonicalises an existing root and reads every
//! concept leniently, returning findings instead of failing; [`Bundle::get`]
//! reads one concept. The writes live in submodules: [`put`] (`put`,
//! `verify`, §2.10), [`moves`] (`move_concept`), [`index_md`]
//! (`regenerate_indexes`), [`log_md`], [`record`] (the verification record
//! and axis), [`paths`] (§2.11), [`graph`] (graph read), [`tree`] (the
//! read-only walk that counts its skips, #14392). Slice S3 of #10746.
//! S5: [`ops`] (the §4.11 operation journal) and [`recover`]
//! (`recover_interrupted`, `Bundle::recover`); `open` and the build layer
//! report and refuse interrupted operations without recovering them.
//! S6: [`correct`] (`deprecate`, `supersede`, the tombstone rule),
//! [`migrate`] and [`audit`] (§2.9), [`adopt`] (3q C). `create` is not
//! built yet.
//! Test: `c01_bundle_open_is_ok_on_the_google_bundles`,
//! `c54_open_on_a_missing_root_is_an_error`,
//! `c115_bundle_open_reads_foreign_files_and_writes_never_touch_them`,
//! `c36_out_of_band_edit_reads_unverified_with_a_warning`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::OkfError;
use crate::format::concept::{Concept, parse_concept, parse_concept_at};
use crate::format::hash::content_hash;
use crate::format::id::{ConceptId, ConceptRef};
use crate::format::validate::{Finding, FindingKind, Severity};

pub mod adopt;
pub mod audit;
pub(crate) mod commit;
pub mod correct;
pub mod graph;
pub mod index_md;
pub(crate) mod lock;
pub mod log_md;
pub mod migrate;
pub mod moves;
pub mod ops;
pub mod paths;
pub mod put;
pub mod record;
pub mod recover;
#[cfg(unix)]
pub mod tree;
pub(crate) mod walk;

pub use adopt::AdoptReport;
pub use audit::LossItem;
pub use index_md::IndexReport;
pub use migrate::{FileChange, MigrationPlan, MigrationReport};
pub use moves::{MoveReport, UnmovedLink};
pub use ops::{OpKind, RecoveryDirection};
pub use put::{HumanConfirmation, PutOutcome};
pub use record::{VerificationEvent, VerificationState};
pub use recover::RecoveryReport;

/// One OKF bundle, opened from its root directory.
#[derive(Debug, Clone)]
pub struct Bundle {
    /// The canonical root directory.
    root: PathBuf,
    /// #10746 S5: operations found or left conflicted, with their file-step
    /// paths; a write to one of them returns `RecoveryPending` (§4.11).
    conflicts: Vec<(String, Vec<String>)>,
    /// #10746 S5: the bundle lock this handle holds for its whole life (an
    /// ingest run); `None` takes the lock per write (§4.4).
    held: Option<std::sync::Arc<lock::BundleLock>>,
}

impl Bundle {
    /// Open a bundle leniently (SPEC-OKF-01 §2.2, §4.3).
    ///
    /// Why: a read never fails on a finding (§4.4); a non-conformant bundle
    /// still opens and reports what is wrong (OKF §12).
    /// What: the root must exist and be a directory (§2.11 rule 1), else
    /// the I/O error or `PathEscape`. The walk never follows links. Each file
    /// adds its findings: an info per foreign path, a warning per symbolic
    /// link, an error per unreadable or unparseable file, the read warnings
    /// of each concept, a warning per fold-key group of two or more files
    /// (§2.11), a warning per concept whose recorded verification names
    /// another content hash (§2.10 "Out-of-band edits"), and an error per
    /// verification record it cannot read (#10879).
    /// Test: `c01_bundle_open_is_ok_on_the_google_bundles`,
    /// `open_reports_an_unreadable_verification_record_as_a_finding`,
    /// `c54_open_on_a_missing_root_is_an_error`,
    /// `c115_bundle_open_reads_foreign_files_and_writes_never_touch_them`,
    /// `c36_out_of_band_edit_reads_unverified_with_a_warning`.
    pub fn open(root: &Path) -> Result<(Bundle, Vec<Finding>), OkfError> {
        let mut bundle = Bundle {
            root: paths::canonical_root(root)?,
            conflicts: Vec::new(),
            held: None,
        };
        // #10746 S5: recovery runs before the read, under the lock; with the
        // lock held elsewhere it is deferred (§4.11 "Lock held elsewhere").
        let mut findings = bundle.recover_unless_locked()?;
        findings.extend(legacy_index_journals(&bundle.root)?);
        let scan = walk::scan(&bundle.root)?;
        findings.extend(scan.findings);
        let mut folds: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in &scan.files {
            if matches!(entry.r, ConceptRef::Id(_)) {
                folds
                    .entry(paths::fold_key(&entry.rel))
                    .or_default()
                    .push(entry.rel.clone());
            }
            let text = match std::fs::read_to_string(bundle.root.join(&entry.rel)) {
                Ok(t) => t,
                Err(e) => {
                    findings.push(Finding::new(
                        Severity::Error,
                        FindingKind::UnreadableFile,
                        entry.rel.clone(),
                        format!("cannot read as text: {e}"),
                        "SPEC-OKF-01 §4.4",
                    ));
                    continue;
                }
            };
            match parse_concept_at(entry.r.clone(), &text) {
                Ok((c, read)) => {
                    findings.extend(read);
                    if let ConceptRef::Id(id) = &entry.r {
                        // #10879: an unreadable record is this concept's
                        // finding; a lenient open never fails on it (§4.4).
                        match bundle.mismatch_finding(id, &c) {
                            Ok(f) => findings.extend(f),
                            Err(e) => findings.push(unreadable_record(id, &e)),
                        }
                    }
                }
                Err(e) => findings.push(Finding::parse_error(entry.rel.clone(), e.to_string())),
            }
        }
        for paths_in_group in folds.values().filter(|g| g.len() > 1) {
            findings.push(Finding::new(
                Severity::Warning,
                FindingKind::FoldCollision,
                paths_in_group[0].clone(),
                format!(
                    "files share one fold key and may address one file on a \
                     case-insensitive file system: {}",
                    paths_in_group.join(", ")
                ),
                "SPEC-OKF-01 §2.11",
            ));
        }
        Ok((bundle, findings))
    }

    /// A bundle at an existing root, without the full-tree read `open` does.
    ///
    /// #10746 S4: the build layer writes one concept at a time through `put`
    /// and needs no findings, so it skips the scan. The root rule is the same
    /// (§2.11 rule 1).
    pub(crate) fn at(root: &Path) -> Result<Bundle, OkfError> {
        let root = paths::canonical_root(root)?;
        // #10746 S5: the build layer holds the lock for the whole run (§4.4),
        // and recovers under it first.
        let held = Some(std::sync::Arc::new(lock::BundleLock::acquire(&root)?));
        let mut bundle = Bundle {
            root,
            conflicts: Vec::new(),
            held,
        };
        recover::recover_on_open(&mut bundle)?;
        Ok(bundle)
    }

    /// The lock for one write: `None` when this handle already holds it.
    ///
    /// #10746 S5 (§4.4): a lock is per open file, so a handle that holds it
    /// never takes it twice. Test: `lock_prevents_lost_log_and_registry_updates`,
    /// `a_handle_opened_mid_op_writes_once_the_op_completes`.
    pub(crate) fn write_lock(&mut self) -> Result<Option<lock::BundleLock>, OkfError> {
        if self.held.is_some() {
            return Ok(None);
        }
        let lock = lock::BundleLock::acquire(&self.root)?;
        // #12586: `open` without the lock marks a live writer's in-flight op
        // as pending; under the lock, an op the journal shows complete no
        // longer refuses this handle's writes.
        if !self.conflicts.is_empty() {
            let (_, done) = recover::read_ops(self)?;
            self.conflicts.retain(|(op, _)| !done.contains(op));
        }
        Ok(Some(lock))
    }

    /// Recover under the lock, or report `recovery_deferred` when another
    /// writer holds it (§4.11). Takes no lock when nothing is journaled, so
    /// opening a read-only bundle writes nothing.
    /// Test: `open_defers_recovery_while_another_writer_holds_the_lock`.
    fn recover_unless_locked(&mut self) -> Result<Vec<Finding>, OkfError> {
        if !paths::confined_file(&self.root, ops::OPS_DIR)?.is_dir() {
            return Ok(Vec::new());
        }
        match lock::BundleLock::try_acquire(&self.root)? {
            Some(_lock) => recover::recover_on_open(self),
            // #10746 S5 r2: a live writer holds the lock: report and refuse
            // its paths (read-only scan), never recover under it.
            None => Ok([
                recover::scan_interrupted(self)?,
                vec![Finding::new(
                    Severity::Info,
                    FindingKind::RecoveryDeferred,
                    ops::OPS_DIR.to_string(),
                    "another writer holds the bundle lock; recovery deferred, and reads may \
                 see an operation in progress"
                        .to_string(),
                    "SPEC-OKF-01 §4.11",
                )],
            ]
            .concat()),
        }
    }

    /// The canonical root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Read one concept (SPEC-OKF-01 §4.3).
    ///
    /// What: the path is confined (no link crossed); a missing file is
    /// [`OkfError::NotFound`]; unparseable frontmatter is
    /// [`OkfError::Parse`]. Read findings are dropped; `open` reports them.
    /// Test: `c31_body_change_moves_verification_to_the_record`.
    pub fn get(&self, id: &ConceptId) -> Result<Concept, OkfError> {
        let path = paths::confined_file(&self.root, &id.file_name())?;
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(OkfError::NotFound(id.clone()));
            }
            Err(e) => return Err(paths::io_err(&path, e)),
        };
        parse_concept(id.clone(), &text).map(|(c, _)| c)
    }

    /// The concept IDs on disk, sorted; foreign files excluded.
    ///
    /// Test: `c09_move_rewrites_every_link_and_logs_one_entry`.
    pub fn concept_ids(&self) -> Result<Vec<ConceptId>, OkfError> {
        Ok(walk::scan(&self.root)?
            .files
            .into_iter()
            .filter_map(|e| match e.r {
                ConceptRef::Id(id) => Some(id),
                ConceptRef::Foreign(_) => None,
            })
            .collect())
    }

    /// The §2.10 out-of-band warning for one read concept, if any.
    fn mismatch_finding(&self, id: &ConceptId, c: &Concept) -> Result<Option<Finding>, OkfError> {
        let events = record::fold(record::read_lines(self, id)?);
        if !record::has_mismatch(&events, &content_hash(c)) {
            return Ok(None);
        }
        let mut f = Finding::new(
            Severity::Warning,
            FindingKind::VerificationMismatch,
            id.file_name(),
            "content changed since its recorded verification; the verification state \
             reads Unverified until the next write or verify"
                .to_string(),
            "SPEC-OKF-01 §2.10",
        );
        f.concept = Some(id.clone());
        Ok(Some(f))
    }
}

/// The error finding for a verification record `open` cannot read.
///
/// #10879: one unreadable record (any read error) is a
/// finding on its concept, not a failed open (§4.4); its writes still fail.
/// Test: `open_reports_an_unreadable_verification_record_as_a_finding`.
fn unreadable_record(id: &ConceptId, e: &OkfError) -> Finding {
    let mut f = Finding::new(
        Severity::Error,
        FindingKind::UnreadableFile,
        record::record_rel(id),
        format!("cannot read the verification record: {e}"),
        "SPEC-OKF-01 §4.4",
    );
    f.concept = Some(id.clone());
    f
}

/// An info finding per legacy `_sources/<id>.index.jsonl` (§4.9.1 rule 4).
///
/// #10746 S5: the file stays byte-identical and is never read as index
/// state; index state lives only in the caller's `IndexStateDir`.
/// Test: `c119_index_state_never_lives_in_the_bundle`.
fn legacy_index_journals(root: &Path) -> Result<Vec<Finding>, OkfError> {
    let dir = paths::confined_file(root, "_sources")?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(paths::io_err(&dir, e)),
    };
    let mut out = Vec::new();
    for e in entries {
        let name = e
            .map_err(|e| paths::io_err(&dir, e))?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".index.jsonl") {
            out.push(Finding::new(
                Severity::Info,
                FindingKind::LegacyIndexJournal,
                format!("_sources/{name}"),
                "legacy index journal left unchanged; index state is machine-local and \
                 is never read from the bundle"
                    .to_string(),
                "SPEC-OKF-01 §4.9.1",
            ));
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}
