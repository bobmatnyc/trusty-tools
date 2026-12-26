//! Taking a closed here-document out of a command's text (#13972).
//!
//! Why: the write readers blanked a data body with its terminator line and
//! kept the `<<` operator, or lifted a shell's body away from it. Every later
//! scan of that text then read a here-document that never closed, lost
//! confidence and fell back to its wide reading, which counts quoted text as
//! code.
//! What: [`cut_heredocs`] blanks the bodies and marks their operators as read;
//! [`past_lifted_body`] marks the operators a segment was cut away from. A
//! marked `<<E` is `<_E`: an input redirect, the same word at the same
//! offsets, that opens no body. Only a body the scan found closed is cut, so
//! a here-document with no terminator still costs the scan its confidence.
//! Test: `a_cut_heredoc_leaves_no_open_operator_13972`,
//! `an_open_heredoc_keeps_its_operator_13972`.

use std::borrow::Cow;

use super::credential_print::{OperatorCtx, heredoc_operators};
use super::heredoc::{DataBody, HeredocBodies, blank_spans};

/// `command` with each of `bodies` and its terminator line blanked, and every
/// here-document operator on their operator lines marked as read; each byte
/// keeps its offset. `bodies` hold all or none of the bodies of one line.
/// Test: `a_cut_heredoc_leaves_no_open_operator_13972`.
pub(super) fn cut_heredocs(command: &str, mut bodies: Vec<&DataBody>) -> String {
    bodies.sort_unstable_by_key(|body| body.span);
    let spans: Vec<(usize, usize)> = bodies
        .iter()
        .map(|body| {
            let (start, end) = body.span;
            let line = command[end..].find('\n').map_or(command.len(), |n| end + n);
            (start, line)
        })
        .collect();
    // Operator lines come in order and never overlap.
    let opened = |at: usize| {
        let next = bodies.partition_point(|body| body.operator_line.1 <= at);
        bodies
            .get(next)
            .is_some_and(|body| body.operator_line.0 <= at)
    };
    mark_read(blank_spans(command, &spans), command, opened)
}

/// `segment` of a text that `heredocs` scans, with its operators marked as
/// read when the segment no longer holds their bodies.
///
/// What: `segment` unchanged when the scan of the whole text gave up, or when
/// every here-document of the segment closes inside it.
/// Test: `an_open_heredoc_keeps_its_operator_13972`,
/// `a_message_on_a_shell_heredoc_command_sources_no_file_13972`.
pub(super) fn past_lifted_body<'a>(segment: &'a str, heredocs: &HeredocBodies) -> Cow<'a, str> {
    if heredocs.lost_confidence()
        || heredocs.is_unscannable()
        || !HeredocBodies::scan(segment).lost_confidence()
    {
        return Cow::Borrowed(segment);
    }
    Cow::Owned(mark_read(segment.to_owned(), segment, |_| true))
}

/// `text`, which holds `source`'s operators at `source`'s offsets, with the
/// second `<` of each code `<<` that `chosen` accepts replaced.
///
/// What: by `_` when the delimiter is glued to the operator (`<_'E'`,
/// `<_-E`), else by a space, the `-` of `<<- E` with it, so the delimiter
/// stays the redirect's own target.
fn mark_read(text: String, source: &str, chosen: impl Fn(usize) -> bool) -> String {
    let mut bytes = text.into_bytes();
    for (at, ctx) in heredoc_operators(source) {
        if ctx != OperatorCtx::Code || !chosen(at) {
            continue;
        }
        let end = at + 2 + usize::from(bytes.get(at + 2) == Some(&b'-'));
        if matches!(bytes.get(end), Some(b' ' | b'\t')) {
            bytes[at + 1..end].fill(b' ');
        } else {
            bytes[at + 1] = b'_';
        }
    }
    // Only ASCII bytes were replaced, so the text stays UTF-8.
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{cut_heredocs, past_lifted_body};
    use crate::commands::pm_guard_bash::heredoc::HeredocBodies;

    /// #13972: the text left of a closed here-document opens none, and keeps
    /// every offset, word and descriptor prefix.
    #[test]
    fn a_cut_heredoc_leaves_no_open_operator_13972() {
        for (command, left) in [
            ("cat <<'E' > f\nab\nE\nls", "cat <_'E' > f\n  \n \nls"),
            ("cat 3<<-E\n\ta\n\tE", "cat 3<_-E\n  \n  "),
            ("cat << E; ls\na\nE", "cat <  E; ls\n \n "),
            ("cat <<- E\na\nE", "cat <   E\n \n "),
            ("cat <<A <<B\nA\nb\nB", "cat <_A <_B\nA\n \n "),
            ("x \"$(cat <<E\na\nE\n)\"", "x \"$(cat <_E\n \n \n)\""),
            ("cat <<< w <<E\na\nE", "cat <<< w <_E\n \n "),
        ] {
            let heredocs = HeredocBodies::scan(command);
            let cut = cut_heredocs(command, heredocs.data().iter().collect());
            assert_eq!(cut, left, "{command:?}");
            assert!(!HeredocBodies::scan(&cut).lost_confidence(), "{cut:?}");
        }
        // Another line's operator keeps its body.
        let command = "cat <<A\na\nA\nbash <<B\nb\nB";
        let heredocs = HeredocBodies::scan(command);
        let cut = cut_heredocs(command, heredocs.data().iter().collect());
        assert_eq!(cut, "cat <_A\n \n \nbash <<B\nb\nB");
    }

    /// #13972: a segment loses its operator only when the whole text closes
    /// the here-document.
    #[test]
    fn an_open_heredoc_keeps_its_operator_13972() {
        let closed = HeredocBodies::scan("bash <<'E'\nls\nE");
        assert_eq!(past_lifted_body("bash <<'E'", &closed), "bash <_'E'");
        assert_eq!(past_lifted_body("cat <<E\nE", &closed), "cat <<E\nE");
        let open = HeredocBodies::scan("bash <<'E'\nls");
        assert_eq!(past_lifted_body("bash <<'E'", &open), "bash <<'E'");
    }
}
