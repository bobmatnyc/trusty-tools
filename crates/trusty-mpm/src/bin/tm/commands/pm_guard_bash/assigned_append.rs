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
        let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let loops = words::loop_names(text);
        for assignment in found {
            let name = assignment.name;
            let looped = || {
                loops
                    .iter()
                    .any(|(n, at)| *n == name && *at < assignment.at)
            };
            if seen.insert(name) && assignment.append && !looped() {
                self.kind(name).append_first = true;
            }
        }
    }

    /// Mark each name whose first assignment in the base reading appends:
    /// `words` is the next line, read before its words are added.
    pub(super) fn mark_line_appends(&mut self, words: &[String]) {
        let trimmed = |w: &String| w.trim_start_matches(['(', '{']).to_owned();
        let mut seen: Vec<String> = Vec::new();
        for (at, word) in words.iter().enumerate() {
            let word = trimmed(word);
            if at > 0 && trimmed(&words[at - 1]) == "for" {
                seen.push(word);
                continue;
            }
            let Some((left, _)) = word.split_once('=') else {
                continue;
            };
            let name = left.strip_suffix('+').unwrap_or(left);
            if !is_shell_name(name) || seen.iter().any(|s| s == name) {
                continue;
            }
            if name != left && !self.kinds.contains_key(name) {
                self.kind(name).append_first = true;
            }
            seen.push(name.to_owned());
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
