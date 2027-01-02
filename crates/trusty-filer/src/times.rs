//! The modification times of the folders that `apply` changes.
//!
//! Why: #14734. A move, a new folder and a removed folder each set the mtime
//! of the parent folder, so an undo of the moves alone leaves every touched
//! folder with a new date.
//! What: `apply` records each folder that existed before it and that a step
//! changes, with its mtime before the first step and after the last. `undo`
//! sets the mtime before back, after its own last step, through the folder
//! opened from the granted root without following a symlink. It keeps an
//! mtime that changed after `apply`, or that `apply` could not read after its
//! last step. The access time is never set.
//! Test: `undo_restores_the_mtimes_of_pre_existing_folders`,
//! `undo_keeps_a_folder_mtime_the_user_changed_after_apply`,
//! `undo_keeps_a_folder_whose_mtime_could_not_be_read_after_apply`,
//! `a_receipt_holds_the_folder_mtimes_before_the_first_step`.

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::FilerError;
use crate::facts::Facts;
use crate::model::Op;
use crate::undo::UndoReport;

/// A modification time, to the nanosecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mtime {
    /// Seconds since 1970-01-01T00:00:00Z.
    pub sec: i64,
    /// Nanoseconds, 0 to 999 999 999.
    pub nsec: i64,
}

/// A folder that existed before `apply` and whose mtime a step changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderTime {
    /// The folder.
    pub path: PathBuf,
    /// Its mtime before the first step.
    pub before: Mtime,
    /// Its mtime after the last step. `None` when `apply` did not finish, or
    /// the folder could not be read then; `Receipt::ended` tells which.
    pub after: Option<Mtime>,
}

/// A folder whose mtime `undo` did not set back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptTime {
    /// The folder.
    pub path: PathBuf,
    /// The mtime `apply` left, as the receipt records it.
    pub applied: Option<Mtime>,
    /// The mtime found when `undo` started, which the folder keeps. `None`
    /// when it could not be read or set.
    pub found: Option<Mtime>,
    /// Why it was not set back.
    pub reason: String,
}

/// Reads the mtime of every folder that `ops` change. An error refuses the
/// whole `apply`, before anything changed.
pub(crate) fn record(facts: &Facts<'_>, ops: &[Op]) -> Result<Vec<FolderTime>, FilerError> {
    let mut times = Vec::new();
    for dir in changed_folders(ops) {
        times.push(FolderTime {
            path: dir.to_path_buf(),
            before: read(facts, dir)?,
            after: None,
        });
    }
    Ok(times)
}

/// The mtimes as the steps left them; a folder that cannot be read has none.
pub(crate) fn read_after(facts: &Facts<'_>, times: &[FolderTime]) -> Vec<Option<Mtime>> {
    times.iter().map(|t| read(facts, &t.path).ok()).collect()
}

/// Fills in the mtimes after; `false` when the counts differ.
pub(crate) fn set_after(times: &mut [FolderTime], after: &[Option<Mtime>]) -> bool {
    if times.len() != after.len() {
        return false;
    }
    for (time, after) in times.iter_mut().zip(after) {
        time.after = *after;
    }
    true
}

/// Decides, before `undo` changes anything, which mtime each folder gets.
///
/// What: the mtime before `apply` when the folder still has the one `apply`
/// left, has the one before already, or `apply` did not end (`ended` is
/// false: it crashed, and the receipt has no mtime after). The folder keeps
/// the one found now, and is reported, when it changed after `apply`, or when
/// `apply` ended without reading it, since a later change cannot be told
/// then. A folder that cannot be read is reported and left alone.
/// Test: `undo_keeps_a_folder_mtime_the_user_changed_after_apply`,
/// `undo_keeps_a_folder_whose_mtime_could_not_be_read_after_apply`,
/// `undo_reports_a_folder_whose_mtime_cannot_be_read_and_leaves_it`,
/// `a_receipt_holds_the_folder_mtimes_before_the_first_step`.
pub(crate) fn decide<'r>(
    facts: &Facts<'_>,
    times: &'r [FolderTime],
    ended: bool,
    report: &mut UndoReport,
) -> Vec<(&'r FolderTime, Mtime)> {
    let mut targets = Vec::new();
    for time in times {
        let found = match read(facts, &time.path) {
            Ok(found) => found,
            Err(e) => {
                let reason = format!("its mtime cannot be read: {e}");
                report.kept_times.push(kept(time, None, reason));
                continue;
            }
        };
        let keep = match time.after {
            // #14734: `apply` ended but could not read it, so a later change
            // cannot be told from its own; never overwrite it.
            None if ended => Some("post-apply time unknown"),
            None => None,
            Some(after) if found == after || found == time.before => None,
            Some(_) => Some("its mtime changed after apply"),
        };
        match keep {
            None => targets.push((time, time.before)),
            Some(reason) => {
                report
                    .kept_times
                    .push(kept(time, Some(found), reason.into()));
                targets.push((time, found));
            }
        }
    }
    targets
}

/// Sets each folder's mtime as [`decide`] chose. Runs after the last step of
/// `undo`, since a move or a removal sets the mtime again. A folder whose
/// mtime cannot be set is reported, and the others are still set.
///
/// Test: `undo_reports_a_folder_mtime_it_cannot_set_and_sets_the_rest`.
pub(crate) fn restore(
    facts: &Facts<'_>,
    targets: Vec<(&FolderTime, Mtime)>,
    report: &mut UndoReport,
) {
    for (time, to) in targets {
        if let Err(e) = set(facts, &time.path, to) {
            let reason = format!("its mtime cannot be set: {e}");
            report.kept_times.push(kept(time, None, reason));
        }
    }
}

/// The folders that existed before the steps and whose mtime they change, in
/// the order of the steps: the parents of each move and of each new folder.
fn changed_folders(ops: &[Op]) -> Vec<&Path> {
    let made: HashSet<&Path> = ops
        .iter()
        .filter_map(|op| match op {
            Op::MakeDir { path } => Some(path.as_path()),
            Op::Move { .. } => None,
        })
        .collect();
    let mut seen = HashSet::new();
    let mut folders = Vec::new();
    for op in ops {
        let parents = match op {
            Op::MakeDir { path } => [path.parent(), None],
            Op::Move { from, to, .. } => [from.parent(), to.parent()],
        };
        for dir in parents.into_iter().flatten() {
            if !made.contains(dir) && seen.insert(dir) {
                folders.push(dir);
            }
        }
    }
    folders
}

/// Opens a folder from its granted root, following no symlink.
fn open(facts: &Facts<'_>, dir: &Path) -> Result<File, FilerError> {
    facts.check_resolved(dir)?;
    // #14734: the chain of `open_dir`, so a symlink swapped in leads nowhere.
    facts.open_dir(dir).map(File::from)
}

fn read(facts: &Facts<'_>, dir: &Path) -> Result<Mtime, FilerError> {
    let meta = open(facts, dir)?
        .metadata()
        .map_err(|e| FilerError::io(dir, e))?;
    Ok(Mtime {
        sec: meta.mtime(),
        nsec: meta.mtime_nsec(),
    })
}

/// Sets the mtime on the open folder; the access time stays as it is.
fn set(facts: &Facts<'_>, dir: &Path, to: Mtime) -> Result<(), FilerError> {
    let folder = open(facts, dir)?;
    facts
        .host
        .set_mtime(&folder, dir, to)
        .map_err(|e| FilerError::io(dir, e))
}

fn kept(time: &FolderTime, found: Option<Mtime>, reason: String) -> KeptTime {
    KeptTime {
        path: time.path.clone(),
        applied: time.after,
        found,
        reason,
    }
}
