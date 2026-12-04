//! Transcript lines fitted to the terminal width (#12453 I6).
//!
//! Why: the terminal layer draws a link as one OSC-8 cell span, so it must
//! know which screen row and columns each line takes; the wrapping is done
//! here, as plain data, rather than by a widget.
//! What: [`layout`] wraps each [`ViewLine`] to `width` columns at spaces
//! (a word longer than a row is broken), keeps a link line on one row
//! (truncated with `…`), and records which selectable target each row shows.
//! Test: `wrap::tests::long_lines_wrap_and_links_stay_on_one_row`.

use unicode_width::UnicodeWidthChar;

use super::view::{Tone, ViewLine};

/// One screen row of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub tone: Tone,
    pub right: bool,
    pub link: Option<String>,
    /// The index into the transcript's selectable targets this row shows.
    pub target: Option<usize>,
}

/// `text`'s display width.
pub fn width_of(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// `text` cut to `width` columns, ending in `…` when cut.
pub fn truncate(text: &str, width: usize) -> String {
    if width_of(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// `text` wrapped to `width` columns; never empty.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let indent: String = text.chars().take_while(|c| *c == ' ').collect();
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let lead = if row.is_empty() { indent.as_str() } else { " " };
        if !row.is_empty() && width_of(&row) + width_of(lead) + width_of(word) > width {
            rows.push(std::mem::take(&mut row));
        }
        row.push_str(if row.is_empty() { &indent } else { " " });
        for c in word.chars() {
            if width_of(&row) + c.width().unwrap_or(0) > width && !row.trim().is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            row.push(c);
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// The rows of `lines` at `width` columns.
pub fn layout(lines: &[ViewLine], width: usize) -> Vec<Row> {
    let mut out = Vec::new();
    let mut targets = 0;
    for line in lines {
        let target = line.target.as_ref().map(|_| {
            targets += 1;
            targets - 1
        });
        let texts = if line.link.is_some() {
            vec![truncate(&line.text, width)]
        } else {
            wrap(&line.text, width)
        };
        for text in texts {
            out.push(Row {
                text,
                tone: line.tone,
                right: line.right,
                link: line.link.clone(),
                target,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::view::Target;

    fn line(text: &str, link: Option<&str>) -> ViewLine {
        ViewLine {
            text: text.into(),
            tone: Tone::Result,
            right: false,
            link: link.map(str::to_string),
            target: link.map(|l| Target::Image(l.to_string())),
        }
    }

    #[test]
    fn long_lines_wrap_and_links_stay_on_one_row() {
        let rows = layout(
            &[
                line("one two three four", None),
                line("a-very-long-file-name.md", Some("/api/x")),
            ],
            9,
        );
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["one two", "three", "four", "a-very-l…"]);
        assert_eq!(rows[3].target, Some(0));
        assert!(rows.iter().all(|r| width_of(&r.text) <= 9));
    }

    #[test]
    fn a_word_wider_than_the_row_is_broken_and_indent_kept() {
        assert_eq!(wrap("  abcdefgh", 5), ["  abc", "defgh"]);
        assert_eq!(wrap("", 5), [""]);
    }
}
