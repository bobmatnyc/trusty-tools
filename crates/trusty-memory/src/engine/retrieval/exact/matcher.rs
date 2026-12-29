//! Find every literal of a question in one text, in one pass (#14232).
//!
//! Why: the scan reads every drawer of a palace, so its cost must not grow by
//! one pass for each literal.
//! What: [`Matcher`] finds the places where any literal could start with one
//! case-insensitive pattern, then checks each literal at that place against
//! section 4.1 (numbers) or 4.3 (names) of the hybrid recall design.
//! Test: `every_row_of_the_test_vector_table`, `overlapping_literals_are_all_found`.

use regex::{Regex, RegexBuilder};

use super::literal::{Literal, LiteralKind, NameKind, fold};
use super::number::{NumberForm, number_form};

/// How one text holds one literal, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Match {
    None,
    /// The number asked for, but not written as an issue number.
    Plain,
    Exact,
}

/// The literals of one question, ready to match.
pub(super) struct Matcher {
    literals: Vec<Literal>,
    starts: Regex,
}

impl Matcher {
    /// A matcher for `literals`; an error when the pattern is refused, which
    /// a very long supplied literal can cause.
    pub(super) fn new(literals: &[Literal]) -> Result<Self, regex::Error> {
        // #14232: the pattern ignores case one character at a time. The dotted
        // capital I is the only one that folds to two, so it is named here.
        let start =
            |l: &Literal| regex::escape(&l.needle).replace("i\u{307}", "(?:i\u{307}|\u{130})");
        let needles: Vec<String> = literals.iter().map(start).collect();
        Ok(Self {
            literals: literals.to_vec(),
            starts: RegexBuilder::new(&needles.join("|"))
                .case_insensitive(true)
                .build()?,
        })
    }

    /// Raise each entry of `best` to how `text` holds that literal.
    ///
    /// What: `best` has one entry per literal, in order. The pass goes on one
    /// character after each candidate, so overlapping names are all seen. It
    /// stops early when every literal is exact, and returns `false` when
    /// `go_on` says to stop.
    /// Test: `overlapping_literals_are_all_found`,
    /// `the_pass_stops_when_told_to`.
    pub(super) fn scan(&self, text: &str, best: &mut [Match], go_on: impl Fn() -> bool) -> bool {
        let mut from = 0;
        while let Some(at) = self.starts.find_at(text, from).map(|m| m.start()) {
            if !go_on() {
                return false;
            }
            for (literal, best) in self.literals.iter().zip(best.iter_mut()) {
                if *best != Match::Exact {
                    *best = (*best).max(match_at(literal, text, at));
                }
            }
            if best.iter().all(|m| *m == Match::Exact) {
                return true;
            }
            from = at + text[at..].chars().next().map_or(1, char::len_utf8);
        }
        true
    }
}

/// The byte range of the first exact match of `literal`, as an answer names
/// it, in `text`.
///
/// Why: a preview of a long memory is cut around the match.
/// What: `#5290` also finds `PR 5290`. `None` when `text` does not hold it.
/// Test: `a_match_is_located_in_any_written_form`.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) fn locate(text: &str, literal: &str) -> Option<std::ops::Range<usize>> {
    let supplied = [literal.to_string()];
    let question = super::question::Question::with_supplied("", &supplied);
    let literal = question.literals.first()?;
    let at = text
        .char_indices()
        .map(|(at, _)| at)
        .find(|at| match_at(literal, text, *at) == Match::Exact)?;
    let len = end_of_needle(&text[at..], &literal.needle)?;
    Some(at..at + len)
}

/// How `text` holds `literal` at byte `at`.
fn match_at(literal: &Literal, text: &str, at: usize) -> Match {
    let Some(end) = end_of_needle(&text[at..], &literal.needle).map(|len| at + len) else {
        return Match::None;
    };
    let (before, after) = (&text[..at], &text[end..]);
    match literal.kind {
        LiteralKind::Issue | LiteralKind::Number => match number_form(text, at, end) {
            None => Match::None,
            Some(hit) if hit.form == NumberForm::Plain && literal.kind == LiteralKind::Issue => {
                Match::Plain
            }
            Some(_) => Match::Exact,
        },
        LiteralKind::Name(kind) if name_stands_alone(kind, before, after) => Match::Exact,
        LiteralKind::Name(_) => Match::None,
    }
}

/// Bytes of `text` that spell the folded `needle` at its start, if they do.
fn end_of_needle(text: &str, needle: &str) -> Option<usize> {
    let mut wanted = needle.chars().peekable();
    for (at, c) in text.char_indices() {
        if wanted.peek().is_none() {
            return Some(at);
        }
        for folded in fold(c) {
            if wanted.next() != Some(folded) {
                return None;
            }
        }
    }
    wanted.peek().is_none().then_some(text.len())
}

/// Section 4.3: what may stand directly before and after a name.
fn name_stands_alone(kind: NameKind, before: &str, after: &str) -> bool {
    let before = match kind {
        // The leading `v` of a version is optional on both sides.
        NameKind::Version => before.strip_suffix(['v', 'V']).unwrap_or(before),
        _ => before,
    };
    let after = match kind {
        NameKind::Hex => after.trim_start_matches(|c: char| c.is_ascii_hexdigit()),
        _ => after,
    };
    let hyphen_blocks = matches!(kind, NameKind::Hyphen | NameKind::Version);
    let joins = |c: char| c.is_alphanumeric() || c == '_' || (hyphen_blocks && c == '-');
    if before.chars().next_back().is_some_and(joins) {
        return false;
    }
    let mut next = after.chars();
    match next.next() {
        None => true,
        Some('.') if kind == NameKind::Version => !next.next().is_some_and(char::is_numeric),
        Some(c) => !joins(c),
    }
}

#[cfg(test)]
mod locate_tests {
    use super::locate;

    #[test]
    fn a_match_is_located_in_any_written_form() {
        for (text, literal, want) in [
            ("see 5290 ms, then PR 5290", "#5290", Some(21..25)),
            ("\u{e9}t\u{e9} closes #5290", "#5290", Some(14..18)),
            ("since 1.1.3 it works", "v1.1.3", Some(6..11)),
            ("the PalaceHandleRef type", "PalaceHandle", None),
        ] {
            assert_eq!(locate(text, literal), want, "{text}");
        }
    }
}
