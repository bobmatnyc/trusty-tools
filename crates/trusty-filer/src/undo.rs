//! `undo`: takes the finished steps of a receipt back.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::FilerError;
use crate::facts::Facts;
use crate::host::{Host, Os};
use crate::model::{Op, Stamp};
use crate::names::fold_key;
use crate::receipt::{RECEIPT_FORMAT, Receipt, Seen, Step, StepState, known_format, seen};
use crate::scope::Scope;
use crate::times::{self, KeptTime};
use crate::view::{View, split};

/// What `undo` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UndoReport {
    /// Files that are back at these paths.
    pub restored: Vec<PathBuf>,
    /// Files that an earlier undo had put back already.
    pub already_restored: Vec<PathBuf>,
    /// Folders that `apply` had created and that are gone again.
    pub removed_folders: Vec<PathBuf>,
    /// Folders that `apply` had created and that stay, with the cause. Most
    /// often they are not empty.
    pub kept_folders: Vec<Kept>,
    /// Files that stay where `apply` put them, with the cause.
    pub refused: Vec<Kept>,
    /// Folders whose mtime is not set back to the one before `apply`, most
    /// often since it changed after `apply`.
    pub kept_times: Vec<KeptTime>,
}

/// Something `undo` left alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// Where it is.
    pub path: PathBuf,
    /// Why it stays.
    pub reason: String,
}

impl UndoReport {
    /// Whether the state before `apply` is back.
    pub fn is_complete(&self) -> bool {
        self.refused.is_empty() && self.kept_folders.is_empty() && self.kept_times.is_empty()
    }
}

/// Moves the files of a receipt back, last step first.
///
/// Why: the user can take back a run, also one that stopped or crashed.
/// What: judges each file alone. One that changed since, that is gone, or
/// whose old name is taken stays and is reported; the others go back. Removes
/// a folder only when `apply` created it and it is empty. Last, sets back the
/// mtime of each folder that existed before `apply`, unless it changed after
/// `apply`. A second call finds the files in place and does nothing. Fails as
/// a whole only for a receipt of another format version.
/// Test: `undo_restores_the_tree`, `undo_refuses_an_edited_file_and_restores_the_rest`,
/// `undo_does_not_overwrite`, `undo_twice_changes_nothing`,
/// `a_second_undo_of_a_chain_moves_nothing`,
/// `undo_restores_the_mtimes_of_pre_existing_folders`,
/// `undo_keeps_a_folder_mtime_the_user_changed_after_apply`.
pub fn undo(scope: &Scope, receipt: &Receipt) -> Result<UndoReport, FilerError> {
    undo_on(&Os, scope, receipt)
}

pub(crate) fn undo_on(
    host: &dyn Host,
    scope: &Scope,
    receipt: &Receipt,
) -> Result<UndoReport, FilerError> {
    known_format(receipt.format, RECEIPT_FORMAT)?;
    let facts = Facts::new(host, scope);
    let mut view = View::default();
    let mut report = UndoReport::default();
    let chains = Chains::new(&receipt.steps);
    // #14734: decided before the first step, which sets the mtimes again.
    let mtimes = times::decide(&facts, &receipt.folder_times, receipt.ended, &mut report);
    for (i, step) in receipt.steps.iter().enumerate().rev() {
        if step.state == StepState::NotStarted {
            continue;
        }
        match &step.op {
            Op::MakeDir { path } => {
                let clear = step.state == StepState::Done;
                remove_folder(&facts, &mut view, path, clear, &mut report);
            }
            Op::Move { to, .. } if step.state == StepState::Unclear => report.refused.push(Kept {
                path: to.clone(),
                reason: "it is not clear whether the move happened".into(),
            }),
            Op::Move {
                from, to, stamp, ..
            } => match move_back(&facts, &mut view, chains.at(&facts, i), from, to, stamp) {
                Ok(true) => report.restored.push(from.clone()),
                Ok(false) => report.already_restored.push(from.clone()),
                Err(reason) => report.refused.push(Kept {
                    path: to.clone(),
                    reason,
                }),
            },
        }
    }
    // #14734: after the last step, so no later step sets an mtime again.
    times::restore(&facts, mtimes, &mut report);
    Ok(report)
}

/// What is at the destination of a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtTo {
    /// The moved file.
    Moved,
    Gone,
    Changed,
    /// An earlier step took another file away from this name. This may be that
    /// file, put back by an earlier undo.
    PerhapsEarlier,
}

/// Moves into a name that an earlier move had freed (`b/x -> c/x`, then
/// `a/x -> b/x`).
///
/// Why: after an undo the name holds its first file again. A second undo must
/// not take that file for the moved one, also when both have equal content.
/// Test: `a_second_undo_of_a_chain_moves_nothing`.
struct Chains<'a> {
    steps: &'a [Step],
    /// The step that freed a name; equal names are one.
    freed: HashMap<(&'a Path, String), usize>,
}

impl<'a> Chains<'a> {
    fn new(steps: &'a [Step]) -> Self {
        let mut freed = HashMap::new();
        for (i, step) in steps.iter().enumerate() {
            if let Op::Move { from, .. } = &step.op
                && step.state != StepState::NotStarted
                && let Some((dir, name)) = split(from)
            {
                freed.insert((dir, fold_key(name)), i);
            }
        }
        Self { steps, freed }
    }

    /// The destination and stamp of step `i`, and the earlier step that freed
    /// that destination.
    fn link(&self, i: usize) -> Option<(&'a Path, &'a Stamp, Option<usize>)> {
        let Op::Move { to, stamp, .. } = &self.steps.get(i)?.op else {
            return None;
        };
        let (dir, name) = split(to)?;
        let freed_by = self.freed.get(&(dir, fold_key(name))).copied();
        Some((to.as_path(), stamp, freed_by.filter(|k| *k < i)))
    }

    /// What is at the destination of step `i`.
    ///
    /// What: equal content is the moved file when the name was free before
    /// `apply`, or when the file that had the name is itself still where
    /// `apply` put it.
    fn at(&self, facts: &Facts<'_>, i: usize) -> AtTo {
        let Some((to, stamp, freed_by)) = self.link(i) else {
            return AtTo::Changed;
        };
        let Some(mut earlier) = freed_by else {
            return match seen(facts, to, stamp) {
                Seen::Same => AtTo::Moved,
                Seen::Absent => AtTo::Gone,
                Seen::Other => AtTo::Changed,
            };
        };
        match seen(facts, to, stamp) {
            Seen::Same => {}
            Seen::Absent => return AtTo::Gone,
            Seen::Other => return AtTo::PerhapsEarlier,
        }
        // `earlier` gets smaller at each turn.
        while let Some((to, other, freed_by)) = self.link(earlier) {
            if other != stamp {
                return AtTo::Moved;
            }
            if seen(facts, to, other) != Seen::Same {
                return AtTo::PerhapsEarlier;
            }
            match freed_by {
                Some(k) => earlier = k,
                None => return AtTo::Moved,
            }
        }
        AtTo::PerhapsEarlier
    }
}

/// `Ok(false)` when the file is back already.
fn move_back(
    facts: &Facts<'_>,
    view: &mut View,
    at_to: AtTo,
    from: &Path,
    to: &Path,
    stamp: &Stamp,
) -> Result<bool, String> {
    match at_to {
        AtTo::Moved => {}
        AtTo::Changed => return Err("it changed since, or it cannot be read".into()),
        AtTo::Gone | AtTo::PerhapsEarlier if seen(facts, from, stamp) == Seen::Same => {
            return Ok(false);
        }
        AtTo::Gone => return Err("it is gone".into()),
        AtTo::PerhapsEarlier => {
            return Err("it changed since, or it is the file that was there before apply".into());
        }
    }
    let (Some((from_dir, from_name)), Some((to_dir, to_name))) = (split(from), split(to)) else {
        return Err("not a plain path".into());
    };
    let text = |e: FilerError| e.to_string();
    facts.check_resolved(from_dir).map_err(text)?;
    if facts.place(from_dir).map_err(text)? != facts.place(to_dir).map_err(text)? {
        return Err("the old folder is now on another volume or in another synced folder".into());
    }
    let io_text = |e: io::Error| e.to_string();
    if let Some(entry) = view.find(from_dir, from_name).map_err(io_text)? {
        return Err(format!(
            "the old name is taken by {}",
            from_dir.join(entry.name).display()
        ));
    }
    facts.move_exclusive(to, from).map_err(text)?;
    view.remove(to_dir, to_name)
        .and_then(|()| view.add(from_dir, from_name, false))
        .map_err(io_text)?;
    Ok(true)
}

/// Removes a folder that `apply` created. With `clear` false it is not known
/// who created it, so it stays.
fn remove_folder(
    facts: &Facts<'_>,
    view: &mut View,
    path: &Path,
    clear: bool,
    report: &mut UndoReport,
) {
    let kept = |reason: String| Kept {
        path: path.to_path_buf(),
        reason,
    };
    let Some((parent, name)) = split(path) else {
        report.kept_folders.push(kept("not a plain path".into()));
        return;
    };
    match facts.check_resolved(path) {
        Ok(()) if clear => {}
        Ok(()) => {
            let reason = "it is not clear whether apply created it";
            report.kept_folders.push(kept(reason.into()));
            return;
        }
        // Gone already, perhaps with its parent, after an earlier undo.
        Err(e) if e.is_not_found() => return,
        Err(e) => {
            report.kept_folders.push(kept(e.to_string()));
            return;
        }
    }
    // Fails on a folder that is not empty.
    // #14734: in the parent held open, so a symlink swapped in cannot redirect it.
    match facts.remove_dir(parent, name) {
        Ok(()) => report.removed_folders.push(path.to_path_buf()),
        Err(e) => {
            report.kept_folders.push(kept(e.to_string()));
            return;
        }
    }
    // A stale name in the view can only refuse a later move, never allow one.
    let _ = view.remove(parent, name);
}
