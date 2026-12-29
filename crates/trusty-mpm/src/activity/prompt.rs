//! Finds a prompt that waits for an answer, and its question (#14600).
//!
//! Why: `blocked_prompt` is written from this, so a prompt that is only quoted
//! must not match, and the stored text must be safe to publish in the metrics.
//! What: [`open_menu`] and [`open_yes_no`] read the rows where a live prompt
//! can be; [`clean_rows`] makes one safe line of the question.
//! Test: `rules_tests.rs`.

use std::ops::Range;

use trusty_common::credentials::shape_redact::redact;

use super::screen::{filled, is_divider, is_rule, opens_block};
use crate::session_manager::box_residual::strip_controls;

/// Longest stored question, in characters.
pub const QUESTION_MAX_CHARS: usize = 200;

/// Key hints that mark a waiting menu wherever they stand in a row, in small
/// letters: versions differ in their capitals.
const MENU_HINTS: [&str; 3] = ["esc to cancel", "enter to confirm", "enter to select"];

/// Endings of a one-line yes/no prompt.
const YES_NO_ENDINGS: [&str; 6] = [
    "[y/n]",
    "(y/n)",
    "[yes/no]",
    "(yes/no)",
    "(y/n/a)",
    "(yes/no/[fingerprint])",
];

/// Rows between the options and the key hints of a live menu.
const NOTE_ROWS: usize = 3;

/// Rows the key hints of a dialog can take in a narrow pane.
const HINT_ROWS: usize = 3;

/// Rows a question can take, the rows it may continue from included.
const QUESTION_ROWS: usize = 20;

/// Rows a menu can take: options, their descriptions, the text above them.
const MENU_ROWS: usize = 40;

/// A live menu.
pub(super) struct Menu<'a> {
    rows: &'a [String],
    /// Row of the first option.
    first: usize,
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

/// The column where an option's text starts, after its marker.
fn text_column(row: &str) -> usize {
    row.chars().take_while(|c| *c == ' ' || *c == '❯').count()
}

/// The first and last option row of the lowest numbered menu.
fn numbered_options(rows: &[String]) -> Option<(usize, usize)> {
    let marked = rows
        .iter()
        .rposition(|r| option_number(r).is_some_and(|(m, _)| m))?;
    let (_, number) = option_number(&rows[marked])?;
    let mut first = marked;
    let mut want = number;
    for i in (marked.saturating_sub(MENU_ROWS)..marked).rev() {
        if want > 1 && option_number(&rows[i]).is_some_and(|(_, n)| n == want - 1) {
            (first, want) = (i, want - 1);
        }
    }
    let mut last = marked;
    let mut top = number;
    for (i, row) in rows.iter().enumerate().skip(marked + 1).take(MENU_ROWS) {
        // A number under the key hints is other output.
        if is_key_hint(row) {
            break;
        }
        if option_number(row).is_some_and(|(_, n)| n == top.saturating_add(1)) {
            (last, top) = (i, top.saturating_add(1));
        }
    }
    (first < last).then_some((first, last))
}

/// The first and last option row of the dialog the screen ends with, whatever
/// row its cursor is on.
///
/// Why: a multi-select question has a row without a number under its options,
/// and the cursor can stand there (#14600).
/// What: under the lowest rule, the numbered rows count from 1 without a gap,
/// and under the last one stand key hints, the last thing on the screen.
/// Test: `a_multi_select_with_the_cursor_on_submit_is_blocked`.
fn hinted_options(rows: &[String]) -> Option<(usize, usize)> {
    let start = rows.iter().rposition(|r| is_rule(r))? + 1;
    let numbered: Vec<(usize, u32)> = (start..rows.len())
        .filter_map(|i| option_number(&rows[i]).map(|(_, n)| (i, n)))
        .collect();
    if !numbered.iter().zip(1..).all(|((_, n), want)| *n == want) {
        return None;
    }
    let (first, last) = (numbered.first()?.0, numbered.last()?.0);
    (first < last && matches!(Footer::of(rows, last), Some(Footer::KeyHints)))
        .then_some((first, last))
}

/// The first and last option row of the lowest menu without numbers: a `❯` row
/// and its neighbours, whose text starts in the same column. A row that starts
/// further right belongs to the option above it.
fn plain_options(rows: &[String]) -> Option<(usize, usize)> {
    let marked = rows.iter().rposition(|r| {
        r.trim_start()
            .strip_prefix('❯')
            .is_some_and(|t| !t.trim().is_empty())
    })?;
    let column = text_column(&rows[marked]);
    let near = |i: &usize| !rows[*i].is_empty() && text_column(&rows[*i]) >= column;
    let option = |i: &usize| text_column(&rows[*i]) == column;
    let up = (0..marked).rev().take_while(near).filter(option).last();
    let down = (marked + 1..rows.len())
        .take_while(near)
        .filter(option)
        .last();
    (up.is_some() || down.is_some()).then_some((up.unwrap_or(marked), down.unwrap_or(marked)))
}

/// The menu that waits for an answer at the bottom of `rows`.
///
/// Screen element: a `❯` marker on one of at least two options, and under them
/// only what [`Footer::of`] accepts. More output, a shell prompt or an input
/// box under the options means that they are quoted text. Options without
/// numbers also need a key hint, or a `?` above them with an indented marker or
/// circles: a `❯` in column 0 also starts what the user sent. A numbered dialog
/// with key hints needs no marker on an option ([`hinted_options`]). `rows` come
/// without the agent list ([`without_agent_list`]).
pub(super) fn open_menu(rows: &[String]) -> Option<Menu<'_>> {
    if let Some((first, _)) = hinted_options(rows) {
        return Some(Menu { rows, first });
    }
    let plain = plain_options(rows);
    // A numbered menu with a menu without numbers under it is old scrollback.
    let numbered =
        numbered_options(rows).filter(|(_, last)| plain.is_none_or(|(first, _)| first <= *last));
    if let Some((first, last)) = numbered {
        let menu = Menu { rows, first };
        return match Footer::of(rows, last)? {
            Footer::Unknown => menu.has_top_rule().then_some(menu),
            Footer::KeyHints | Footer::Empty => Some(menu),
        };
    }
    let (first, last) = plain?;
    let menu = Menu { rows, first };
    let asks = || {
        (rows[first].starts_with(' ') || menu.is_circled())
            && menu.above().iter().any(|r| r.contains('?'))
    };
    match Footer::of(rows, last)? {
        Footer::KeyHints => Some(menu),
        Footer::Empty => asks().then_some(menu),
        Footer::Unknown => (menu.has_top_rule() && asks()).then_some(menu),
    }
}

/// The dialog the screen ends with, whatever it asks (#14600).
///
/// Why: Claude Code draws every dialog in one frame, in the place of the input
/// box, so a dialog that nobody has seen yet is known by its frame.
/// What: only for a screen without an open input box. A rule in column 0 starts
/// the dialog, its rows are indented, and it ends with key hints that name
/// `esc` ([`names_key`]); a second rule may close it. It waits for a choice when
/// a `❯` marks a row or a hint names `enter` or `space`; a view that `esc` only
/// closes gives `None`. When the rule is off the top of the capture, every row
/// must be indented and a `❯` is needed. A transcript row in the dialog, or
/// anything under the hints, means quoted text or old scrollback.
/// Test: `a_dialog_is_known_by_its_frame`, `a_quoted_dialog_is_not_blocked`,
/// `a_view_without_a_choice_is_unknown`.
pub(super) fn open_dialog(rows: &[String]) -> Option<Menu<'_>> {
    let is_top = |r: &String| r.starts_with('─') && is_rule(r);
    let filled_to = |rows: &[String]| Some(rows.iter().rposition(|r| !r.trim().is_empty())? + 1);
    let mut end = filled_to(rows)?;
    if is_top(&rows[end - 1]) {
        end = filled_to(&rows[..end - 1])?;
    }
    let rows = &rows[..end];
    let top = rows.iter().rposition(is_top);
    let start = top.map_or(0, |i| i + 1);
    let dialog = &rows[start..];
    let own = |r: &String| r.is_empty() || r.starts_with(' ') || is_divider(r);
    if !dialog.last()?.starts_with(' ')
        || dialog.iter().any(|r| opens_block(r))
        || !names_key(dialog, &["esc"])
    {
        return None;
    }
    let marked = dialog.iter().rposition(|r| {
        r.trim_start()
            .strip_prefix('❯')
            .is_some_and(|t| !t.trim().is_empty())
    });
    let Some(marked) = marked else {
        // Without an option, the last row of the hints stands for it.
        let waits = top.is_some() && names_key(dialog, &["enter", "space"]);
        return waits.then_some(Menu {
            rows,
            first: end - 1,
        });
    };
    if top.is_none() && !dialog.iter().all(own) {
        return None;
    }
    let options = [numbered_options(rows), plain_options(rows)];
    let first = options
        .into_iter()
        .flatten()
        .map(|(first, _)| first)
        .find(|first| *first >= start);
    Some(Menu {
        rows,
        first: first.unwrap_or(start + marked),
    })
}

/// Whether the key hints that end `rows` say what one of `keys` does: `esc to
/// cancel`, `enter to confirm`. Hints are parted by ` · ` and can wrap. `esc to
/// interrupt` and `esc to stop` belong to a running turn.
fn names_key(rows: &[String], keys: &[&str]) -> bool {
    let last = rows.iter().rev().take_while(|r| !r.trim().is_empty());
    let last = last.count().min(HINT_ROWS);
    (1..=last).any(|n| {
        let hints: Vec<&str> = rows[rows.len() - n..].iter().map(|r| r.trim()).collect();
        hints.join(" ").to_lowercase().split(" · ").any(|hint| {
            let words: Vec<&str> = hint.split_whitespace().collect();
            match words[..] {
                // More words are output under the hints, or a sentence.
                ["esc", "to", "go", "back"] => keys.contains(&"esc"),
                ["esc", "to", does] => {
                    keys.contains(&"esc") && !matches!(does, "interrupt" | "stop")
                }
                [key, "to", _, ..] => key != "esc" && keys.contains(&key),
                _ => false,
            }
        })
    })
}

/// What stands under the options of a menu that can be live.
enum Footer {
    /// Key hints (`Esc to cancel`), the last thing on the screen.
    KeyHints,
    /// Nothing.
    Empty,
    /// One indented row that is no key hint. No capture shows every footer, so
    /// one such row is accepted under a dialog that starts with a rule, when a
    /// blank row parts it from the options.
    Unknown,
}

impl Footer {
    /// The footer under the option at `last`, or `None` when other output
    /// stands there. The last option's description does not count.
    fn of(rows: &[String], last: usize) -> Option<Self> {
        let column = text_column(&rows[last]);
        let under = &rows[last + 1..];
        let described = under
            .iter()
            .take_while(|r| !r.trim().is_empty() && text_column(r) > column)
            .count();
        let under = &under[described..];
        let parted = under.first().is_some_and(|r| r.trim().is_empty());
        let foot: Vec<&str> = under
            .iter()
            .map(String::as_str)
            .filter(|r| !r.trim().is_empty())
            .collect();
        let Some(hint) = foot.iter().position(|r| is_key_hint(r)) else {
            return match foot[..] {
                [] => Some(Self::Empty),
                [row] if parted && row.starts_with(' ') && !is_quote_mark(row) => {
                    Some(Self::Unknown)
                }
                _ => None,
            };
        };
        let only_hints = foot[hint..]
            .windows(2)
            .all(|w| is_key_hint(w[1]) || is_cut_hint(w[0]));
        let quoted = foot[..hint].iter().any(|r| is_quote_mark(r));
        (hint <= NOTE_ROWS && only_hints && !quoted).then_some(Self::KeyHints)
    }
}

/// A row that only stands in a transcript or a shell, never in a dialog.
fn is_quote_mark(row: &str) -> bool {
    opens_block(row)
        || is_rule(row)
        || row.trim_start().starts_with('⎿')
        || row.ends_with(['$', '%', '#'])
}

/// The text of a row that starts with a circle, after an indent or a marker.
fn circled(row: &str) -> Option<&str> {
    let text = row.trim_start_matches([' ', '❯']);
    (text.len() < row.len() && text.starts_with(['◯', '○', '◉', '⏺', '●'])).then_some(text)
}

/// A row of the agent list that shows its token counter: `◯ engineer  Reading…
/// 2m 47s · ↓ 215.2k tokens`, with a `❯` before it when it is selected.
pub(super) fn is_counted_agent(row: &str) -> bool {
    circled(row).is_some_and(|t| t.contains(" · ↓ ") && t.contains("tokens"))
}

/// `rows` without the agent list, which stands under the input box or under a
/// dialog and asks nothing. `None` when no list is there.
///
/// Why: a question with choices to tick also shows rows with circles, and must
/// not be taken for the list.
/// What: the list is a run of circle rows with a token counter in it, or one
/// that stands alone, holds the `⏺ main` row and has no `❯`. A selected row
/// without a counter anywhere can be either, so it is left in.
/// Test: `a_selected_row_of_the_agent_list_is_not_a_menu`,
/// `a_question_with_circles_to_tick_is_blocked`.
pub(super) fn without_agent_list(rows: &[String]) -> Option<Vec<String>> {
    let mut end = rows.len();
    while let Some(last) = rows[..end].iter().rposition(|r| circled(r).is_some()) {
        let first = rows[..last]
            .iter()
            .rposition(|r| circled(r).is_none())
            .map_or(0, |i| i + 1);
        let run = &rows[first..=last];
        let blank = |i: usize| rows.get(i).is_none_or(|r| r.trim().is_empty());
        let main_list = run.iter().any(|r| matches!(r.trim(), "⏺ main" | "● main"))
            && !run.iter().any(|r| r.contains('❯'))
            && (first == 0 || blank(first - 1))
            && blank(last + 1);
        if main_list || run.iter().any(|r| is_counted_agent(r)) {
            return Some([&rows[..first], &rows[last + 1..]].concat());
        }
        end = first;
    }
    None
}

/// Whether `text` names a key: `Esc`, `↑/↓`, `ctrl-g`, `shift+tab`.
fn is_key(text: &str) -> bool {
    let key = text.to_lowercase();
    let modifiers = ["ctrl", "shift", "alt", "cmd", "option", "meta"];
    ["esc", "enter", "tab", "space", "return", "↑/↓", "↑↓", "←/→"].contains(&key.as_str())
        || key
            .split_once(['+', '-'])
            .is_some_and(|(m, k)| modifiers.contains(&m) && !k.is_empty())
}

/// Whether a row starts with a key and what it does: `Esc to cancel · …`,
/// `ctrl-g to edit in Vim`. The shape counts, not one program's words. A
/// running turn's `esc to interrupt` belongs to no menu.
fn is_key_hint(row: &str) -> bool {
    let mut words = row.split_whitespace();
    words.next().is_some_and(is_key)
        && words.next() == Some("to")
        && words.next() != Some("interrupt")
}

/// Whether a key hint row was cut by the pane edge: `Esc to cancel · Tab to`.
fn is_cut_hint(row: &str) -> bool {
    let end = row.rsplit('·').next().unwrap_or(row).trim();
    end.is_empty() || end.ends_with(" to") || is_key(end)
}

impl Menu<'_> {
    /// Whether the options start with circles, as the agent list does.
    pub fn is_circled(&self) -> bool {
        circled(&self.rows[self.first]).is_some()
    }

    /// The rows of the dialog above its options. It starts at a rule or at the
    /// transcript block above it.
    fn above(&self) -> &[String] {
        &self.rows[self.start()..self.first]
    }

    fn start(&self) -> usize {
        let from = self.first.saturating_sub(MENU_ROWS);
        self.rows[from..self.first]
            .iter()
            .rposition(|r| is_rule(r) || opens_block(r))
            .map_or(from, |i| from + i + 1)
    }

    /// Whether a rule tops the dialog.
    fn has_top_rule(&self) -> bool {
        let start = self.start();
        start > 0 && is_rule(&self.rows[start - 1])
    }

    /// The question: the nearest paragraph above the options that holds a `?`,
    /// else the title of the dialog, else the nearest paragraph.
    ///
    /// What: a blank row, a dashed row and the edge of a part quoted with `│`
    /// part paragraphs. A row as far right as the options' text is an item of
    /// the list (`/rewind` lists old prompts), not a question.
    /// Test: `the_question_of_a_dialog_is_its_question_or_its_title`.
    pub fn question(&self) -> Option<String> {
        let is_gap = |r: &str| r.trim().is_empty() || is_divider(r);
        let is_bar = |r: &str| r.trim_start().starts_with('│');
        let option = &self.rows[self.first];
        // A dialog without a marked row has no options to compare with.
        let column = if self.first + 1 == self.rows.len() {
            usize::MAX
        } else {
            text_column(option)
        };
        let mut paragraphs = Vec::new();
        let mut end = self.first;
        for i in (self.start()..self.first).rev() {
            let row = &self.rows[i];
            if is_gap(row) {
                end = i;
            } else if i == self.start()
                || is_gap(&self.rows[i - 1])
                || is_bar(&self.rows[i - 1]) != is_bar(row)
            {
                if text_column(row) < column {
                    paragraphs.push(i..end);
                }
                end = i;
            }
        }
        let asks = |p: &&Range<usize>| self.rows[(*p).clone()].iter().any(|r| r.contains('?'));
        let found = paragraphs
            .iter()
            .find(asks)
            .or_else(|| match self.has_top_rule() {
                true => paragraphs.last(),
                false => paragraphs.first(),
            })?;
        clean_rows(self.rows, found.clone())
    }
}

/// The row of the one-line yes/no prompt the screen ends with.
///
/// Screen element: the last row ends with `[Y/n]`, `(yes/no)` or the like. A
/// prompt that was answered, or that is quoted, has a row under it.
pub(super) fn open_yes_no(rows: &[String]) -> Option<usize> {
    let at = rows.iter().rposition(|r| !r.trim().is_empty())?;
    let end = rows[at]
        .trim_end_matches([' ', ':', '?', '>'])
        .to_ascii_lowercase();
    YES_NO_ENDINGS
        .iter()
        .any(|e| end.ends_with(e))
        .then_some(at)
}

/// Whether `rows` may hold a prompt the rules above do not know.
///
/// Why: a new dialog layout must read as `Unknown`, never as an idle screen.
/// Screen element: a menu marker, a menu key hint, or a row that asks.
pub(super) fn may_ask(rows: &[String]) -> bool {
    open_yes_no(rows).is_some()
        || filled(rows).any(|r| {
            let row = r.to_lowercase();
            r.trim_start().starts_with('❯')
                || r.ends_with('?')
                || MENU_HINTS.iter().any(|h| row.contains(h))
        })
}

/// The question in the rows `at`, or `None` when it may hold a part of a secret.
///
/// Why: a capture does not join wrapped rows, so a secret can stand in pieces
/// that no shape matches: over two rows of the question, over the row above it
/// and its first row, or with its start off the top of the capture.
/// What: takes in the rows above that the question's first word may continue.
/// Each run of rows is then redacted twice, joined with a space and without
/// one. When the two differ, or when the first word on the screen looks like
/// the rest of something, the caller stores the fixed fallback text.
/// Test: `a_wrapped_token_is_never_in_the_question`,
/// `the_rest_of_a_token_at_the_top_row_is_not_in_the_question`,
/// `a_wrapped_question_without_a_token_is_kept`.
pub(super) fn clean_rows(rows: &[String], at: Range<usize>) -> Option<String> {
    let mut from = at.start;
    let parts = |r: &str| r.trim().is_empty() || is_rule(r) || is_divider(r);
    while from > 0 && !parts(&rows[from - 1]) {
        from -= 1;
        // A secret goes on over a row only when that row is one word.
        if rows[from].trim().contains(char::is_whitespace) {
            break;
        }
    }
    let cells: Vec<String> = rows[from..at.end].iter().map(|r| cell(r)).collect();
    if cells.len() > QUESTION_ROWS || (from == 0 && may_be_a_rest(&cells[0])) {
        return None;
    }
    let own = at.start - from;
    for i in 0..cells.len() {
        for j in own.max(i + 1)..cells.len() {
            let spaced = redact(&cells[i..=j].join(" ")).text;
            let glued = redact(&cells[i..=j].concat()).text;
            let same = spaced
                .split_whitespace()
                .flat_map(str::chars)
                .eq(glued.split_whitespace().flat_map(str::chars));
            // A private key matches over its rows in both forms.
            if !same || spaced.contains("[REDACTED:private_key]") {
                return None;
            }
        }
    }
    clean_question(&cells[own..].join(" "))
}

/// A row without its blanks, dialog borders and invisible characters.
fn cell(row: &str) -> String {
    let text: String = row.chars().filter(|c| !is_invisible(*c)).collect();
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '│' | '┃' | '║' | '|'))
        .to_owned()
}

/// Whether a row's first word can be the rest of a secret cut off above it: it
/// is long, or holds a digit, a `_` or an inner capital.
fn may_be_a_rest(row: &str) -> bool {
    let word = row.split_whitespace().next().unwrap_or_default();
    word.chars().count() >= 16
        || word.contains(|c: char| c.is_ascii_digit() || c == '_')
        || word.chars().skip(1).any(char::is_uppercase)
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
