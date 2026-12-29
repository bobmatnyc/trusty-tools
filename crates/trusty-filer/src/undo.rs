//! `undo`: takes the finished steps of a receipt back.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::FilerError;
use crate::facts::Facts;
use crate::host::{Host, Os};
use crate::model::{Op, Stamp};
use crate::receipt::{RECEIPT_FORMAT, Receipt, Seen, StepState, known_format, seen};
use crate::scope::Scope;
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
        self.refused.is_empty() && self.kept_folders.is_empty()
    }
}

/// Moves the files of a receipt back, last step first.
///
/// Why: the user can take back a run, also one that stopped or crashed.
/// What: judges each file alone. One that changed since, that is gone, or
/// whose old name is taken stays and is reported; the others go back. Removes
/// a folder only when `apply` created it and it is empty. A second call finds
/// the files in place and does nothing. Fails as a whole only for a receipt of
/// another format version.
/// Test: `undo_restores_the_tree`, `undo_refuses_an_edited_file_and_restores_the_rest`,
/// `undo_does_not_overwrite`, `undo_twice_changes_nothing`.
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
    for step in receipt.steps.iter().rev() {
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
            } => match move_back(&facts, &mut view, from, to, stamp) {
                Ok(true) => report.restored.push(from.clone()),
                Ok(false) => report.already_restored.push(from.clone()),
                Err(reason) => report.refused.push(Kept {
                    path: to.clone(),
                    reason,
                }),
            },
        }
    }
    Ok(report)
}

/// `Ok(false)` when the file is back already.
fn move_back(
    facts: &Facts<'_>,
    view: &mut View,
    from: &Path,
    to: &Path,
    stamp: &Stamp,
) -> Result<bool, String> {
    match seen(facts, to, stamp) {
        Seen::Same => {}
        Seen::Absent if seen(facts, from, stamp) == Seen::Same => return Ok(false),
        Seen::Absent => return Err("it is gone".into()),
        Seen::Other => return Err("it changed since, or it cannot be read".into()),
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
    // `remove_dir` fails on a folder that is not empty.
    match std::fs::remove_dir(path) {
        Ok(()) => report.removed_folders.push(path.to_path_buf()),
        Err(e) => {
            report.kept_folders.push(kept(e.to_string()));
            return;
        }
    }
    // A stale name in the view can only refuse a later move, never allow one.
    let _ = view.remove(parent, name);
}
