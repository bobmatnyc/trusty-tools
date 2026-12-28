//! Finds a prompt that waits for an answer, and its question (#14600).
//!
//! Why: `blocked_prompt` is written from this, so a prompt that is only quoted
//! must not match, and the stored text must be safe to publish in the metrics.
//! What: [`open_menu`] and [`open_yes_no`] read the rows where a live prompt
//! can be; [`clean_question`] makes one safe line of the question.
//! Test: `rules_tests.rs`.

use trusty_common::credentials::shape_redact::redact;

use super::screen::{filled, is_rule, opens_block};
use crate::session_manager::box_residual::strip_controls;

/// Longest stored question, in characters.
pub const QUESTION_MAX_CHARS: usize = 200;

/// Key hints Claude Code draws under every menu that waits for an answer.
const MENU_HINTS: [&str; 3] = ["Esc to cancel", "Enter to confirm", "Enter to select"];

/// Endings of a one-line yes/no prompt.
const YES_NO_ENDINGS: [&str; 5] = ["[y/n]", "(y/n)", "[yes/no]", "(yes/no)", "(y/n/a)"];

/// Rows the footer under a live menu can take: the hint and the agent list.
const MENU_FOOTER_ROWS: usize = 14;

/// Rows a menu can take: options, their descriptions, the text above them.
const MENU_ROWS: usize = 40;

/// A live menu of numbered choices.
pub(super) struct Menu<'a> {
    rows: &'a [String],
    /// Row of option 1.
    first: usize,
    /// Row of the last option.
    last: usize,
}

/// The option number of a row such as ` ❯ 1. Yes`, and whether `❯` marks it.
fn option_number(row: &str) -> Option<(bool, u32)> {
    let row = row.trim_start();
    let (marked, row) = match row.strip_prefix('❯') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, row),
    };
    let (number, _) = row.split_once(". ")?;
    number.parse().ok().map(|n| (marked, n))
}

/// The menu that waits for an answer at the bottom of `rows`.
///
/// Screen element: a `❯` marker on one of at least two numbered options, with
/// the key hint line under them (`Esc to cancel`), or nothing under them. More
/// output, a shell prompt or an input box under the options means that they
/// are quoted text.
pub(super) fn open_menu(rows: &[String]) -> Option<Menu<'_>> {
    let marked = rows
        .iter()
        .rposition(|r| option_number(r).is_some_and(|(m, _)| m))?;
    let (_, number) = option_number(&rows[marked])?;
    let mut first = marked;
    let mut want = number;
    for i in (marked.saturating_sub(MENU_ROWS)..marked).rev() {
        if want > 1 && option_number(&rows[i]).is_some_and(|(_, n)| n + 1 == want) {
            (first, want) = (i, want - 1);
        }
    }
    let mut last = marked;
    let mut top = number;
    for (i, row) in rows.iter().enumerate().skip(marked + 1).take(MENU_ROWS) {
        if option_number(row).is_some_and(|(_, n)| n == top.saturating_add(1)) {
            (last, top) = (i, top.saturating_add(1));
        }
    }
    if first == last {
        return None;
    }
    let under = &rows[last + 1..];
    let count = filled(under).count();
    let hinted = filled(under).any(|r| MENU_HINTS.iter().any(|h| r.contains(h)));
    let quoted = filled(under).any(|r| opens_block(r) || r.trim_start().starts_with('⎿'))
        || filled(under).next_back().is_some_and(is_shell_prompt);
    let live = !quoted && (count == 0 || (hinted && count <= MENU_FOOTER_ROWS));
    live.then_some(Menu { rows, first, last })
}

/// A row ending the way an idle shell prompt does.
fn is_shell_prompt(row: &str) -> bool {
    row.ends_with(['$', '%', '#'])
}

impl Menu<'_> {
    /// Whether an option offers to wait for the usage limit to reset.
    pub fn is_limit_menu(&self) -> bool {
        self.rows[self.first..=self.last]
            .iter()
            .any(|r| r.contains("Stop and wait for limit to reset"))
    }

    /// The question: the nearest paragraph above the options that holds a `?`,
    /// else the nearest paragraph. The dialog starts at a rule or at the
    /// transcript block above it.
    pub fn question(&self) -> Option<String> {
        let from = self.first.saturating_sub(MENU_ROWS);
        let above = &self.rows[from..self.first];
        let start = above
            .iter()
            .rposition(|r| is_rule(r) || opens_block(r))
            .map_or(0, |i| i + 1);
        let paragraphs = || {
            above[start..]
                .rsplit(|r| r.trim().is_empty())
                .filter(|p| !p.is_empty())
                .map(|p| p.join(" "))
        };
        let raw = paragraphs()
            .find(|p| p.contains('?'))
            .or_else(|| paragraphs().next())?;
        clean_question(&raw)
    }
}

/// The one-line yes/no prompt the screen ends with.
///
/// Screen element: the last row ends with `[Y/n]`, `(yes/no)` or the like. A
/// prompt that was answered, or that is quoted, has a row under it.
pub(super) fn open_yes_no(rows: &[String]) -> Option<&str> {
    let row = filled(rows).next_back()?;
    let end = row
        .trim_end_matches([' ', ':', '?', '>'])
        .to_ascii_lowercase();
    YES_NO_ENDINGS
        .iter()
        .any(|e| end.ends_with(e))
        .then_some(row)
}

/// Whether `rows` may hold a prompt the rules above do not know.
///
/// Why: a new dialog layout must read as `Unknown`, never as an idle screen.
/// Screen element: a menu marker, a menu key hint, or a row that asks.
pub(super) fn may_ask(rows: &[String]) -> bool {
    open_yes_no(rows).is_some()
        || filled(rows).any(|r| {
            r.trim_start().starts_with('❯')
                || r.ends_with('?')
                || MENU_HINTS.iter().any(|h| r.contains(h))
        })
}

/// One safe line of at most [`QUESTION_MAX_CHARS`] characters, or `None` when
/// nothing readable is left.
///
/// What: drops escape sequences, control and invisible formatting characters,
/// redacts credential shapes, folds blanks, then cuts. Redaction runs before
/// the cut, so a cut token cannot pass unseen.
/// Test: `a_question_is_cleaned_redacted_and_cut`.
pub(super) fn clean_question(raw: &str) -> Option<String> {
    let spaced = raw.replace(['\n', '\r', '\t'], " ");
    let plain: String = strip_controls(&spaced)
        .chars()
        .filter(|c| !is_invisible(*c))
        .collect();
    let safe = redact(&plain).text;
    let line = safe.split_whitespace().collect::<Vec<_>>().join(" ");
    if !line.chars().any(char::is_alphanumeric) {
        return None;
    }
    if line.chars().count() <= QUESTION_MAX_CHARS {
        return Some(line);
    }
    let mut cut: String = line.chars().take(QUESTION_MAX_CHARS - 1).collect();
    cut.push('…');
    Some(cut)
}

/// Zero-width and text-direction characters, which `is_control` leaves in.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}' | '\u{feff}')
}
