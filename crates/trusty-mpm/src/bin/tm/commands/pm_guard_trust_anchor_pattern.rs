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
//! `$HOME` is refused, bar a variable [`Anchors::lands_in_anchor_dir`] excepts.
//! A variable the same command assigns is also judged at each value it is
//! assigned (`pm_guard_bash/assigned_dest.rs`); a value the guard cannot read
//! literally keeps the judgment above, and #12322 refuses the PM's write whose
//! destination starts with one (`pm_guard_bash/assigned_sources.rs`).
//! Test: `a_variable_or_glob_target_outside_every_anchor_is_allowed_12419`,
//! `a_pattern_target_in_an_anchor_directory_is_still_denied_12419`.

use std::path::Path;

use super::egress::{CLAUDE_DIR, SETTINGS_NAMES, literal_parent, name_could_be, pattern_at};
use super::names::{Tok, could_name_table, tokens};
use super::{
    Anchors, Placed, Resolved, anchor_reason, has_shell_pattern, place, resolve, starts_with_ci,
    unresolvable_reason,
};
use crate::commands::pm_guard_bash::body_reading::reads_bodies;

impl Anchors {
    /// The deny for one written or moved word, or `None`.
    ///
    /// Why/What: see the module doc. Under the question-table rule (#9815)
    /// every word keeps the #8878 path, whose name rule reads patterns itself.
    /// #14108: with a body read, a word is refused only for its literal
    /// directory, `judge_writes` placing it in each directory the command
    /// spells; under the question-table rule its name must fit the table too.
    /// Test: `a_variable_or_glob_target_outside_every_anchor_is_allowed_12419`,
    /// `a_pattern_target_in_an_anchor_directory_is_still_denied_12419`.
    pub(super) fn judge_word(
        &self,
        word: &str,
        base: Option<&Path>,
        home: &Path,
    ) -> Option<String> {
        let at = match pattern_at(word) {
            Some(at) if self.reads_patterns() => at,
            _ => return self.judge_placed(word, place(word, base, home, true)),
        };
        // #12419 fix round: a bare variable or glob lands in the working
        // directory; a spelled anchor directory there is not the carve-out.
        if !reads_bodies() && from_work_dir(word) && self.lands_in_anchor_dir(word) {
            return Some(anchor_reason(word));
        }
        // #12419: the literal directory decides, not the expansion.
        let (parent, rest) = match literal_parent(word, at) {
            Some(parent) => (parent, word[parent.len()..].trim_start_matches('/')),
            // A glob in the first segment writes an entry of the cwd.
            None if !word[at..].starts_with(['$', '`']) => (".", word),
            // #14108: `a$x` is an entry of it too; `$x` may be any path.
            None if reads_bodies() && at > 0 && from_work_dir(word) => (".", word),
            None => return self.unplaced_verdict(word),
        };
        let Placed::At(path) = place(parent, base, home, true) else {
            return self.unplaced_verdict(word);
        };
        let dir = match resolve(&path) {
            Resolved::Path(dir) => dir,
            Resolved::Unresolvable => return self.unresolvable(&path, word),
        };
        let held = self.holds_anchor(&dir, home);
        if let Some(names) = &self.table_names {
            return (held && could_name_table(names, word)).then(|| anchor_reason(word));
        }
        if held {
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
    /// Whether a word with a glob or expansion is judged by its literal
    /// directory: not under the question-table rule, unless a body is read.
    pub(super) fn reads_patterns(&self) -> bool {
        self.table_names.is_none() || reads_bodies()
    }

    /// Whether an unknown entry of the resolved `dir` is refused: `dir` is
    /// above an anchor or inside a fenced tree, and no [`body_home`].
    pub(super) fn holds_anchor(&self, dir: &Path, home: &Path) -> bool {
        let above = self.guarded.iter().any(|g| starts_with_ci(g, dir));
        let fenced = self.fence.iter().any(|f| starts_with_ci(dir, f));
        fenced || (above && !body_home(dir, home))
    }

    /// The deny for a target whose `path` does not resolve. #14108: with a
    /// body read, only when `path` as spelled is an anchor.
    pub(super) fn unresolvable(&self, path: &Path, spelling: &str) -> Option<String> {
        (!reads_bodies() || self.is_anchor(path)).then(|| unresolvable_reason(spelling))
    }

    /// Whether the resolved `dir` is an anchor directory: an anchor or a
    /// directory above one, inside a fenced tree, at or under a directory
    /// that holds an anchor (the home itself excepted, which only counts as a
    /// directory above one), or a `.claude` directory.
    pub(super) fn is_anchor_dir(&self, dir: &Path, home: &Path) -> bool {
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

/// Whether a body is read and `dir` is the home or a directory above it
/// (#14108): both hold anchors deeper down, and neither is protected itself.
/// Test: `an_unresolved_name_in_the_home_in_a_body_keeps_its_verdict_14108`.
pub(super) fn body_home(dir: &Path, home: &Path) -> bool {
    reads_bodies()
        && (starts_with_ci(home, dir)
            || matches!(resolve(home), Resolved::Path(home) if starts_with_ci(&home, dir)))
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
