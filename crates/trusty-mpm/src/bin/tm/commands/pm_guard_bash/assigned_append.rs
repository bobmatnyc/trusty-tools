//! A name whose first assignment in a shell text is `NAME+=value`.
//!
//! Why: such a name holds its inherited value and then the text, so the text
//! alone is not the value a write through it uses (#12322, ruling A).
//! What: [`Assigned::mark_first_appends`] marks each such name of the
//! command-position reading, and [`Assigned::mark_line_appends`] of the base
//! reading, whose mark decides only for a text the former cannot frame. An
//! assignment or a `for NAME in` earlier in the same text clears a name; the
//! order is the text's own. [`first_value`] is the value kept for a name with
//! none yet, so the trust-anchor rule still judges the appended text.
//! Test: `pm_guard_assigned_append_tests.rs`.

use std::collections::{BTreeMap, BTreeSet};

use super::{Assigned, is_shell_name, words};

/// The value `NAME+=value` leaves in a name with no value yet: `HOME` and
/// `PWD` start at the directories the placement rule gives them.
pub(super) fn first_value(name: &str, value: String) -> String {
    match name {
        "HOME" => format!("~{value}"),
        "PWD" => format!(".{value}"),
        _ => value,
    }
}

/// The text completing "`<token>` …" for a name that starts with an append,
/// with the form that passes.
pub(super) fn why(token: &str) -> String {
    let name: String = token
        .trim_start_matches(['$', '{'])
        .chars()
        .take_while(|c| *c == '_' || c.is_ascii_alphanumeric())
        .collect();
    format!(
        "is first assigned with `{name}+=` in this command, so it starts with an inherited value; \
         assign it before the append (`{name}=`, or `{name}=<path>`, then `{name}+=…`)"
    )
}

impl Assigned {
    /// Mark each name of `found`, the assignments of `text` in order, whose
    /// first one appends.
    pub(super) fn mark_first_appends(&mut self, text: &str, found: &[words::Assignment<'_>]) {
        if !found.iter().any(|a| a.append) {
            return;
        }
        // The first time each name is assigned or taken by a `for`.
        let mut looped: BTreeMap<&str, usize> = BTreeMap::new();
        for (name, at) in words::loop_names(text) {
            let first = looped.entry(name).or_insert(at);
            *first = at.min(*first);
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for assignment in found {
            let name = assignment.name;
            let looped = looped.get(name).is_some_and(|at| *at < assignment.at);
            if seen.insert(name) && assignment.append && !looped {
                self.kind(name).append_first = true;
            }
        }
    }

    /// Mark each name whose first assignment in the base reading appends:
    /// `words` is the next line, read before its words are added.
    pub(super) fn mark_line_appends(&mut self, words: &[String]) {
        let trimmed = |w: &String| w.trim_start_matches(['(', '{']).to_owned();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (at, word) in words.iter().enumerate() {
            let word = trimmed(word);
            if at > 0 && trimmed(&words[at - 1]) == "for" {
                seen.insert(word);
                continue;
            }
            let Some((left, _)) = word.split_once('=') else {
                continue;
            };
            let name = left.strip_suffix('+').unwrap_or(left);
            if !is_shell_name(name) || seen.contains(name) {
                continue;
            }
            if name != left && !self.kinds.contains_key(name) {
                self.kind(name).append_first = true;
            }
            seen.insert(name.to_owned());
        }
    }

    /// Drop the marks of the base reading, where the command-position reading
    /// framed every text and so decides alone.
    pub(super) fn clear_append_marks(&mut self) {
        for kinds in self.kinds.values_mut() {
            kinds.append_first = false;
        }
    }
}
