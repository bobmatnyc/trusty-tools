//! Text helpers of the body scanner ([`super::brace_bodies`]).
//!
//! Why: split out for the 500-SLOC cap (#14108).
//! What: here-document data blanked in place, and the ends of a quoted string
//! and of a parenthesis.
//! Test: `brace_bodies_tests.rs`.

use std::borrow::Cow;
use std::collections::HashMap;

use super::heredoc::HeredocBodies;

/// `command` with each here-document body no shell runs blanked, offsets kept.
pub(super) fn without_heredoc_data(command: &str) -> Cow<'_, str> {
    if !command.contains("<<") {
        return Cow::Borrowed(command);
    }
    let bodies = HeredocBodies::scan(command);
    let bytes = command.bytes().enumerate();
    let blanked = bytes.map(|(i, b)| {
        if bodies.suppresses_separator(i) {
            b' '
        } else {
            b
        }
    });
    String::from_utf8(blanked.collect()).map_or(Cow::Borrowed(command), Cow::Owned)
}

/// The frames of the here-document bodies in `command` that are data to the
/// shell too: it expands nothing in them.
/// Test: `a_body_behind_a_closed_subshell_is_data_14108`.
pub(super) fn literal_frames(command: &str) -> Vec<(usize, usize)> {
    if !command.contains("<<") {
        return Vec::new();
    }
    let bodies = HeredocBodies::scan(command);
    let expands = |a: usize, b: usize| bodies.expanding().iter().any(|e| e.0 < b && a < e.1);
    let frames = bodies.frames.iter().copied();
    frames.filter(|&(a, b)| !expands(a, b)).collect()
}

/// `piece` of `command` without a here-document body of `literal` at its end
/// whose `<<` stands in front of it.
///
/// Why: a cut at a subshell's `)` parts the body from its operator, and the
/// rules would read the data as commands.
/// Test: `a_body_behind_a_closed_subshell_is_data_14108`.
pub(super) fn before_data<'a>(
    command: &'a str,
    piece: &'a str,
    literal: &[(usize, usize)],
) -> &'a str {
    let start = piece.as_ptr() as usize - command.as_ptr() as usize;
    let end = start + piece.len();
    let data = literal.iter().find(|(from, to)| {
        start <= *from && *from < end && end <= *to && !command[start..*from].contains("<<")
    });
    data.map_or(piece, |(from, _)| &command[start..*from])
}

/// Each unquoted `(` that closes, with the offset after its `)`.
pub(super) fn matched_parens(bytes: &[u8]) -> HashMap<usize, usize> {
    let (mut found, mut open, mut j) = (HashMap::new(), Vec::new(), 0);
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 1,
            b'\'' | b'"' => {
                j = quote_end(bytes, j);
                continue;
            }
            b'(' => open.push(j),
            b')' => {
                if let Some(at) = open.pop() {
                    found.insert(at, j + 1);
                }
            }
            _ => {}
        }
        j += 1;
    }
    found
}

/// The offset after the string the quote at `i` opens; just past the quote
/// when it never closes, so an apostrophe in prose hides nothing.
pub(super) fn quote_end(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == bytes[i] {
            return j + 1;
        }
        j += if bytes[j] == b'\\' && bytes[i] == b'"' {
            2
        } else {
            1
        };
    }
    i + 1
}
