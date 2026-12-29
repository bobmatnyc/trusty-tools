//! Splits a captured pane into the parts the fixed rules read (#14600).
//!
//! Why: the same words mean different things in different places. "Do you want
//! to proceed?" above an open input box is quoted text; below it, or with no
//! box, it can be a live prompt. The rules need that split, not a word search.
//! What: [`lines_of`] cleans a capture and draws the rules that a session name
//! hides; [`Frame::of`] finds the input box that is open now and returns the
//! lines above and below it.
//! Test: `rules_tests.rs`.

use unicode_width::UnicodeWidthStr;

use super::prompt::circled;
use crate::session_manager::box_residual::strip_controls;

/// The capture as plain rows: escape sequences, control characters and
/// trailing blanks removed, and every rule that a session name fills drawn as a
/// rule, so that all readers of a rule see it (#14600).
pub(super) fn lines_of(capture: &str) -> Vec<String> {
    let mut rows: Vec<String> = capture
        .lines()
        .map(|l| strip_controls(l).trim_end().to_owned())
        .collect();
    for row in &mut rows {
        // A name with double-width signs: the row has fewer characters than
        // columns, and its readers count characters.
        if is_edge(row)
            && let Some(width) = name_width(row)
        {
            *row = drawn_rule(width);
        }
    }
    draw_box_rules(&mut rows);
    draw_dialog_rules(&mut rows);
    rows
}

// ── Rules that a session name fills ──────────────────────────────────────────

/// The columns of a row that can be a rule with a session name in it.
///
/// Screen element: `── name ─`. The name takes the place of the dashes, up to
/// none on the left; a longer one is cut: ` The long na… ─`. Text of a reply or
/// of a tool starts at least two blanks in, so it has not this form.
fn name_width(row: &str) -> Option<usize> {
    let name = row
        .strip_suffix(" ─")?
        .trim_start_matches('─')
        .strip_prefix(' ')?;
    let width = row.width();
    (!name.is_empty() && !name.starts_with(' ') && width >= 12).then_some(width)
}

/// The rule that a name fills, `width` columns wide, with the name left out.
fn drawn_rule(width: usize) -> String {
    format!("{} ─", "─".repeat(width - 2))
}

/// Whether `row` is a rule or a dashed row in column 0. Both are as wide as the
/// pane.
fn is_edge(row: &str) -> bool {
    (row.starts_with('─') && is_rule(row)) || (row.starts_with('╌') && is_divider(row))
}

/// Draws the rule on top of each input box.
///
/// What: the row right above a `❯` in column 0 is as wide as the plain rule that
/// closes this box, and no transcript block stands between the two.
/// Test: `a_name_that_fills_the_rule_of_the_box_changes_no_state`.
fn draw_box_rules(rows: &mut [String]) {
    for i in 1..rows.len() {
        let Some(width) = name_width(&rows[i - 1]).filter(|_| rows[i].starts_with('❯')) else {
            continue;
        };
        let end = rows[i + 1..].iter().find(|r| is_rule(r) || opens_block(r));
        if end.is_some_and(|r| *r == "─".repeat(width)) {
            rows[i - 1] = drawn_rule(width);
        }
    }
}

/// Draws the rules under and on top of the dialog that the screen ends with.
///
/// What: the lower one is the last filled row above an agent list, the upper one
/// a row with dialog rows only under it, when no rule in column 0 stands there.
/// Test: `a_name_that_fills_the_rule_under_a_dialog_hides_no_dialog`,
/// `a_name_that_fills_the_rule_on_top_of_a_dialog_hides_no_dialog`,
/// `a_text_row_as_wide_as_the_pane_is_no_rule`.
fn draw_dialog_rules(rows: &mut [String]) {
    let is_last = |r: &String| !r.is_empty() && circled(r).is_none();
    let Some(last) = rows.iter().rposition(is_last) else {
        return;
    };
    if closes_dialog(rows, last)
        && let Some(width) = name_width(&rows[last])
    {
        rows[last] = drawn_rule(width);
    }
    let closed = is_edge(&rows[last]).then(|| rows[last].width());
    let end = if closed.is_some() { last } else { last + 1 };
    if let Some(top) = hidden_top(&rows[..end], closed)
        && let Some(width) = name_width(&rows[top])
    {
        rows[top] = drawn_rule(width);
    }
}

/// Whether a name fills the rule at `last`, which closes a dialog.
///
/// What: only dialog rows stand between it and the nearest rule or dashed row
/// above, or such a row with a name, and that one is as wide. When the top of the
/// dialog is off the screen and it shows no dashed row, the rule follows the key
/// hints directly and no row is wider.
fn closes_dialog(rows: &[String], last: usize) -> bool {
    let Some(width) = name_width(&rows[last]) else {
        return false;
    };
    let above = &rows[..last];
    let outside = last_outside(above);
    let start = outside.unwrap_or(0);
    if let Some(edge) = above.iter().rposition(|r| is_edge(r))
        && edge >= start
    {
        return above[edge].width() == width && filled(&above[edge + 1..]).next().is_some();
    }
    let is_top = |n: usize| {
        name_width(&above[n]) == Some(width)
            && may_top_dialog(above, n)
            && filled(&above[n + 1..]).next().is_some()
    };
    (start..last).any(is_top)
        || (outside.is_none()
            && above.last().is_some_and(|r| !r.is_empty())
            && above.iter().all(|r| r.width() <= width))
}

/// The row on top of the dialog that `rows` end with, when a name fills it.
/// `closed` is the width of the rule under the dialog.
///
/// What: it is as wide as the nearest rule or dashed row, else as the widest row
/// under it. A quoted dialog shows its own rule indented, so then no row counts.
fn hidden_top(rows: &[String], closed: Option<usize>) -> Option<usize> {
    let outside = last_outside(rows);
    if outside.is_some_and(|i| is_edge(&rows[i])) {
        return None;
    }
    let edge_width = |r: &String| is_edge(r).then(|| r.width());
    (outside.unwrap_or(0)..rows.len()).find(|n| {
        let (above, under) = (&rows[..*n], &rows[*n + 1..]);
        let pane = under
            .iter()
            .find_map(edge_width)
            .or(closed)
            .or_else(|| above.iter().rev().find_map(edge_width));
        let fits = |width| match pane {
            Some(pane) => pane == width,
            None => under.iter().all(|r| r.width() <= width),
        };
        name_width(&rows[*n]).is_some_and(fits)
            && may_top_dialog(rows, *n)
            && filled(under).next().is_some()
            && !under.iter().any(|r| is_rule(r))
    })
}

/// The last row that is no dialog row: neither blank, indented nor dashed.
fn last_outside(rows: &[String]) -> Option<usize> {
    rows.iter()
        .rposition(|r| !(is_inside(r) || (r.starts_with('╌') && is_divider(r))))
}

/// Whether the row at `n` stands where a dialog can start: it starts with dashes,
/// or a blank row or the conversation is above it.
fn may_top_dialog(rows: &[String], n: usize) -> bool {
    rows[n].starts_with('─') || n == 0 || rows[n - 1].is_empty() || !is_inside(&rows[n - 1])
}

/// Whether `row` can stand in a dialog or in the text of a block: it is blank or
/// indented.
fn is_inside(row: &str) -> bool {
    row.is_empty() || row.starts_with(' ')
}

// ── The parts of a screen ────────────────────────────────────────────────────

/// Which program drew the open input box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Program {
    /// Claude Code: a row starting with `❯` between two rules.
    Claude,
    /// The `tcode` TUI: a `tcode> ` row between two rules.
    Tcode,
}

/// A screen with an open input box.
pub(super) struct Frame<'a> {
    pub program: Program,
    /// The transcript and the status row, from the program's start banner, when
    /// it is on the screen, down to the box's top rule.
    pub above: &'a [String],
    /// The text rows of the box.
    pub input: &'a [String],
    /// The footer, from under the box's bottom rule.
    pub below: &'a [String],
}

impl<'a> Frame<'a> {
    /// The lowest complete input box on the screen, or `None`.
    ///
    /// What: a rule, an input row directly under it, and a closing rule. An
    /// indented `❯` is an option or quoted text, never the box. Under the box
    /// stands only a footer: another rule there means that something else was
    /// drawn later, so the box is not open. `tcode` draws one input row and one
    /// status row.
    pub fn of(lines: &'a [String]) -> Option<Self> {
        let frame = Self::lowest(lines)?;
        let fits = match frame.program {
            Program::Claude => true,
            Program::Tcode => frame.input.len() == 1 && filled(frame.below).count() <= 1,
        };
        (fits && !frame.below.iter().any(|r| is_rule(r))).then_some(frame)
    }

    fn lowest(lines: &'a [String]) -> Option<Self> {
        (1..lines.len()).rev().find_map(|i| {
            let program = input_row(&lines[i])?;
            if !is_rule(&lines[i - 1]) {
                return None;
            }
            let len = lines[i..].iter().position(|l| is_rule(l))?;
            // Scrollback above the banner is from before this program started.
            let start = lines[..i - 1].iter().rposition(|l| is_banner(l));
            Some(Self {
                program,
                above: &lines[start.unwrap_or(0)..i - 1],
                input: &lines[i..i + len],
                below: &lines[i + len + 1..],
            })
        })
    }
}

/// The program whose input row `line` is. `trusty-code` always labels its row
/// `tcode`, so no other `word>` row counts: it can be markup or quoted text.
fn input_row(line: &str) -> Option<Program> {
    if line.starts_with('❯') {
        return Some(Program::Claude);
    }
    let rest = line.strip_prefix("tcode>")?;
    (rest.is_empty() || rest.starts_with(' ')).then_some(Program::Tcode)
}

/// Whether `line` is the first row a program draws when it starts: the logo with
/// `Claude Code v…`, or the frame with `tcode v…`. Quoted text is indented.
pub(super) fn is_banner(line: &str) -> bool {
    (line.starts_with(" ▐▛") && line.contains("Claude Code v")) || line.starts_with("╭─── tcode v")
}

/// Whether `line` is a full-width `────` rule. Claude Code may write the
/// session name into it (`──── name ─`). A name that leaves fewer than 10 dashes
/// needs the rows around it, so [`lines_of`] draws those rules again.
pub(super) fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().take_while(|c| *c == '─').count() >= 10 && line.ends_with('─')
}

/// Whether `line` is a dashed `╌╌╌╌` row, which parts the sections of a dialog.
pub(super) fn is_divider(line: &str) -> bool {
    let line = line.trim();
    line.chars().count() >= 10 && line.chars().all(|c| c == '╌')
}

/// Whether `line` opens a transcript block: a reply or tool call (`⏺`/`●`), what
/// the user sent (`❯`, `!`), or a notice of Claude Code itself (`∷`). Block text
/// and quoted text are indented.
pub(super) fn opens_block(line: &str) -> bool {
    line.starts_with(['⏺', '●', '❯', '!', '∷'])
}

/// The width of the widest row.
pub(super) fn widest(rows: &[String]) -> usize {
    let widths = rows.iter().map(|r| r.chars().count());
    widths.max().unwrap_or(0)
}

/// The non-blank rows of `lines`.
pub(super) fn filled(lines: &[String]) -> impl DoubleEndedIterator<Item = &str> {
    lines
        .iter()
        .map(String::as_str)
        .filter(|l| !l.trim().is_empty())
}
