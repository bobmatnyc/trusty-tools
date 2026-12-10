//! The trust-anchor judgment for a write target spelled with a glob or an
//! expansion (#12419).
//!
//! Why: the #8878 name rule refused every such target, because a pattern
//! file name could spell any name. In one week 90% of the floor's refusals
//! were throwaway files (`> $T`, `> /tmp/x/$n.json`) that no anchor is near.
//! What: [`Anchors::judge_word`] judges a word with no glob or expansion as
//! before. A word with one is judged by its literal directory, the part before
//! the segment holding the first glob or expansion, as `judge_delete` judges a
//! delete operand. A directory that resolves is denied when it is an anchor, a
//! directory above one or inside a fenced tree; a `.claude` directory is
//! denied when the pattern could spell a settings file name; and the rest of
//! the word is judged by name when the pattern sits in a directory segment. A
//! directory the guard cannot place (an expansion first, a relative path after
//! a `cd`, `~user`) is judged by the names the word spells
//! ([`Anchors::could_be_unplaced`]).
//! #12419 fix round: when the directory such a word lands in is spelled — the
//! hook cwd, or a `cd`/`pushd` target — and is an anchor directory
//! ([`Anchors::work_dir_is_anchor`]), a word not rooted at `/`, `~` or
//! `$HOME` is refused outright.
//! A variable the same command assigns is also judged at each value it is
//! assigned (`pm_guard_bash/assigned_dest.rs`); a value the guard cannot read
//! literally keeps the judgment above, and #12322 refuses the PM's write whose
//! destination starts with one (`pm_guard_bash/assigned_sources.rs`).
//! Test: `a_variable_or_glob_target_outside_every_anchor_is_allowed_12419`,
//! `a_pattern_target_in_an_anchor_directory_is_still_denied_12419`.

use std::path::{Path, PathBuf};

use super::egress::{CLAUDE_DIR, SETTINGS_NAMES, literal_parent, name_could_be, pattern_at};
use super::names::{Tok, could_name_table, tokens};
use super::{
    AnchorWrite, Anchors, Placed, Resolved, anchor_reason, has_shell_pattern, place, resolve,
    starts_with_ci, unresolvable_reason,
};

impl Anchors {
    /// The deny for one written or moved word, or `None`.
    ///
    /// Why/What: see the module doc. Under the question-table rule (#9815)
    /// every word keeps the #8878 path, whose name rule reads patterns itself.
    /// Test: `a_variable_or_glob_target_outside_every_anchor_is_allowed_12419`,
    /// `a_pattern_target_in_an_anchor_directory_is_still_denied_12419`.
    pub(super) fn judge_word(
        &self,
        word: &str,
        base: Option<&Path>,
        home: &Path,
    ) -> Option<String> {
        let at = match pattern_at(word) {
            Some(at) if self.table_names.is_none() => at,
            _ => return self.judge_placed(word, place(word, base, home, true)),
        };
        // #12419 fix round: a bare variable or glob lands in the working
        // directory; a spelled anchor directory there is not the carve-out.
        if self.anchored_work_dir && from_work_dir(word) {
            return Some(anchor_reason(word));
        }
        // #12419: the literal directory decides, not the expansion.
        let (parent, rest) = match literal_parent(word, at) {
            Some(parent) => (parent, word[parent.len()..].trim_start_matches('/')),
            // A glob in the first segment writes an entry of the cwd.
            None if !word[at..].starts_with(['$', '`']) => (".", word),
            None => return self.unplaced_verdict(word),
        };
        let Placed::At(path) = place(parent, base, home, true) else {
            return self.unplaced_verdict(word);
        };
        let dir = match resolve(&path) {
            Resolved::Path(dir) => dir,
            Resolved::Unresolvable => return Some(unresolvable_reason(word)),
        };
        let above = self.guarded.iter().any(|g| starts_with_ci(g, &dir));
        let fenced = self.fence.iter().any(|f| starts_with_ci(&dir, f));
        if above || fenced {
            return Some(anchor_reason(word));
        }
        let last = rest
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(rest);
        // #12419: a glob over a `.claude` directory could name its settings.
        let settings = SETTINGS_NAMES.map(str::to_owned);
        let claude = dir
            .file_name()
            .is_some_and(|name| name_could_be(name, &[CLAUDE_DIR]))
            && (could_name_table(&settings, last) || tokens(last) == [Tok::Var]);
        // #12419: past a pattern directory, `..` or an anchor name could land.
        let deeper = rest.trim_end_matches('/').contains('/') && self.could_be_unplaced(rest);
        (claude || deeper).then(|| self.unknown_reason(word))
    }

    /// The deny for a copy into a pattern destination, or `None`: the
    /// destination as [`Self::judge_word`] judges it, then each entry under it.
    ///
    /// #12322: a literal entry name is judged by name. The destination's own
    /// segments were judged above, so `cp a.txt /tmp/scan/$f.json` is not
    /// refused for `$f.json` turning into a directory segment of the entry.
    /// Test: `a_copy_to_a_suffixed_variable_name_outside_every_anchor_is_allowed_12322`.
    pub(super) fn judge_pattern_into(
        &self,
        dest: &str,
        names: &[String],
        base: Option<&Path>,
        home: &Path,
    ) -> Option<String> {
        let entry = |name: &str| format!("{}/{name}", dest.trim_end_matches('/'));
        self.judge_word(dest, base, home).or_else(|| {
            names.iter().find_map(|name| {
                if has_shell_pattern(name) || name.starts_with('~') {
                    return self.judge_word(&entry(name), base, home);
                }
                self.could_be_unplaced(name)
                    .then(|| self.unknown_reason(&entry(name)))
            })
        })
    }

    /// The deny for a pattern word whose directory cannot be placed.
    fn unplaced_verdict(&self, word: &str) -> Option<String> {
        self.could_be_unplaced(word)
            .then(|| self.unknown_reason(word))
    }
}

impl Anchors {
    /// Whether a directory the command's relative words land in is an anchor
    /// directory (#12419 fix round).
    ///
    /// Why: `cd ~/.trusty-mpm && sed -i … $f`, or `echo x > $f` run from that
    /// directory, spells where `$f` lands; only a variable that holds an
    /// anchor path is the carve-out.
    /// What: the hook `cwd`, then each `cd`/`pushd` target in order, each
    /// placed against the one before. One that resolves to a directory
    /// [`Self::is_anchor_dir`] names, or that does not resolve, is `true`. A
    /// target the command does not show (`cd $D`, `cd -`) adds nothing.
    /// Test: `a_bare_variable_in_an_anchor_working_directory_is_denied_12419`.
    pub(super) fn work_dir_is_anchor(
        &self,
        writes: &[AnchorWrite],
        cwd: Option<&Path>,
        home: &Path,
    ) -> bool {
        let mut dirs: Vec<PathBuf> = cwd.map(Path::to_path_buf).into_iter().collect();
        let mut at = cwd.map(Path::to_path_buf);
        for write in writes {
            if let AnchorWrite::DirChange(target) = write {
                at =
                    target
                        .as_deref()
                        .and_then(|dir| match place(dir, at.as_deref(), home, true) {
                            Placed::At(path) => Some(path),
                            Placed::Unknown => None,
                        });
                dirs.extend(at.clone());
            }
        }
        let home = match resolve(home) {
            Resolved::Path(home) => home,
            Resolved::Unresolvable => home.to_path_buf(),
        };
        dirs.iter().any(|dir| match resolve(dir) {
            Resolved::Path(dir) => self.is_anchor_dir(&dir, &home),
            Resolved::Unresolvable => true,
        })
    }

    /// Whether the resolved `dir` is an anchor directory: an anchor or a
    /// directory above one, inside a fenced tree, at or under a directory
    /// that holds an anchor (the home itself excepted, which only counts as a
    /// directory above one), or a `.claude` directory.
    fn is_anchor_dir(&self, dir: &Path, home: &Path) -> bool {
        let above = self.guarded.iter().any(|g| starts_with_ci(g, dir));
        let fenced = self.fence.iter().any(|f| starts_with_ci(dir, f));
        let under = self
            .guarded
            .iter()
            .filter_map(|g| g.parent())
            .filter(|holder| !starts_with_ci(home, holder))
            .any(|holder| starts_with_ci(dir, holder));
        let claude = dir
            .file_name()
            .is_some_and(|name| name_could_be(name, &[CLAUDE_DIR]));
        above || fenced || under || claude
    }
}

/// Whether a shell word lands relative to the working directory: it is not
/// rooted at `/`, `~`, `$HOME` or `${HOME}` (#12419 fix round).
fn from_work_dir(word: &str) -> bool {
    let at_home = ["$HOME", "${HOME}"].iter().any(|p| {
        word.strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    !(at_home || word.starts_with(['/', '~']))
}
