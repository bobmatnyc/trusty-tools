//! Splits a captured pane into the parts the fixed rules read (#14600).
//!
//! Why: the same words mean different things in different places. "Do you want
//! to proceed?" above an open input box is quoted text; below it, or with no
//! box, it can be a live prompt. The rules need that split, not a word search.
//! What: [`lines_of`] cleans a capture; [`Frame::of`] finds the input box that
//! is open now and returns the lines above and below it.
//! Test: `rules_tests.rs`.

use crate::session_manager::box_residual::strip_controls;

/// The capture as plain rows: escape sequences, control characters and
/// trailing blanks removed.
pub(super) fn lines_of(capture: &str) -> Vec<String> {
    capture
        .lines()
        .map(|l| strip_controls(l).trim_end().to_owned())
        .collect()
}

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
/// session name into it (`──── name ─`).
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
