//! How a number is written: the issue-number half of the literal rule (#14232).
//!
//! Why: a question and a memory must read `#5290`, `PR 5290` and `5290 ms`
//! the same way, so both go through one classifier.
//! What: [`number_form`] looks at the text around one run of digits and says
//! which form of section 4.1 of the hybrid recall design it is.
//! Test: `number_tests`, `every_row_of_the_test_vector_table`.

/// Words that make the number after them an issue number, lowercase.
/// `pull request` is the one two-word form; see [`tracker_word_start`].
pub(super) const TRACKER_WORDS: &[&str] = &[
    "issue", "issues", "pr", "prs", "pull", "pulls", "epic", "ticket", "bug", "gh",
];

/// Most digits an issue number, or a plain number in a question, may have.
pub(super) const MAX_DIGITS: usize = 7;
/// Most separators between a tracker word and its number.
const MAX_SEPARATORS: usize = 3;

/// How a run of digits is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NumberForm {
    /// `#5290`, whatever stands before the `#`.
    Hash,
    /// A tracker word, one to three separators, the number.
    Word,
    /// The number alone.
    Plain,
}

/// One classified number: its form and where that form starts in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NumberHit {
    pub(super) form: NumberForm,
    /// Byte offset of the `#`, the tracker word or the first digit.
    pub(super) start: usize,
}

/// Classify the ASCII digits `text[start..end]`, or `None` when they are not a
/// number on their own.
///
/// What: refuses a leading zero, a run that is only part of a longer number or
/// word, and a decimal. `start` and `end` must be character boundaries.
/// Test: `a_number_is_read_by_what_stands_around_it`.
pub(super) fn number_form(text: &str, start: usize, end: usize) -> Option<NumberHit> {
    let (before, digits, after) = (&text[..start], &text[start..end], &text[end..]);
    if digits.starts_with('0') || !right_boundary(after) {
        return None;
    }
    let len = digits.len();
    let previous = before.chars().next_back();
    if previous == Some('#') {
        return (len <= MAX_DIGITS).then_some(NumberHit {
            form: NumberForm::Hash,
            start: start - 1,
        });
    }
    if (2..=MAX_DIGITS).contains(&len)
        && let Some(word) = tracker_word_start(before)
    {
        return Some(NumberHit {
            form: NumberForm::Word,
            start: word,
        });
    }
    let joined = previous.is_some_and(|c| c.is_alphanumeric() || c == '_');
    (!joined && !ends_in_decimal_point(before)).then_some(NumberHit {
        form: NumberForm::Plain,
        start,
    })
}

/// Whether the text after a number lets the number end there.
///
/// What: no letter or digit, and no `.` or `,` with a digit behind it. An
/// apostrophe, `_`, `-` and `/` may follow.
fn right_boundary(after: &str) -> bool {
    let mut chars = after.chars();
    match chars.next() {
        None => true,
        Some('.' | ',') => !chars.next().is_some_and(char::is_numeric),
        Some(c) => !c.is_alphanumeric(),
    }
}

/// Whether `before` ends in a digit and a `.` or `,`, as before `5290` in
/// `1.5290`.
fn ends_in_decimal_point(before: &str) -> bool {
    let mut back = before.chars().rev();
    matches!(back.next(), Some('.' | ',')) && back.next().is_some_and(char::is_numeric)
}

/// Where the tracker word that ends `before` starts, separators skipped.
///
/// What: one to three separators, then a whole run of letters that is a
/// tracker word. `request` counts when `pull` and one space or tab precede it.
fn tracker_word_start(before: &str) -> Option<usize> {
    let word_end = before.trim_end_matches([' ', '\t', '#', ':', '-', '_', '/']);
    let separators = before.len() - word_end.len();
    if !(1..=MAX_SEPARATORS).contains(&separators) {
        return None;
    }
    let (start, word) = last_word(word_end);
    if is_tracker_word(word) {
        return Some(start);
    }
    if !word.eq_ignore_ascii_case("request") {
        return None;
    }
    let pull = word_end[..start].strip_suffix([' ', '\t'])?;
    let (start, word) = last_word(pull);
    word.eq_ignore_ascii_case("pull").then_some(start)
}

/// The run of letters that ends `text`, and its byte offset.
fn last_word(text: &str) -> (usize, &str) {
    let start = text.trim_end_matches(char::is_alphabetic).len();
    (start, &text[start..])
}

/// Whether `word` is a tracker word, in any case.
pub(super) fn is_tracker_word(word: &str) -> bool {
    TRACKER_WORDS.iter().any(|w| w.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod number_tests {
    use super::*;

    fn form(text: &str, digits: &str) -> Option<NumberForm> {
        let start = text.find(digits).expect("the digits are in the text");
        number_form(text, start, start + digits.len()).map(|h| h.form)
    }

    #[test]
    fn a_number_is_read_by_what_stands_around_it() {
        use NumberForm::{Hash, Plain, Word};
        for (text, want) in [
            ("#5290", Some(Hash)),
            ("owner/repo#5290", Some(Hash)),
            ("PR#5290", Some(Hash)),
            ("(#5290)", Some(Hash)),
            ("#5290's", Some(Hash)),
            ("#5290.", Some(Hash)),
            ("PR 5290", Some(Word)),
            ("GH-5290", Some(Word)),
            ("pull/5290", Some(Word)),
            ("issues/5290", Some(Word)),
            ("EPIC_5290", Some(Word)),
            ("pr:5290/state", Some(Word)),
            ("pr-5290-fix", Some(Word)),
            ("Pull request 5290", Some(Word)),
            ("issue: #  5290", Some(Plain)),
            ("subissue 5290", Some(Plain)),
            ("a request 5290", Some(Plain)),
            ("took 5290 ms", Some(Plain)),
            ("#5290a", None),
            ("issue 5290.5", None),
            ("5290,100", None),
            ("1.5290", None),
            ("x5290", None),
            ("#05290", None),
        ] {
            let digits = if text == "#05290" { "05290" } else { "5290" };
            assert_eq!(form(text, digits), want, "{text}");
        }
        assert_eq!(form("#5", "5"), Some(Hash));
        assert_eq!(form("issue 5", "5"), Some(Plain));
        assert_eq!(form("#12345678", "12345678"), None);
    }
}
