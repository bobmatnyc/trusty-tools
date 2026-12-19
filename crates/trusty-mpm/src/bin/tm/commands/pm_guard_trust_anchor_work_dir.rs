//! The directories a command's relative writes can land in (#12419).
//!
//! Why: after a `cd`, a relative name was judged by its spelling alone, and a
//! fenced tree refuses a write under any name.
//! What: [`WorkDirs::of`] places the hook cwd and each directory the command
//! spells: a `cd`/`pushd` target, at each value its variables are assigned,
//! and the directory option of a wrapper (`env -C`, `sudo -D`). A relative
//! target is placed against the directory before it, the hook cwd (a subshell
//! may have ended) and the last wrapper's directory. [`judge_writes`] judges
//! every write as before — after a `cd` a relative path has no base, so its
//! name decides — and a literal relative one in each spelled directory too.
//! A wrapper's directory holds for its program only, so the hook cwd stays a
//! base beside no base. Every spelled directory counts for the whole command,
//! as the guard does not evaluate which branch runs. A target the command does
//! not show (`cd "$(cmd)"`, `cd -`) adds nothing.
//! Residual: a glob delete after a `cd` (`cd DIR && rm *`).
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`,
//! `a_bare_variable_in_an_anchor_working_directory_is_denied_12419`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use super::{AnchorWrite, Anchors, Placed, Resolved, dequote, has_shell_pattern, place, resolve};
use crate::commands::pm_guard_work_budget::{RESOLVE, spend};

/// Where one command's relative words can land.
pub(super) struct WorkDirs {
    /// The bases every write is judged with; `None` places no relative path.
    bases: Vec<Option<PathBuf>>,
    /// The hook cwd and every directory the command spells.
    spelled: Vec<PathBuf>,
}

impl WorkDirs {
    /// Read the directories of `writes`, run from `cwd`.
    pub(super) fn of(writes: &[AnchorWrite], cwd: Option<&Path>, home: &Path) -> Self {
        let hook: Vec<PathBuf> = cwd.map(Path::to_path_buf).into_iter().collect();
        let (mut spelled, mut at, mut program) = (hook.clone(), hook.clone(), Vec::new());
        let mut seen: HashSet<PathBuf> = spelled.iter().cloned().collect();
        let (mut moved, mut wrapped) = (false, false);
        for write in writes {
            let targets = match write {
                AnchorWrite::DirChange(targets) => {
                    moved = true;
                    targets
                }
                AnchorWrite::ProgramDir(targets) => {
                    wrapped = true;
                    targets
                }
                _ => continue,
            };
            let (mut placed, mut here) = (Vec::new(), HashSet::new());
            for target in targets {
                let from = at.iter().chain(&hook).chain(&program).map(PathBuf::as_path);
                for base in from.map(Some).chain([None]) {
                    // Each relative `cd` is read from every earlier directory.
                    spend(path_work(base) + target.len());
                    if let Placed::At(dir) = place(target, base, home, true)
                        && here.insert(dir.clone())
                    {
                        placed.push(dir);
                    }
                }
            }
            for dir in &placed {
                if seen.insert(dir.clone()) {
                    spelled.push(dir.clone());
                }
            }
            match write {
                AnchorWrite::DirChange(_) => at = placed,
                _ => program = placed,
            }
        }
        let mut bases = Vec::new();
        if !moved {
            bases.push(cwd.map(Path::to_path_buf));
        }
        if moved || wrapped {
            bases.push(None);
        }
        Self { bases, spelled }
    }

    /// The bases a relative path is placed against, `None` for no base.
    pub(super) fn bases(&self) -> impl Iterator<Item = Option<&Path>> {
        self.bases.iter().map(Option::as_deref)
    }

    /// The directories a literal relative write is judged in beside
    /// [`Self::bases`]; none when the command spells no directory.
    fn extra(&self) -> Vec<Spelled> {
        match self.bases.as_slice() {
            [Some(_)] => Vec::new(),
            _ => self.spelled.iter().filter_map(|d| Spelled::of(d)).collect(),
        }
    }
}

/// One spelled directory a relative path can start in.
struct Spelled {
    /// The directory, resolved when it resolves.
    dir: PathBuf,
    /// It does not exist yet, so a `..` after it is read by its spelling.
    missing: bool,
}

impl Spelled {
    /// `dir` settled; `None` when it runs through something that is not a
    /// directory, where no shell can go.
    fn of(dir: &Path) -> Option<Self> {
        spend(RESOLVE + path_work(Some(dir)));
        if dir
            .ancestors()
            .any(|d| d.metadata().is_ok_and(|m| !m.is_dir()))
        {
            return None;
        }
        let missing = !dir.is_dir();
        let spelled = if missing {
            fold(dir)
        } else {
            dir.to_path_buf()
        };
        let dir = match resolve(&spelled) {
            Resolved::Path(dir) => dir,
            Resolved::Unresolvable => spelled,
        };
        Some(Self { dir, missing })
    }

    /// `write` and the base that place it in this directory.
    fn place<'w>(&self, write: &'w AnchorWrite, word: &str) -> (Cow<'w, AnchorWrite>, PathBuf) {
        if !self.missing || !word.contains("..") {
            return (Cow::Borrowed(write), self.dir.clone());
        }
        let path = fold(&self.dir.join(word));
        let word = path.display().to_string();
        let write = match write {
            AnchorWrite::Into {
                names,
                dest_too,
                parents,
                ..
            } => AnchorWrite::Into {
                dest: word,
                names: names.clone(),
                dest_too: *dest_too,
                parents: *parents,
            },
            _ => AnchorWrite::Literal(word),
        };
        (Cow::Owned(write), self.dir.clone())
    }
}

/// `path` with each `.` dropped and each `..` taking the name before it.
fn fold(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The first of `writes` that `anchors` denies in any directory of `dirs`.
///
/// Test: `a_relative_write_after_a_cd_into_a_fenced_tree_is_refused_followup`,
/// `a_program_directory_keeps_the_hook_directory_judged_followup`.
pub(super) fn judge_writes(
    anchors: &Anchors,
    writes: &[AnchorWrite],
    dirs: &WorkDirs,
    home: &Path,
) -> Option<String> {
    let extra = dirs.extra();
    writes.iter().find_map(|write| {
        let in_base = dirs
            .bases()
            .find_map(|base| anchors.judge(write, base, home));
        if in_base.is_some() || extra.is_empty() {
            return in_base;
        }
        let word = relative_literal(write)?;
        extra.iter().find_map(|spelled| {
            spend(write_size(write) + path_work(Some(&spelled.dir)));
            let (write, base) = spelled.place(write, &word);
            anchors.judge(&write, Some(&base), home)
        })
    })
}

/// The units one step on `path` costs: it is copied, hashed and compared by
/// its parts.
fn path_work(path: Option<&Path>) -> usize {
    1_024 + path.map_or(0, |path| 16 * path.as_os_str().len())
}

/// The bytes a copy of `write` takes.
fn write_size(write: &AnchorWrite) -> usize {
    match write {
        AnchorWrite::Into { names, .. } => names.iter().map(|n| 32 + n.len()).sum(),
        _ => 0,
    }
}

/// The path `write` names when it is relative, with no glob or expansion.
fn relative_literal(write: &AnchorWrite) -> Option<String> {
    let word = match write {
        AnchorWrite::File(word) | AnchorWrite::Source(word) | AnchorWrite::Delete(word) => word,
        AnchorWrite::Into { dest, .. } => dest,
        _ => return None,
    };
    let word = dequote(word);
    (!word.starts_with(['/', '~']) && !has_shell_pattern(&word)).then_some(word)
}

impl Anchors {
    /// Whether a directory of `dirs` is an anchor directory (#12419 fix round).
    ///
    /// Why: `cd ~/.trusty-mpm && sed -i … $f`, or `echo x > $f` run from that
    /// directory, spells where `$f` lands; only a variable that holds an
    /// anchor path is the carve-out.
    /// What: a directory that resolves to one [`Self::is_anchor_dir`] names, or
    /// that does not resolve, is `true`.
    /// Test: `a_bare_variable_in_an_anchor_working_directory_is_denied_12419`.
    pub(super) fn work_dir_is_anchor(&self, dirs: &WorkDirs, home: &Path) -> bool {
        let home = match resolve(home) {
            Resolved::Path(home) => home,
            Resolved::Unresolvable => home.to_path_buf(),
        };
        dirs.spelled.iter().any(|dir| match resolve(dir) {
            Resolved::Path(dir) => self.is_anchor_dir(&dir, &home),
            Resolved::Unresolvable => true,
        })
    }
}
