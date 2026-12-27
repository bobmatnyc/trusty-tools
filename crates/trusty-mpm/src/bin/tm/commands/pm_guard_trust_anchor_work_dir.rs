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
//! Whether a variable or a glob may name an anchor ([`Anchors::work_dir_is_anchor`])
//! is asked of the directories one `cd` after another reaches: a `cd ..` placed
//! against a directory the command has left would name one nothing runs in.
//! A wrapper's directory holds for its program only, so the hook cwd stays a
//! base beside no base; where the guard reads every value of every wrapper's
//! directory, a literal path is placed in each of them and needs no judgement
//! by name. Every spelled directory counts for the whole command, as the guard
//! does not evaluate which branch runs. A target the command does not show
//! (`cd "$(cmd)"`, `cd -`), or one with more readings than the limit, adds
//! nothing.
//! #13972: after code the guard does not read ([`AnchorWrite::Unseen`]) the
//! working directory is unknown, so a write that starts in it — a relative
//! path, `~+/…`, `~-/…`, or an expansion other than `$HOME` — cannot be
//! placed and is refused ([`starts_in_cwd`]; Architect ruling 12-22 04:00Z,
//! AC1, AC2, AC6). Every sourced file is such code (`unseen_dir.rs`; ruling
//! D-13972h1). Ruling 12-22 04:19Z: only the writes after the unseen code
//! are judged so. Fix round (Architect ruling 12-21 19:36Z): a wrapper's
//! directory read in full, with every value rooted outside the working
//! directory, still places the writes its own program makes.
//! Residual: a glob delete after a `cd` (`cd DIR && rm *`).
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`,
//! `a_bare_variable_in_an_anchor_working_directory_is_denied_12419`.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use super::{AnchorWrite, Anchors, Placed, Resolved, dequote, has_shell_pattern, place, resolve};
use crate::commands::pm_guard_bash::anchor_verbs::{Assigned, names_read_past, opaque_dest};
use crate::commands::pm_guard_bash::body_reading::reads_bodies;
use crate::commands::pm_guard_work_budget::{RESOLVE, spend};

/// How a directory follows from the command.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Reach {
    /// Placed against the hook cwd after another `cd`, as a subshell may have
    /// ended: no `cd` after another reaches it.
    Aside,
    /// Reached through a variable's value or a wrapper's option.
    Read,
    /// Reached by one `cd` after another, as written.
    Written,
}

/// Where one command's relative words can land.
pub(super) struct WorkDirs {
    /// The bases every write is judged with; `None` places no relative path.
    bases: Vec<Option<PathBuf>>,
    /// The hook cwd and every directory the command spells.
    spelled: Vec<PathBuf>,
    /// Those of `spelled` that are not [`Reach::Aside`].
    reached: Vec<(PathBuf, Reach)>,
    /// No `cd`, and each value of each wrapper's directory is spelled: a
    /// literal relative path lands in the hook cwd or in one of `spelled`.
    shown: bool,
    /// #13972: code the guard does not read may have changed directory.
    unseen: bool,
    /// #13972: every wrapper directory is read in full, and no value of one
    /// starts in the working directory.
    programs_placed: bool,
    /// #13972: the `None` base is there only for [`Self::unseen`], so a write
    /// before the unseen code is judged without it.
    none_for_unseen: bool,
}

impl WorkDirs {
    /// Read the directories of `writes`, run from `cwd`.
    pub(super) fn of(writes: &[AnchorWrite], cwd: Option<&Path>, home: &Path) -> Self {
        let hook: Vec<(PathBuf, Reach)> = cwd
            .map(|dir| (dir.to_path_buf(), Reach::Written))
            .into_iter()
            .collect();
        let (mut spelled, mut reached) = (Vec::new(), Vec::new());
        let (mut seen, mut seen_reached) = (HashSet::new(), HashSet::new());
        let mut record = |placed: &[(PathBuf, Reach)]| {
            for (dir, reach) in placed {
                if seen.insert(dir.clone()) {
                    spelled.push(dir.clone());
                }
                if *reach > Reach::Aside && seen_reached.insert((dir.clone(), *reach)) {
                    reached.push((dir.clone(), *reach));
                }
            }
        };
        record(&hook);
        let (mut at, mut program) = (hook, Vec::new());
        let (mut moved, mut wrapped, mut unknown, mut unseen) = (false, false, false, false);
        let mut programs_placed = true;
        for write in writes {
            match write {
                AnchorWrite::DirChange(targets) => {
                    moved = true;
                    at = targets_placed(targets, &at, &program, cwd, home, false);
                    record(&at);
                }
                AnchorWrite::ProgramDir { dirs, unread, .. } => {
                    wrapped = true;
                    program = targets_placed(dirs, &at, &program, cwd, home, true);
                    // One value that is read does not stand for the others.
                    let unplaced = *unread || program.is_empty() || holds_unplaced(dirs, home);
                    unknown |= unplaced;
                    // #13972: a value read against the working directory moves with it.
                    let mut readings = dirs.iter().skip(usize::from(dirs.len() > 1));
                    programs_placed &= !unplaced && !readings.any(|d| word_in_cwd(&dequote(d)));
                    record(&program);
                }
                // #13972: unseen code may have changed directory.
                AnchorWrite::Unseen => unseen = true,
                _ => {}
            }
        }
        let mut bases = Vec::new();
        if !moved {
            bases.push(cwd.map(Path::to_path_buf));
        }
        if moved || wrapped || unseen {
            bases.push(None);
        }
        Self {
            bases,
            spelled,
            reached,
            shown: !moved && !unknown && cwd.is_some(),
            unseen,
            programs_placed,
            none_for_unseen: unseen && !moved && !wrapped && cwd.is_some(),
        }
    }

    /// The bases a relative path is placed against, `None` for no base.
    pub(super) fn bases(&self) -> impl Iterator<Item = Option<&Path>> {
        self.bases.iter().map(Option::as_deref)
    }

    /// Every directory the command spells, with a body read (#14108); else none.
    pub(super) fn in_bodies(&self) -> &[PathBuf] {
        if reads_bodies() { &self.spelled } else { &[] }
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

/// Whether a reading of a wrapper's directory, which `dirs` holds after the
/// word as written, names no one directory (a glob, `~user`).
fn holds_unplaced(dirs: &[String], home: &Path) -> bool {
    let placed = |dir: &String| matches!(place(dir, Some(home), home, true), Placed::At(_));
    !dirs.iter().skip(1).all(placed)
}

/// The directories `targets` names after `at`: the first is the operand as
/// written, the others its readings. `wrapper` is a program's directory, which
/// the one before it, in `program`, can hold.
fn targets_placed(
    targets: &[String],
    at: &[(PathBuf, Reach)],
    program: &[(PathBuf, Reach)],
    cwd: Option<&Path>,
    home: &Path,
    wrapper: bool,
) -> Vec<(PathBuf, Reach)> {
    let mut out: Vec<(PathBuf, Reach)> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for (i, target) in targets.iter().enumerate() {
        let most = if i == 0 && !wrapper {
            Reach::Written
        } else {
            Reach::Read
        };
        let after = at.iter().map(|(dir, reach)| (Some(dir.as_path()), *reach));
        let hook = cwd.map(|dir| (Some(dir), Reach::Aside));
        let outer = program.iter().map(|(dir, reach)| {
            let reach = if wrapper { *reach } else { Reach::Aside };
            (Some(dir.as_path()), reach)
        });
        let rooted = [(None, Reach::Written)];
        for (base, reach) in after.chain(hook).chain(outer).chain(rooted) {
            // Each relative `cd` is read from every earlier directory.
            spend(path_work(base) + target.len());
            let Placed::At(dir) = place(target, base, home, true) else {
                continue;
            };
            let reach = reach.min(most);
            match index.get(&dir).and_then(|at| out.get_mut(*at)) {
                Some((_, known)) => *known = reach.max(*known),
                None => {
                    index.insert(dir.clone(), out.len());
                    out.push((dir, reach));
                }
            }
        }
    }
    out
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
        // #13887: disk reads, off the text clock.
        let (through_file, missing) = crate::commands::pm_guard_text_clock::outside(|| {
            let through_file = dir
                .ancestors()
                .any(|d| d.metadata().is_ok_and(|m| !m.is_dir()));
            (through_file, !dir.is_dir())
        });
        if through_file {
            return None;
        }
        let spelled = if missing {
            walk(Path::new("/"), dir)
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
        // A path that fits another of the directories, or a link's target read
        // from the link's own name, can run through a name that is none here.
        let unread = || matches!(resolve(&self.dir.join(word)), Resolved::Unresolvable);
        if !word.contains("..") || !(self.missing || unread()) {
            return (Cow::Borrowed(write), self.dir.clone());
        }
        let path = walk(&self.dir, Path::new(word));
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

/// Where `path` leads from `from`: each name is followed through the
/// filesystem as far as it exists, and a `..` after one that does not exist, or
/// is no directory, takes that name back.
fn walk(from: &Path, path: &Path) -> PathBuf {
    let mut out = from.to_path_buf();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => {
                out.push(part);
                spend(RESOLVE + path_work(Some(&out)));
                // #13887: a disk read, off the text clock.
                if let Ok(real) =
                    crate::commands::pm_guard_text_clock::outside(|| out.canonicalize())
                {
                    out = real;
                }
            }
        }
    }
    out
}

/// The first of `writes` that `anchors` denies in any directory of `dirs`.
///
/// What: a literal relative write is judged with no base only when the
/// command's directories are not all shown. #13972 fix round: after unseen
/// code, only a write the wrapped program makes ([`by_program`]) counts them
/// shown, and every other write that [`starts_in_cwd`] is refused (#13972).
/// Ruling 04:19Z: only a write after the [`AnchorWrite::Unseen`] mark; one
/// before it is judged as with no unseen code.
/// #14108: with a body read, no write is refused for want of a directory, so a
/// pattern word is placed in each spelled one too; a glob delete after a `cd`
/// stays the module doc's residual.
/// Test: `a_relative_write_after_a_cd_into_a_fenced_tree_is_refused_followup`,
/// `a_program_directory_keeps_the_hook_directory_judged_followup`,
/// `a_wrapper_directory_places_only_its_own_program_after_unseen_code_13972`,
/// `a_write_before_unseen_code_keeps_its_verdict_13972`.
pub(super) fn judge_writes(
    anchors: &Anchors,
    writes: &[AnchorWrite],
    dirs: &WorkDirs,
    home: &Path,
) -> Option<String> {
    let extra = dirs.extra();
    let programs = by_program(writes);
    let afters = after_unseen(writes);
    let marks = programs.into_iter().zip(afters);
    let assigned = OnceCell::new();
    writes
        .iter()
        .zip(marks)
        .find_map(|(write, (program, after))| {
            // #13972 ruling 04:19Z: only a write after the unseen code.
            let unseen = dirs.unseen && after;
            // #13972: after unseen code, a write that starts in the working
            // directory cannot be placed, unless a wrapper placed its program.
            if unseen
                && !(program && dirs.programs_placed)
                && let Some(word) = starts_in_cwd(write)
                && let Some(reason) = unseen_refusal(anchors, &word, &assigned)
            {
                return Some(reason);
            }
            let literal = relative_literal(write);
            let shown = dirs.shown && (program || !unseen);
            let in_base = dirs
                .bases()
                .filter(|base| base.is_some() || !dirs.none_for_unseen || unseen)
                .filter(|base| base.is_some() || literal.is_none() || !shown)
                .find_map(|base| anchors.judge(write, base, home));
            if in_base.is_some() || extra.is_empty() {
                return in_base;
            }
            let Some(word) = literal else {
                if !reads_bodies() || matches!(write, AnchorWrite::Delete(_)) {
                    return None;
                }
                return extra.iter().find_map(|spelled| {
                    spend(write_size(write) + path_work(Some(&spelled.dir)));
                    anchors.judge(write, Some(&spelled.dir), home)
                });
            };
            extra.iter().find_map(|spelled| {
                spend(write_size(write) + path_work(Some(&spelled.dir)));
                let (write, base) = spelled.place(write, &word);
                anchors.judge(&write, Some(&base), home)
            })
        })
}

/// The word of `write` that starts in the shell's working directory, if any
/// (#13972).
///
/// Why: after code the guard does not read, that directory is unknown, so
/// `. ./x.sh; tee zzz.txt` cannot be placed (AC1).
/// What: the destination, source or deleted word, unquoted, when
/// [`word_in_cwd`] holds; `None` for an edit tool's literal path and for a
/// write that only names a directory.
/// Test: `a_relative_write_after_a_sourced_cd_is_refused_13972`,
/// `a_tilde_plus_write_after_a_sourced_cd_is_refused_13972`.
fn starts_in_cwd(write: &AnchorWrite) -> Option<String> {
    let word = match write {
        AnchorWrite::File(word)
        | AnchorWrite::Source(word)
        | AnchorWrite::Delete(word)
        | AnchorWrite::IntoUnnamed(word) => word,
        AnchorWrite::Into { dest, .. } => dest,
        _ => return None,
    };
    let word = dequote(word);
    word_in_cwd(&word).then_some(word)
}

/// Whether the shell word `word` (unquoted) names a path read from the
/// working directory (#13972).
///
/// What: `true` for a relative path, a glob, `~+` and `~-` (the working and
/// the previous working directory), and any word led by an expansion but
/// `$HOME` / `${HOME}`. `false` for an absolute path, `~`, `~/…` and `~user`,
/// whose rules stay as they are (AC3). A separate predicate from
/// `is_tilde_home`, which this does not widen.
/// Test: `a_tilde_plus_write_after_a_sourced_cd_is_refused_13972`,
/// `a_tilde_minus_write_after_a_sourced_cd_is_refused_13972`.
fn word_in_cwd(word: &str) -> bool {
    if let Some(rest) = word.strip_prefix('~') {
        return rest.starts_with(['+', '-']);
    }
    if word.starts_with('/') {
        return false;
    }
    let first = word.split_once('/').map_or(word, |(first, _)| first);
    !matches!(first, "$HOME" | "${HOME}")
}

/// The refusal for `word`, which starts in the working directory after
/// unseen code, or `None` when its values decide (#13972 fix round 2).
///
/// Why: `eval 'F=$(mktemp); echo x > "$F"'` is a temp-file write (#12322),
/// and `eval 'mktemp() {…}'; F=$(mktemp); …` owes the #12322 reason.
/// What: with unseen code that leaves every name as read
/// ([`names_read_past`]), a variable whose every value the guard reads is
/// judged by those values, each a write of its own that this rule judges
/// again; one it cannot read gets the #12322 refusal. Any other word, or a
/// call with no command text, gets [`unseen_cwd_reason`].
/// Test: `a_resolved_variable_after_a_read_eval_is_judged_by_its_values_13972`.
fn unseen_refusal(anchors: &Anchors, word: &str, assigned: &OnceCell<Assigned>) -> Option<String> {
    let command = anchors.command.as_deref();
    let Some(command) = command.filter(|c| word.starts_with('$') && names_read_past(c)) else {
        return Some(unseen_cwd_reason(word));
    };
    if assigned
        .get_or_init(|| Assigned::of(command))
        .resolves(word)
    {
        return None;
    }
    Some(opaque_dest(command).unwrap_or_else(|| unseen_cwd_reason(word)))
}

/// The deny for a write that starts in a working directory unseen code may
/// have moved (#13972). It names the simple way round (ruling D-13972h1).
/// Test: `the_refusal_after_a_source_names_the_way_round_13972`.
fn unseen_cwd_reason(target: &str) -> String {
    format!(
        "Trust-anchor write denied (#13972): `{target}` starts in the working directory, and \
         code the guard does not read (a sourced file, a trap or alias body, `eval`, or zsh \
         glob-qualifier code) may change that directory first. Use a literal absolute path, or run \
         the write in its own command, which keeps no variable that code set. {}",
        super::REMEDY
    )
}

/// #13972 ruling 04:19Z: for each of `writes`, whether an
/// [`AnchorWrite::Unseen`] mark comes before it.
fn after_unseen(writes: &[AnchorWrite]) -> Vec<bool> {
    let mut past = false;
    writes
        .iter()
        .map(|write| {
            let after = past;
            past |= matches!(write, AnchorWrite::Unseen);
            after
        })
        .collect()
}

/// #13972 fix round: for each of `writes`, whether the program a wrapper's
/// directory runs makes it, as [`AnchorWrite::ProgramDir`] counts them.
fn by_program(writes: &[AnchorWrite]) -> Vec<bool> {
    let mut left = 0;
    writes
        .iter()
        .map(|write| match write {
            AnchorWrite::ProgramDir { program, .. } => {
                left = *program;
                false
            }
            // #13972: the mark is no write of a program.
            AnchorWrite::Unseen => false,
            _ if left > 0 => {
                left -= 1;
                true
            }
            _ => false,
        })
        .collect()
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

/// An anchor directory the command's relative words can land in.
pub(super) struct AnchoredDir {
    /// One such directory is the hook cwd or written out in the command.
    written: bool,
    /// The command's assignments, read when a word first asks.
    assigned: OnceCell<Assigned>,
}

impl Anchors {
    /// Whether `word`, not rooted itself, is refused as landing in the anchor
    /// directory the command works in.
    ///
    /// Why: `D=~/.trusty-tools/x; cd $D; echo a > $O` was refused for an `O`
    /// the command assigns `/tmp/out`.
    /// What: `true` with an anchor directory written out. With one read through
    /// a variable or a wrapper only, a variable whose every value the guard
    /// reads is excepted: each value is judged as a write of its own.
    /// Test: `a_resolved_variable_after_a_read_cd_is_judged_by_its_values_followup`.
    pub(super) fn lands_in_anchor_dir(&self, word: &str) -> bool {
        let Some(dir) = &self.anchored_work_dir else {
            return false;
        };
        let Some(command) = self.command.as_deref().filter(|_| !dir.written) else {
            return true;
        };
        let assigned = dir.assigned.get_or_init(|| Assigned::of(command));
        !assigned.resolves(word)
    }

    /// The anchor directory one `cd` after another reaches, if any (#12419
    /// fix round).
    ///
    /// Why: `cd ~/.trusty-mpm && sed -i … $f`, or `echo x > $f` run from that
    /// directory, spells where `$f` lands; only a variable that holds an
    /// anchor path is the carve-out.
    /// What: a directory that resolves to one [`Self::is_anchor_dir`] names is
    /// one, and so is one the command writes out that does not resolve; one
    /// read through a variable or a wrapper is followed as far as it exists.
    /// Test: `a_bare_variable_in_an_anchor_working_directory_is_denied_12419`.
    pub(super) fn work_dir_is_anchor(&self, dirs: &WorkDirs, home: &Path) -> Option<AnchoredDir> {
        let home = match resolve(home) {
            Resolved::Path(home) => home,
            Resolved::Unresolvable => home.to_path_buf(),
        };
        let anchored = dirs.reached.iter().filter(|(dir, reach)| {
            let mut to = resolve(dir);
            if matches!(to, Resolved::Unresolvable) && *reach < Reach::Written {
                to = resolve(&walk(Path::new("/"), dir));
            }
            match to {
                Resolved::Path(dir) => self.is_anchor_dir(&dir, &home),
                Resolved::Unresolvable => true,
            }
        });
        let reach = anchored.map(|(_, reach)| *reach).max()?;
        Some(AnchoredDir {
            written: reach == Reach::Written,
            assigned: OnceCell::new(),
        })
    }
}
