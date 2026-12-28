//! The text a failed clear left in a session's input box (#12236).
//!
//! Why: after a send that did not echo, `session_send` clears the box. When
//! no read shows it empty the answer is `not_echoed_uncleared`, but the
//! caller still had to read the pane to learn what was stranded there: a
//! full late paste, or a truncated prefix that blocks every later sender.
//! What: [`BoxResidual`] is what the last read after the clear saw, and
//! [`box_residual`] extracts it from an escaped capture: only the rows of
//! the input box, control sequences stripped, capped at
//! [`RESIDUAL_MAX_CHARS`] with [`TRUNCATION_MARKER`]. A failed read, or a
//! read with no box text, is [`BoxResidual::Unknown`], never an empty text.
//! Test: `box_residual_*` in this module's `tests`;
//! `send_input_observed_reports_a_paste_that_lands_after_the_clear_deadline`,
//! `send_input_observed_reports_a_truncated_prefix_left_in_the_box`,
//! `send_input_observed_reports_unknown_text_when_the_box_read_fails`,
//! `send_input_observed_never_presses_enter_on_a_busy_unechoed_pane` in
//! `send_input_gate_tests.rs`.

use serde_json::{Value, json};

/// Longest residual text the result carries, in characters.
///
/// Why: the residual is evidence for the caller, not a pane dump; the cap
/// keeps a long draft or paste from flooding the MCP answer.
pub const RESIDUAL_MAX_CHARS: usize = 200;

/// Appended to a residual cut at [`RESIDUAL_MAX_CHARS`].
pub const TRUNCATION_MARKER: &str = "…[truncated]";

/// What the last read after a failed clear saw in the input box (#12236).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoxResidual {
    /// The box held this text (control sequences stripped, capped);
    /// `truncated` is true when the cap cut it.
    Text {
        /// The box rows, joined by `\n`, ending in [`TRUNCATION_MARKER`]
        /// when cut.
        text: String,
        /// Whether [`RESIDUAL_MAX_CHARS`] cut the text.
        truncated: bool,
    },
    /// The read failed or showed no box text, so what the box holds is unknown.
    Unknown,
}

impl BoxResidual {
    /// The `box_residual` object of the `session_send` answer.
    ///
    /// What: `{"known": true, "text": "...", "truncated": bool}` for
    /// [`Self::Text`]; `{"known": false, "text": null, "truncated": false}`
    /// for [`Self::Unknown`], so an unknown box never reads as empty.
    /// Test: `box_residual_json_marks_unknown_as_not_empty`.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Text { text, truncated } => {
                json!({ "known": true, "text": text, "truncated": truncated })
            }
            Self::Unknown => json!({ "known": false, "text": null, "truncated": false }),
        }
    }
}

/// The residual box text in one escaped capture; `Unknown` when there is none.
///
/// Why: the result must carry the box's own text and nothing above it.
/// What: starts at the last row holding `❯` (the text after it) and takes the
/// following rows up to the box's bottom rule; each row is stripped of
/// escape sequences and control characters and trimmed, blank rows dropped,
/// rows joined by `\n`. The joined text is cut to [`RESIDUAL_MAX_CHARS`].
/// No `❯` row, or no text left, is [`BoxResidual::Unknown`].
/// Test: `box_residual_reads_only_the_box_rows`,
/// `box_residual_strips_control_sequences`, `box_residual_caps_long_text`,
/// `box_residual_without_a_box_is_unknown`.
pub fn box_residual(capture: &str) -> BoxResidual {
    let lines: Vec<&str> = capture.lines().collect();
    let Some(top) = lines.iter().rposition(|l| l.contains('❯')) else {
        return BoxResidual::Unknown;
    };
    let first = lines[top].split_once('❯').map_or("", |(_, r)| r);
    let rows = std::iter::once(first).chain(
        lines[top + 1..]
            .iter()
            .copied()
            .take_while(|l| !is_rule(&strip_controls(l))),
    );
    let text = rows
        .map(|r| strip_controls(r).trim().to_owned())
        .filter(|r| !r.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return BoxResidual::Unknown;
    }
    if text.chars().count() <= RESIDUAL_MAX_CHARS {
        return BoxResidual::Text {
            text,
            truncated: false,
        };
    }
    let mut cut: String = text.chars().take(RESIDUAL_MAX_CHARS).collect();
    cut.push_str(TRUNCATION_MARKER);
    BoxResidual::Text {
        text: cut,
        truncated: true,
    }
}

/// True for a box border row: only `─` characters, at least three.
fn is_rule(row: &str) -> bool {
    let row = row.trim();
    row.chars().count() >= 3 && row.chars().all(|c| c == '─')
}

/// `row` with every escape sequence and control character removed.
///
/// What: drops CSI (`ESC [` ... final byte `@`-`~`), OSC (`ESC ]` ... BEL or
/// `ESC \`), any other two-character `ESC x` escape, and every remaining
/// control character, C1 included. #14600: the screen rules use it too.
pub(crate) fn strip_controls(row: &str) -> String {
    let mut out = String::with_capacity(row.len());
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            Some('[') => {
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(n) = chars.next() {
                    if n == '\u{7}' || (n == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows above the box and below its bottom rule never reach the residual.
    /// Test: itself.
    #[test]
    fn box_residual_reads_only_the_box_rows() {
        let cap =
            "secret output\n────────\n❯ first row of\n  the draft\n────────\n? for shortcuts\n";
        assert_eq!(
            box_residual(cap),
            BoxResidual::Text {
                text: "first row of\nthe draft".into(),
                truncated: false
            }
        );
    }

    /// SGR, OSC and stray control bytes are removed from the text.
    /// Test: itself.
    #[test]
    fn box_residual_strips_control_sequences() {
        let cap = "────\n❯ \u{1b}[1mbold\u{1b}[0m \u{1b}]0;title\u{7}tail\u{8}\u{9b}x\n────\n";
        assert_eq!(
            box_residual(cap),
            BoxResidual::Text {
                text: "bold tailx".into(),
                truncated: false
            }
        );
    }

    /// Text past the cap is cut and marked.
    /// Test: itself.
    #[test]
    fn box_residual_caps_long_text() {
        let long = "y".repeat(RESIDUAL_MAX_CHARS + 50);
        let BoxResidual::Text { text, truncated } = box_residual(&format!("❯ {long}\n")) else {
            panic!("text expected");
        };
        assert!(truncated);
        assert_eq!(
            text,
            format!("{}{TRUNCATION_MARKER}", "y".repeat(RESIDUAL_MAX_CHARS))
        );
    }

    /// No `❯` row, or a box with no text, is unknown rather than empty.
    /// Test: itself.
    #[test]
    fn box_residual_without_a_box_is_unknown() {
        assert_eq!(
            box_residual("Do you trust this folder?\n"),
            BoxResidual::Unknown
        );
        assert_eq!(
            box_residual("────\n❯ \u{1b}[2m\n────\n"),
            BoxResidual::Unknown
        );
    }

    /// The wire object says `known: false` and a null text for an unknown box.
    /// Test: itself.
    #[test]
    fn box_residual_json_marks_unknown_as_not_empty() {
        let unknown = BoxResidual::Unknown.to_json();
        assert_eq!(unknown["known"], false);
        assert!(unknown["text"].is_null());
        let known = BoxResidual::Text {
            text: "left".into(),
            truncated: false,
        }
        .to_json();
        assert_eq!(known["known"], true);
        assert_eq!(known["text"], "left");
    }
}
