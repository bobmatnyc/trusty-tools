//! Which text the owner typed himself in his current message (#13600).
//!
//! Why: a save runs without a question only for the owner's own words. A list
//! of cue words cannot tell them from pasted or quoted text, and tool output
//! need not be collected: text that is not in his message is not his.
//! What: [`typed_by_owner`] is one exact test over the message and the text.
//! It has no word list. Whatever it does not accept waits for a yes, so every
//! doubt here ends in a question.
//! Test: `crate::ask::tests::memory_source_tests` — the whole module.

use super::may_be_yes;
use crate::ask::owner_turns::owner_question;

/// The longest message, in characters, whose text counts as typed.
const MAX_MESSAGE: usize = 400;
/// Stands for a quoted part of the message; no saved text may hold it.
const QUOTED: char = '\u{FFFC}';

/// Whether `text` is a whole-word part of what the owner typed in `message`.
///
/// What: `message`, without the window's notes, is one line of at most
/// [`MAX_MESSAGE`] characters, is no yes and does not open with `>`. `text`
/// has two words or more. Both are compared as [`fold`] writes them, and the
/// part must lie outside quotes and backticks ([`outside_quotes`]) and on word
/// edges ([`whole`]).
/// Test: `crate::ask::tests::memory_source_tests::only_an_exact_whole_word_part_is_typed`,
/// `crate::ask::tests::memory_source_tests::a_quoted_long_or_multi_line_message_is_never_typed`.
pub(in crate::ask) fn typed_by_owner(message: &str, text: &str) -> bool {
    let message = owner_question(message).trim();
    let words = text
        .split_whitespace()
        .filter(|w| w.contains(char::is_alphanumeric));
    if message.chars().count() > MAX_MESSAGE
        || message.contains(is_break)
        || message.starts_with('>')
        || may_be_yes(message)
        || words.count() < 2
        || text.contains(QUOTED)
    {
        return false;
    }
    let own = outside_quotes(fold(message));
    let part = fold(text);
    own.match_indices(&part)
        .any(|(at, _)| whole(&own[..at], &own[at + part.len()..]))
}

/// Whether `c` ends a line.
fn is_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// `s` folded for comparison: lower case, curly quotes, guillemets and dashes
/// made ASCII, every whitespace run one space, edges trimmed.
/// Test: `crate::ask::tests::memory_source_tests::fold_makes_typography_ascii_and_keeps_other_text`.
pub(in crate::ask) fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        let c = match c {
            '\u{2018}' | '\u{2019}' | '\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' | '\u{AB}' | '\u{BB}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            other => other,
        };
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.extend(c.to_lowercase());
    }
    out
}

/// Folded `line` with everything from its first to its last `"`, and then from
/// its first to its last backtick, replaced by [`QUOTED`].
///
/// What: a lone mark hides the rest of the line, since a quote nobody closed
/// cannot be told from an inch mark. Single quotes are apostrophes.
/// Test: `crate::ask::tests::memory_source_tests::a_quoted_part_is_hidden`.
pub(in crate::ask) fn outside_quotes(mut line: String) -> String {
    for mark in ['"', '`'] {
        if let (Some(first), Some(last)) = (line.find(mark), line.rfind(mark)) {
            let end = if first == last {
                line.len()
            } else {
                last + mark.len_utf8()
            };
            line.replace_range(first..end, &QUOTED.to_string());
        }
    }
    line
}

/// Whether a part between `before` and `after` starts and ends on word edges.
///
/// What: what touches it, up to the next space, is only an opening bracket or
/// `*` before it, and only closing punctuation after it. So no word, number,
/// amount or address is cut: "$5", "42.50" and "Ann's" stay whole.
fn whole(before: &str, after: &str) -> bool {
    let lead = before.rsplit(' ').next().unwrap_or_default();
    let trail = after.split(' ').next().unwrap_or_default();
    lead.chars().all(|c| matches!(c, '(' | '[' | '*'))
        && trail.chars().all(|c| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ';' | ':' | ')' | ']' | '*' | '-' | '\u{2026}'
            )
        })
}
