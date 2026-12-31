//! The receipt: what `apply` did, on disk before and after every step.
//!
//! Why: a crash must not leave the user guessing. The file is appended line by
//! line, since rewriting it at every step would cost a large plan the square
//! of its size.
//! What: line 1 holds the format version, all steps and the mtimes of the
//! folders they change. Then follow `intent` and `done` per step and one
//! `end`, with the folder mtimes after. The first and the last line are synced
//! to disk. The others reach the operating system at once, which a crash of
//! the process survives; after a power loss the files themselves show what
//! happened, or the step is unclear.
//! Test: `a_crash_after_the_move_is_read_as_done`,
//! `a_crash_before_the_move_is_read_as_not_started`.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::FilerError;
use crate::facts::{Facts, is_absent};
use crate::host::{Host, Os};
use crate::model::{Op, Stamp, within_any};
use crate::scope::{Scope, resolve_local};
use crate::times::{FolderTime, Mtime, set_after};

/// The format version of [`Receipt`] and of its file.
pub const RECEIPT_FORMAT: u32 = 1;

/// What `apply` did.
///
/// Test: `apply_stops_at_the_first_failure_and_undo_restores`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Receipt {
    /// [`RECEIPT_FORMAT`] when this version of the library made it.
    pub format: u32,
    /// Every step of the plan, in order.
    pub steps: Vec<Step>,
    /// Why `apply` stopped early. `None` also when it crashed.
    pub failure: Option<Failure>,
    /// The folders whose mtime `apply` changes, for `undo` to set back.
    // #14734: recorded before the first step, so a crash leaves them too.
    #[serde(default)]
    pub folder_times: Vec<FolderTime>,
    /// Whether the file has its `end` line, written after the last step.
    /// Without it `apply` did not finish, and `undo` sets a folder with no
    /// mtime after back to the one before; with it, that mtime is unknown
    /// and the folder keeps its own.
    // #14734: the file format is unchanged; the `end` line was always there.
    #[serde(default)]
    pub ended: bool,
}

/// One step and what became of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// The step as planned.
    pub op: Op,
    /// What became of it.
    pub state: StepState,
}

/// What became of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepState {
    /// It changed nothing.
    NotStarted,
    /// It happened.
    Done,
    /// The files do not show whether it happened. `undo` leaves it alone.
    Unclear,
}

/// Why `apply` stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The step, counted from 0; `None` when only the receipt file failed.
    pub step: Option<usize>,
    /// What became of that step.
    pub state: StepState,
    /// The cause.
    pub message: String,
}

impl Receipt {
    pub(crate) fn new(ops: &[Op], folder_times: Vec<FolderTime>) -> Self {
        Self {
            format: RECEIPT_FORMAT,
            steps: ops
                .iter()
                .map(|op| Step {
                    op: op.clone(),
                    state: StepState::NotStarted,
                })
                .collect(),
            failure: None,
            folder_times,
            ended: false,
        }
    }

    /// The steps that happened.
    pub fn finished(&self) -> impl Iterator<Item = &Op> {
        self.steps
            .iter()
            .filter(|s| s.state == StepState::Done)
            .map(|s| &s.op)
    }

    /// Whether every step happened.
    pub fn is_complete(&self) -> bool {
        self.failure.is_none() && self.steps.iter().all(|s| s.state == StepState::Done)
    }

    /// Reads a receipt file, also one that a crash cut short.
    ///
    /// What: a step without a `done` line is settled by the files: the content
    /// is at the source, or it is at the destination. Only paths in `scope`
    /// are looked at.
    /// Test: `a_crash_after_the_move_is_read_as_done`, `a_torn_last_line_is_ignored`,
    /// `a_damaged_receipt_is_refused`.
    pub fn load(scope: &Scope, path: &Path) -> Result<Self, FilerError> {
        Self::load_on(&Os, scope, path)
    }

    pub(crate) fn load_on(host: &dyn Host, scope: &Scope, path: &Path) -> Result<Self, FilerError> {
        let text = std::fs::read_to_string(resolve_local(host, path)?)
            .map_err(|e| FilerError::io(path, e))?;
        let damaged = |reason: String| FilerError::ReceiptDamaged {
            path: path.to_path_buf(),
            reason,
        };
        // A last line without its newline was cut short by a crash.
        let mut lines = text.split_inclusive('\n').filter(|l| l.ends_with('\n'));
        let first = lines
            .next()
            .ok_or_else(|| damaged("it has no complete first line".into()))?;
        check_format(first).map_err(damaged)??;
        let Line::Start {
            ops, folder_times, ..
        } = serde_json::from_str::<Line<'_>>(first).map_err(|e| damaged(e.to_string()))?
        else {
            return Err(damaged("the first line is not a start".into()));
        };
        let mut receipt = Self::new(&ops, folder_times.into_owned());
        let mut intent = vec![false; ops.len()];
        for line in lines {
            let unknown = |step: usize| damaged(format!("it has no step {step}"));
            match serde_json::from_str::<Line<'_>>(line).map_err(|e| damaged(e.to_string()))? {
                Line::Start { .. } => return Err(damaged("it starts twice".into())),
                Line::Intent { step } => {
                    *intent.get_mut(step).ok_or_else(|| unknown(step))? = true;
                }
                Line::Done { step } => {
                    receipt
                        .steps
                        .get_mut(step)
                        .ok_or_else(|| unknown(step))?
                        .state = StepState::Done;
                }
                Line::End { failure, after } => {
                    if !set_after(&mut receipt.folder_times, &after) {
                        return Err(damaged("its folder mtimes do not match its folders".into()));
                    }
                    if let Some(Failure {
                        step: Some(step),
                        state,
                        ..
                    }) = &failure
                    {
                        receipt
                            .steps
                            .get_mut(*step)
                            .ok_or_else(|| unknown(*step))?
                            .state = *state;
                    }
                    receipt.failure = failure;
                    receipt.ended = true;
                }
            }
        }
        if !receipt.ended {
            let facts = Facts::new(host, scope);
            // Steps run in order, so one before a step that ran was not left out.
            // Test: `a_chain_without_its_intent_lines_is_not_complete_after_undo`.
            let mut later_ran = false;
            for (step, intent) in receipt.steps.iter_mut().zip(intent).rev() {
                if step.state != StepState::Done {
                    step.state = settle(&facts, &step.op, intent);
                }
                if later_ran && step.state == StepState::NotStarted {
                    step.state = StepState::Unclear;
                }
                later_ran |= intent || step.state == StepState::Done;
            }
        }
        Ok(receipt)
    }
}

/// Outer error: unreadable. Inner error: another version.
fn check_format(line: &str) -> Result<Result<(), FilerError>, String> {
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let Format { format } = serde_json::from_str(line).map_err(|e| e.to_string())?;
    Ok(known_format(format, RECEIPT_FORMAT))
}

pub(crate) fn known_format(found: u32, expected: u32) -> Result<(), FilerError> {
    if found == expected {
        Ok(())
    } else {
        Err(FilerError::Format { found, expected })
    }
}

/// What the files say about a step that has no `done` line.
///
/// Why: a power loss can take the `intent` line of a step that happened.
/// What: `NotStarted` only when the files show it: the source is as planned, or
/// the folder is not there. What fits neither answer is `Unclear`.
/// Test: `a_move_without_its_intent_line_is_not_called_not_started`,
/// `a_folder_without_its_intent_line_is_unclear_and_kept`.
fn settle(facts: &Facts<'_>, op: &Op, intent: bool) -> StepState {
    match op {
        Op::MakeDir { path } => match facts.check_resolved(path) {
            Ok(()) if intent && path.is_dir() => StepState::Done,
            Err(e) if e.is_not_found() => StepState::NotStarted,
            _ => StepState::Unclear,
        },
        Op::Move {
            from, to, stamp, ..
        } => match (seen(facts, from, stamp), seen(facts, to, stamp)) {
            (Seen::Absent, Seen::Same) => StepState::Done,
            (Seen::Same, Seen::Absent) => StepState::NotStarted,
            // Equal content at `to` can be another file; nothing left `from`.
            (Seen::Same, _) if !intent => StepState::NotStarted,
            _ => StepState::Unclear,
        },
    }
}

/// What is at a path, compared with a planned file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    Absent,
    Same,
    /// Something else, or it could not be looked at.
    Other,
}

pub(crate) fn seen(facts: &Facts<'_>, path: &Path, stamp: &Stamp) -> Seen {
    let Some(parent) = path.parent() else {
        return Seen::Other;
    };
    match facts.check_resolved(parent) {
        Ok(()) => {}
        Err(e) if e.is_not_found() => return Seen::Absent,
        Err(_) => return Seen::Other,
    }
    match is_absent(path) {
        Ok(true) => Seen::Absent,
        Ok(false) if facts.stamp(path).is_ok_and(|s| s == *stamp) => Seen::Same,
        _ => Seen::Other,
    }
}

/// One line of the receipt file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
enum Line<'a> {
    Start {
        format: u32,
        ops: Cow<'a, [Op]>,
        #[serde(default)]
        folder_times: Cow<'a, [FolderTime]>,
    },
    Intent {
        step: usize,
    },
    Done {
        step: usize,
    },
    End {
        failure: Option<Failure>,
        /// The folder mtimes after the steps, in the order of `folder_times`.
        #[serde(default)]
        after: Cow<'a, [Option<Mtime>]>,
    },
}

/// The receipt file while `apply` runs.
pub(crate) struct Journal<'a> {
    host: &'a dyn Host,
    file: File,
    /// The length of the complete lines.
    good: u64,
}

impl<'a> Journal<'a> {
    /// Creates the file with all steps in it. Refuses an existing file and a
    /// place in the job's folders, where the next plan would sort the receipt.
    pub(crate) fn create(
        host: &'a dyn Host,
        path: &Path,
        folders: &[PathBuf],
        ops: &[Op],
        folder_times: &[FolderTime],
    ) -> Result<Self, FilerError> {
        let refuse = |reason: &str| FilerError::ReceiptLocation {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        };
        let parent = path
            .parent()
            .filter(|p| p.is_absolute())
            .ok_or_else(|| refuse("not an absolute path"))?;
        let parent = resolve_local(host, parent)?;
        if within_any(&parent, folders) {
            return Err(refuse("it lies in a folder of the job"));
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => refuse("the file exists"),
                _ => FilerError::io(path, e),
            })?;
        let mut journal = Self {
            host,
            file,
            good: 0,
        };
        journal
            .write(&Line::Start {
                format: RECEIPT_FORMAT,
                ops: Cow::Borrowed(ops),
                folder_times: Cow::Borrowed(folder_times),
            })
            .and_then(|()| journal.file.sync_all())
            .and_then(|()| File::open(&parent)?.sync_all())
            .map_err(|e| FilerError::io(path, e))?;
        Ok(journal)
    }

    pub(crate) fn intent(&mut self, step: usize) -> io::Result<()> {
        self.write(&Line::Intent { step })
    }

    pub(crate) fn done(&mut self, step: usize) -> io::Result<()> {
        self.write(&Line::Done { step })
    }

    pub(crate) fn end(
        &mut self,
        failure: Option<Failure>,
        after: &[Option<Mtime>],
    ) -> io::Result<()> {
        self.write(&Line::End {
            failure,
            after: Cow::Borrowed(after),
        })?;
        self.file.sync_all()
    }

    /// Writes one line after the last complete one.
    ///
    /// Why: a full disk can leave half a line, and the next line joined to it
    /// would make the whole receipt unreadable.
    /// Test: `a_failed_journal_write_leaves_a_receipt_that_loads`.
    fn write(&mut self, line: &Line<'_>) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(line)?;
        bytes.push(b'\n');
        self.file.set_len(self.good)?;
        self.file.seek(SeekFrom::Start(self.good))?;
        self.host.append(&mut self.file, &bytes)?;
        self.good += bytes.len() as u64;
        Ok(())
    }
}
