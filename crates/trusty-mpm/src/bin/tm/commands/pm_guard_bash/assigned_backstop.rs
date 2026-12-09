//! Refusal-only readings of a command's assignments, kept beside the lexed
//! sources of `assigned_words.rs` (#13020 fix round).
//!
//! Why: the lexer decides which `NAME=` words are real assignments, and a
//! wrong decision there let a write through a variable the command set from
//! a value the guard cannot read. These readings only add refusals, so a lexer
//! miss cannot turn an unreadable value into an allowed write.
//! What: [`Assigned::mark_raw_unreadable`] marks every `NAME=$(…)` or
//! ``NAME=`…` `` in the raw text, wherever it sits, as unreadable unless it is
//! a `mktemp` call the guard parses with nothing after it. #13020 ruling (b):
//! [`Assigned::add_base`] and [`Assigned::add_substitutions`] are the reading
//! `4e87a5bebb` took, kept whole: every `NAME=` word anywhere is a source, and
//! a value the guard cannot read marks its name unreadable.
//! Test: `pm_guard_assigned_dest_tests.rs`
//! (`an_assignment_whose_persistence_is_unclear_is_refused_13020`),
//! `pm_guard_differential_13020_tests.rs`
//! (`no_spelling_base_denies_is_allowed_13020`).

use super::{Assigned, Location, is_shell_name, literal_value, mktemp_location, substitution_body};
use crate::commands::pm_guard_bash::continuation::joins_at;
use crate::commands::pm_guard_bash::shell_lex::{QuoteScan, has_live_ansi_c_quoting};

impl Assigned {
    /// Mark each name the raw `text` assigns from a command substitution the
    /// guard cannot read as unreadable, inside quotes and comments too.
    pub(super) fn mark_raw_unreadable(&mut self, text: &str) {
        let bytes = text.as_bytes();
        for (at, _) in text.match_indices('=') {
            let head = &text[..at];
            let head = head.strip_suffix('+').unwrap_or(head);
            let start = head
                .char_indices()
                .rev()
                .find(|(_, c)| *c != '_' && !c.is_ascii_alphanumeric())
                .map_or(0, |(i, c)| i + c.len_utf8());
            let name = &head[start..];
            let bounded = start == 0 || !matches!(bytes[start - 1], b'$' | b'{');
            if !bounded || !is_shell_name(name) {
                continue;
            }
            let value = &text[at + 1..];
            let quoted = value.starts_with('"');
            let value = value.strip_prefix('"').unwrap_or(value);
            let Some((body, after)) = substitution_body(value) else {
                continue;
            };
            let end = after
                .find(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')'))
                .unwrap_or(after.len());
            let tail = &after[..end];
            let tail = if quoted {
                tail.strip_prefix('"')
                    .or_else(|| tail.strip_suffix('"'))
                    .unwrap_or("x")
            } else {
                tail
            };
            let readable = mktemp_location(body).is_some() && tail.is_empty();
            if !readable {
                self.mark_opaque(name);
            }
        }
    }

    /// The base reading of one `NAME=value` word (#13020 ruling b): a literal
    /// value is a source, and any other value marks the name unreadable, a
    /// command substitution excepted ([`Self::add_substitutions`] reads it).
    pub(in super::super) fn add_base(&mut self, name: &str, value: &str, append: bool) {
        let Some(value) = literal_value(value) else {
            let raw = value.trim_start_matches('"');
            if !(raw.starts_with("$(") || raw.starts_with('`')) {
                self.mark_opaque(name);
            }
            return;
        };
        self.mark_literal(name);
        super::super::push_assigned(&mut self.values, name, value, append);
    }

    /// The base reading of each `NAME=$(…)` or ``NAME=`…` `` in the raw
    /// `text` (#13020 ruling b, as `4e87a5bebb` read it): a `mktemp` the guard
    /// parses, or an unreadable value. The name must start the text or follow
    /// a blank, `;`, `&`, `|`, `(`, `{` or a quote; a newline counts only where
    /// the quote scan vouches for it (#13016).
    pub(in super::super) fn add_substitutions(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let scan = text.contains('\n').then(|| QuoteScan::new(text));
        let ansi = scan.is_some() && has_live_ansi_c_quoting(text);
        let line_start = |nl: usize| {
            bytes[nl] == b'\n'
                && scan.as_ref().is_some_and(|s| {
                    s.balanced && !ansi && s.is_unquoted(nl) && !joins_at(text, s, nl)
                })
        };
        for (at, _) in text.match_indices('=') {
            let head = &text[..at];
            let head = head.strip_suffix('+').unwrap_or(head);
            let start = head
                .char_indices()
                .rev()
                .find(|(_, c)| *c != '_' && !c.is_ascii_alphanumeric())
                .map_or(0, |(i, c)| i + c.len_utf8());
            let name = &head[start..];
            let bounded = start == 0
                || matches!(
                    bytes[start - 1],
                    b' ' | b'\t' | b';' | b'&' | b'|' | b'(' | b'{' | b'\'' | b'"'
                )
                || line_start(start - 1);
            if !bounded || !is_shell_name(name) {
                continue;
            }
            let value = &text[at + 1..];
            let quoted = value.starts_with('"');
            let value = value.strip_prefix('"').unwrap_or(value);
            let Some((body, after)) = substitution_body(value) else {
                continue;
            };
            let after = if quoted {
                after.strip_prefix('"').unwrap_or("x")
            } else {
                after
            };
            let ended = after
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')'));
            match mktemp_location(body).filter(|_| ended) {
                Some(location) => {
                    self.kind(name).mktemp = true;
                    match location {
                        Location::At(path) => self.push_value(name, path),
                        Location::TmpDir(file) => self.in_tmpdir.push((name.to_owned(), file)),
                    }
                }
                None => self.kind(name).opaque = true,
            }
        }
        // #12322 fix round: a `mktemp` function or alias is not `mktemp`.
        self.mktemp_shadowed |= super::defines_mktemp(text);
    }
}
