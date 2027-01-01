//! `apply`: checks the whole plan, then does it step by step.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::FilerError;
use crate::facts::{Facts, Place, is_absent};
use crate::host::{Host, Os};
use crate::model::{Op, PLAN_FORMAT, Plan, Stamp};
use crate::names::{has_hidden_flag, is_dot_name, is_package_name, is_readme, is_skill_file};
use crate::receipt::{Failure, Journal, Receipt, StepState, known_format};
use crate::scope::Scope;
use crate::times;
use crate::view::{View, split};

/// Does what a plan says and records it in a new file at `receipt`.
///
/// Why: a plan can be old or edited, so nothing in it is trusted.
/// What: an `Err` means that no file was moved: a source changed, a path
/// leaves the scope, a name is taken, or a check has no answer. After the
/// first step the result is a receipt, and [`Receipt::failure`] says why it
/// stopped early. `receipt` is an absolute path outside the job's folders.
/// Test: `apply_refuses_a_stale_plan_whole`, `apply_refuses_a_symlink_swapped_in`,
/// `apply_stops_at_the_first_failure_and_undo_restores`.
pub fn apply(scope: &Scope, plan: &Plan, receipt: &Path) -> Result<Receipt, FilerError> {
    apply_on(&Os, scope, plan, receipt)
}

pub(crate) fn apply_on(
    host: &dyn Host,
    scope: &Scope,
    plan: &Plan,
    receipt: &Path,
) -> Result<Receipt, FilerError> {
    known_format(plan.format, PLAN_FORMAT)?;
    let facts = Facts::new(host, scope);
    check_all(&facts, &plan.ops)?;
    // #14734: read before the first step, and synced with the first line.
    let folder_times = times::record(&facts, &plan.ops)?;
    let mut journal = Journal::create(host, receipt, &plan.folders, &plan.ops, &folder_times)?;
    let mut receipt = Receipt::new(&plan.ops, folder_times);
    for (i, op) in plan.ops.iter().enumerate() {
        let (state, error) = match journal.intent(i) {
            Err(e) => (StepState::NotStarted, Some(receipt_error(&e))),
            Ok(()) => match run(&facts, op) {
                Err((state, message)) => (state, Some(message)),
                Ok(()) => (
                    StepState::Done,
                    journal.done(i).err().map(|e| receipt_error(&e)),
                ),
            },
        };
        receipt.steps[i].state = state;
        if let Some(message) = error {
            receipt.failure = Some(Failure {
                step: Some(i),
                state,
                message,
            });
            break;
        }
    }
    // #14734: as the steps left them, so `undo` can tell a later change.
    let after = times::read_after(&facts, &receipt.folder_times);
    times::set_after(&mut receipt.folder_times, &after);
    match journal.end(receipt.failure.clone(), &after) {
        // #14734: as the file says, so `undo` tells an unread mtime from a crash.
        Ok(()) => receipt.ended = true,
        Err(e) if receipt.failure.is_none() => {
            receipt.failure = Some(Failure {
                step: None,
                state: StepState::Done,
                message: receipt_error(&e),
            });
        }
        Err(_) => {}
    }
    Ok(receipt)
}

fn receipt_error(e: &std::io::Error) -> String {
    format!("the receipt file cannot be written: {e}")
}

/// Does one step. The error says what became of it.
fn run(facts: &Facts<'_>, op: &Op) -> Result<(), (StepState, String)> {
    let not_started = |e: FilerError| (StepState::NotStarted, e.to_string());
    match op {
        Op::MakeDir { path } => {
            // #14734: created in the parent held open, not by path.
            let (parent, name) = parts(path).map_err(not_started)?;
            facts.make_dir(parent, name).map_err(not_started)
        }
        Op::Move {
            from, to, stamp, ..
        } => {
            facts.move_exclusive(from, to).map_err(not_started)?;
            let changed = match facts.stamp(to) {
                Ok(now) if now == *stamp => return Ok(()),
                Ok(_) => "it changed after the check".to_string(),
                Err(e) => format!("after the move it {e}"),
            };
            match facts.move_exclusive(to, from) {
                Ok(()) => Err((
                    StepState::NotStarted,
                    format!("{} was put back: {changed}", from.display()),
                )),
                Err(e) => Err((
                    StepState::Unclear,
                    format!(
                        "{} was moved, but {changed}; putting it back failed: {e}",
                        to.display()
                    ),
                )),
            }
        }
    }
}

/// Checks every step against the disk as the earlier steps leave it.
///
/// Test: `apply_refuses_a_taken_destination`,
/// `apply_refuses_a_case_or_unicode_equal_destination`.
fn check_all(facts: &Facts<'_>, ops: &[Op]) -> Result<(), FilerError> {
    let mut view = View::default();
    // Folders that an earlier step creates, with the place they will have.
    let mut made: HashMap<PathBuf, Place> = HashMap::new();
    for op in ops {
        match op {
            Op::MakeDir { path } => {
                let (parent, name) = parts(path)?;
                if is_dot_name(name) || is_package_name(name) {
                    return Err(FilerError::refused(path, "a hidden folder or a package"));
                }
                let place = place_of(facts, &made, parent)?;
                check_free(&mut view, parent, name)?;
                view.add(parent, name, true)
                    .map_err(|e| FilerError::io(path, e))?;
                made.insert(path.clone(), place);
            }
            Op::Move {
                from, to, stamp, ..
            } => check_move(facts, &mut view, &made, from, to, stamp)?,
        }
    }
    Ok(())
}

fn check_move(
    facts: &Facts<'_>,
    view: &mut View,
    made: &HashMap<PathBuf, Place>,
    from: &Path,
    to: &Path,
    stamp: &Stamp,
) -> Result<(), FilerError> {
    let (from_dir, from_name) = parts(from)?;
    let (to_dir, to_name) = parts(to)?;
    let gone = || FilerError::stale(from, "is gone");
    // The folder first: asking for the file looks inside it.
    let source = facts
        .folder(from_dir)
        .map_err(|e| if e.is_not_found() { gone() } else { e })?;
    if is_absent(from).map_err(|e| FilerError::io(from, e))? {
        return Err(gone());
    }
    let destination = place_of(facts, made, to_dir)?;
    if source.volume != destination.volume {
        return Err(FilerError::refused(to, "on another volume than the source"));
    }
    if source.cloud != destination.cloud {
        return Err(FilerError::refused(
            to,
            "the move would cross the edge of a cloud-synced folder",
        ));
    }
    let meta = std::fs::symlink_metadata(from).map_err(|e| FilerError::io(from, e))?;
    let protected = |name: &str| is_dot_name(name) || is_readme(name) || is_skill_file(name);
    if protected(from_name) || protected(to_name) || has_hidden_flag(&meta) {
        return Err(FilerError::refused(from, "a hidden, README or skill file"));
    }
    match facts.stamp(from) {
        Ok(now) if now == *stamp => {}
        Ok(_) => return Err(FilerError::stale(from, "has other content")),
        Err(e) => return Err(FilerError::stale(from, e.to_string())),
    }
    let still_there = view
        .find(from_dir, from_name)
        .map_err(|e| FilerError::io(from, e))?
        .is_some_and(|e| e.name == from_name);
    if !still_there {
        return Err(FilerError::stale(from, "is moved by an earlier step"));
    }
    check_free(view, to_dir, to_name)?;
    view.remove(from_dir, from_name)
        .and_then(|()| view.add(to_dir, to_name, false))
        .map_err(|e| FilerError::io(to, e))
}

fn parts(path: &Path) -> Result<(&Path, &str), FilerError> {
    split(path).ok_or_else(|| FilerError::refused(path, "not a plain path"))
}

fn place_of(
    facts: &Facts<'_>,
    made: &HashMap<PathBuf, Place>,
    dir: &Path,
) -> Result<Place, FilerError> {
    match made.get(dir) {
        Some(place) => Ok(place.clone()),
        None => facts.folder(dir),
    }
}

fn check_free(view: &mut View, dir: &Path, name: &str) -> Result<(), FilerError> {
    match view.find(dir, name).map_err(|e| FilerError::io(dir, e))? {
        None => Ok(()),
        Some(entry) => Err(FilerError::Taken {
            path: dir.join(name),
            by: dir.join(entry.name),
        }),
    }
}
