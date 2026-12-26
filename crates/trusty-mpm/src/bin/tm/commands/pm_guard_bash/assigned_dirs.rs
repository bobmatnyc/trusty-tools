//! The readings of a directory a command moves to, and whether they are all
//! the directory can be.
//!
//! Why: the trust-anchor rule places a relative write of `env -C DIR` in the
//! readings of `DIR` alone, so it must know when `DIR` has a value they leave
//! out. A `cd` or a directory option writes nothing itself, so a target with
//! more readings than the limit is a directory the guard does not know, and no
//! reason to refuse the command.
//! What: [`Assigned::read_directory`] adds the readings of a `cd` target or a
//! directory option to it, none past the limit, and marks the option when
//! [`Assigned::reads_all`] finds a value the guard does not read.
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`
//! (`a_program_directory_is_judged_by_all_its_values_followup`,
//! `a_program_directory_with_a_fallback_is_judged_by_all_its_values_followup`,
//! `an_ordinary_write_in_many_directories_stays_allowed_followup`).

use std::collections::BTreeSet;

use super::{AnchorWrite, Assigned, home};
use crate::commands::pm_guard_trust_anchor_paths::{braced_param, dequote};
use crate::commands::pm_guard_work_budget::spend;

impl Assigned {
    /// Add to the directory `write` names each reading of it; any other write
    /// stays as it is.
    pub(super) fn read_directory(&self, write: &mut AnchorWrite) {
        let (dirs, unread) = match write {
            AnchorWrite::DirChange(dirs) => (dirs, None),
            AnchorWrite::ProgramDir { dirs, unread, .. } => (dirs, Some(unread)),
            _ => return,
        };
        let mut all = true;
        for dir in dirs.clone() {
            match self.readings(&dir) {
                Ok(readings) => dirs.extend(readings),
                Err(_) => all = false,
            }
            all = all && (unread.is_none() || self.reads_all(&dir));
        }
        if let Some(unread) = unread {
            *unread |= !all;
        }
    }

    /// Whether the guard reads every value of every expansion in `word`, in
    /// both readings of the command, as a destination needs.
    fn reads_all(&self, word: &str) -> bool {
        match self.base.as_deref() {
            Some(base) if self.unframed => base.reads_every(word, true),
            base => self.reads_every(word, true) && base.is_none_or(|b| b.reads_every(word, false)),
        }
    }

    /// [`Self::reads_all`] for one reading of the command.
    ///
    /// What: follows each name `word` expands into its values, once each. With
    /// `own_unread`, a value that is the name itself (`D=$D`) is the inherited
    /// one; the base reading also takes an echoed `D=$D` for an assignment.
    fn reads_every(&self, word: &str, own_unread: bool) -> bool {
        let mut words = vec![word.to_owned()];
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while let Some(word) = words.pop() {
            let word = dequote(&word);
            spend(word.len());
            // #13068: no value is modeled for a `HOME` the command binds.
            if !self.home_scopes.is_empty() && home::is_tilde_home(&word) {
                return false;
            }
            for (at, _) in word.match_indices(['$', '`']) {
                let Some((names, default)) = self.expanded(&word[at..]) else {
                    return false;
                };
                // Where nothing is assigned, the inherited value is not in the
                // readings: they hold the default word alone.
                // #13887: `HOME` and `PWD` are inherited even where the command
                // assigns them: a child's or a skipped assignment leaves them.
                let inherited = |name: &&str| {
                    !self.kinds.contains_key(*name) || matches!(*name, "HOME" | "PWD")
                };
                if default.is_some() && names.iter().any(inherited) {
                    return false;
                }
                words.extend(default.map(str::to_owned));
                for name in names {
                    if !seen.insert(name.to_owned()) {
                        continue;
                    }
                    if self.source_is_unread(name) {
                        return false;
                    }
                    let values = self.source_values(name);
                    let own = [format!("${name}"), format!("${{{name}}}")];
                    if own_unread && values.iter().any(|value| own.contains(value)) {
                        return false;
                    }
                    words.extend_from_slice(values);
                }
            }
        }
        true
    }

    /// The names the expansion that opens `text` can read, and its default
    /// word; `None` for one the guard does not evaluate. A bare `$NAME` also
    /// reads each assigned shorter name, as [`Self::readings`] does.
    fn expanded<'t>(&self, text: &'t str) -> Option<(Vec<&'t str>, Option<&'t str>)> {
        let after = text.strip_prefix('$')?;
        if let Some(braced) = after.strip_prefix('{') {
            return braced_param(braced).map(|param| (vec![param.name], param.default));
        }
        let run = after
            .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        if run == 0 || after.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        spend(run);
        let names = (1..=run)
            .map(|len| &after[..len])
            .filter(|name| name.len() == run || self.kinds.contains_key(*name))
            .collect();
        Some((names, None))
    }
}
